//! tapehand-mcp: the MCP server (spec §6.5), `tapeh mcp <project>`.
//!
//! Built on `rmcp`, the official Rust MCP SDK, over stdio. One server serves one project file.
//!
//! # Tools
//!
//! One tool per op in [tapehand_ops::registry], generated at startup, so ops added to the
//! registry appear with no change here. Name: the op name ([tools::tool_name]). Description:
//! the op's. Input schema: the op's argument schema ([tools::input_schema]: flattened to a root
//! object when the op takes a tagged enum), plus `dry_run` on ops that write. Annotations
//! ([tools::annotations]): read ops `readOnlyHint`; destructive ops `destructiveHint`; write ops
//! `destructiveHint: false`; `idempotentHint` false for ops that change the project (each call
//! records a history entry) and true for ops that only write an output file (`render`);
//! `openWorldHint: false` everywhere. The project path is fixed by the server and is not an
//! argument.
//!
//! Results: the same JSON as `tapeh <op> --json` (a read op's report, render's report, or
//! `{op, dry_run, written, changes, report}` for ops that change the project) as text content and
//! as `structuredContent`. A failure is a tool result with `isError: true` and
//! `{"error": {"code", "kind", "message"}}` (code = the CLI exit code: 2 usage, 3 validation,
//! 4 I/O), not a protocol error. An unknown tool name is a protocol error (invalid params).
//!
//! # Paths
//!
//! Ops resolve paths against the project directory. The server also refuses, before running the
//! op, any string argument that would resolve outside the project directory (absolute, a drive
//! or root, or `..` leading out) unless it lies inside a `--allow-paths` directory
//! ([guard::check_paths]); every string is checked, nested ones too, so new ops are covered.
//!
//! # Approval gate (auto mode)
//!
//! With `auto_mode` and without `yes`, these calls are not executed:
//! - an op that writes an output file (destructive and doesn't change the project: `render`)
//!   without a non-null `range` (a full render), or with a `range` covering at least
//!   [FULL_RENDER_RATIO] of the program or longer than `max_preview_seconds` (default 120): kind
//!   `full_render`. A shorter `range` (a preview) runs;
//! - an op that would add cut regions longer than `max_cut_seconds` (each contiguous region newly
//!   removed from the timeline, in source time, clipped to the longest track; checked by
//!   applying the op in memory, so `edit cut`, `edit keep_only` and an `undo` that restores a
//!   cut are all covered): kind `long_cut`;
//! - an op that newly cuts something and would bring the session's cut total above
//!   `max_cut_total_seconds` (default 120): the material cut after the call that was not cut
//!   when the server started, summed over all regions and clipped to the longest track (so
//!   many short cuts, in one call or over the run, are caught; an uncut or undo that restores
//!   material lowers the total): kind `cut_total`;
//! - `init` with `force` while the project file exists (it would replace the project, and init
//!   is not undoable): kind `replace_project`.
//!
//! A region is measured whole: a cut adjacent to an earlier one counts with it, so a long cut
//! made of short adjacent calls is caught at the call that makes it long. A gated call is
//! checked only lightly before it is queued ([guard::check_shape]: unknown or missing
//! arguments), since the op doesn't run. Limit: cuts separated by any gap are separate regions
//! for `long_cut` (the total still counts them).
//!
//! An op that writes an output file refuses a file the project needs ([tapehand_ops::paths]), in any
//! mode. The server checks that before it queues a call too ([guard::check_outputs]).
//!
//! `dry_run: true` calls are never gated (they write nothing). A gated call returns a normal
//! (not error) result `{"status": "needs_approval", "pending_id", "op", "args", "kind", "reason",
//! ...}` and is appended to `<project dir>/.tapeh/pending.json` (deduplicated by project, op and
//! arguments) as a request, for the user to answer: `tapeh auto` asks after its session, and
//! `tapeh requests`, `tapeh approve` and `tapeh reject` do it at any time. `next` in the result says
//! which of the two it will be ([Options::asks_after]). See [pending].
//!
//! # Plugins
//!
//! Installed plugins (VST3, CLAP) are other people's native code, so the server runs them only when it was
//! started with `--plugins`. Without it the `plugins` tool is not offered, and adding, setting or
//! rendering a plugin insert is an error that says why.
//!
//! # Resources
//!
//! `tapeh://project` (the project file) and `tapeh://render/latest` (the report of the last render
//! this server ran).
//!
//! stdout carries the protocol only; logs go to stderr.

pub mod guard;
pub mod pending;
pub mod tools;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tapehand_ops::{Ctx, OpError, OpSpec, Plugins, Scope};
use tapehand_project::Project;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, ListResourcesResult, ListToolsResult,
    PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource, ResourceContents,
    ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::{json, Value};

/// `tapeh mcp` options.
#[derive(Clone, Debug)]
pub struct Options {
    /// The project file served.
    pub project: PathBuf,
    /// Enforce the approval gate.
    pub auto_mode: bool,
    /// Skip the approval gate (approved up front).
    pub yes: bool,
    /// Whoever started the server asks the user about held calls after the session (`tapeh auto`
    /// on a terminal). Otherwise nobody does, and the agent is told how the user can answer.
    pub asks_after: bool,
    /// Directories (or files) outside the project directory that arguments may name.
    pub allow_paths: Vec<PathBuf>,
    /// Cuts longer than this need approval in auto mode.
    pub max_cut_seconds: f64,
    /// In auto mode, a call is gated when the material newly cut since the server started (this
    /// call included, summed over every region) would exceed this many seconds.
    pub max_cut_total_seconds: f64,
    /// In auto mode, a render whose `range` is longer than this many seconds counts as a full
    /// render (as does one covering at least [FULL_RENDER_RATIO] of the program).
    pub max_preview_seconds: f64,
    /// Run installed plugins.
    pub plugins: bool,
}

/// A `range` render covering at least this share of the program is gated as a full render.
pub const FULL_RENDER_RATIO: f64 = 0.9;

impl Options {
    pub fn new(project: impl Into<PathBuf>) -> Self {
        Self {
            project: project.into(),
            auto_mode: false,
            yes: false,
            asks_after: false,
            allow_paths: Vec::new(),
            max_cut_seconds: 30.0,
            max_cut_total_seconds: 120.0,
            max_preview_seconds: 120.0,
            plugins: false,
        }
    }
    fn gated(&self) -> bool { self.auto_mode && !self.yes }
}

const PROJECT_URI: &str = "tapeh://project";
const RENDER_URI: &str = "tapeh://render/latest";

struct OpEntry {
    spec: &'static OpSpec,
    schema: serde_json::Map<String, Value>,
    takes_dry_run: bool,
}

enum GateOutcome {
    Hold(Value),
    Pass(Option<tapehand_ops::Applied>),
}

struct Inner {
    opts: Options,
    /// Absolute, normalized.
    project_file: PathBuf,
    dir: PathBuf,
    allow: Vec<PathBuf>,
    /// What they are is remembered between calls.
    plugins: Option<Plugins>,
    tools: Vec<Tool>,
    ops: HashMap<String, OpEntry>,
    /// One op at a time: each call is load, apply, write.
    lock: Mutex<()>,
    last_render: Mutex<Option<Value>>,
    /// The merged cut coverage when the server started (source samples): the cut total of the
    /// session is what is cut now and wasn't then.
    baseline: Vec<(u64, u64)>,
}

/// The server (cheap to clone).
#[derive(Clone)]
pub struct Server(Arc<Inner>);

impl Server {
    pub fn new(opts: Options) -> Self {
        let project_file = guard::absolute(&opts.project);
        let dir = tapehand_project::project_dir(&project_file);
        let allow = opts.allow_paths.iter().map(|p| guard::absolute(p)).collect();
        let mut tools = Vec::new();
        let mut ops = HashMap::new();
        for op in tapehand_ops::registry().iter().filter(|o| opts.plugins || o.name != "plugins") {
            let schema = tools::input_schema(op.args_schema());
            let takes_dry_run = tools::takes_dry_run(op, &schema);
            tools.push(tools::tool(op, note(&opts, op).as_deref()));
            ops.insert(tools::tool_name(op.name), OpEntry { spec: op, schema, takes_dry_run });
        }
        let plugins = opts.plugins.then(Plugins::here);
        let baseline = Project::load_draft(&project_file).map(|p| guard::coverage(&p)).unwrap_or_default();
        Server(Arc::new(Inner { opts, project_file, dir, allow, plugins, tools, ops, lock: Mutex::new(()), last_render: Mutex::new(None), baseline }))
    }

    /// The tools, as `tools/list` returns them.
    pub fn tools(&self) -> &[Tool] { &self.0.tools }

    /// Run a tool call (blocking): the result JSON, or the error.
    pub fn call(&self, tool: &str, args: Value) -> Result<Value, OpError> {
        let entry = self.0.ops.get(tool).ok_or_else(|| OpError::Usage(format!("unknown tool {tool:?}")))?;
        self.0.call(entry, args)
    }
}

/// What this session adds to the description of an op.
fn note(opts: &Options, op: &OpSpec) -> Option<String> {
    let off = (!opts.plugins && op.name == "insert").then(|| "PLUGINS ARE OFF (this session): kinds vst3 and clap fail. The user turns them on by starting the server with --plugins.".to_string());
    match (gate_note(opts, op), off) { (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")), (a, b) => a.or(b) }
}

/// What the description of a gated op says in auto mode.
fn gate_note(opts: &Options, op: &OpSpec) -> Option<String> {
    if !opts.gated() { return None; }
    let held = if opts.asks_after { "is queued for the user to approve after the session" } else { "waits until the user approves it (they see it with `tapeh requests`)" };
    if tools::writes_output(op) {
        return Some(format!(
            "APPROVAL GATE (this session): without `range` (a full render) this is not executed; it returns status needs_approval and \
             {held}. A `range` covering {:.0}% or more of the program, or longer than {} s, \
             counts as a full render too. Pass a shorter `range` {{start, end}} for a preview, which runs.",
            FULL_RENDER_RATIO * 100.0,
            opts.max_preview_seconds
        ));
    }
    if op.changes_project && op.scope == Scope::Project {
        return Some(format!(
            "APPROVAL GATE (this session): a call that would newly cut a region longer than {} s, or bring the material cut in this \
             session to more than {} s in total, is not executed; it returns status needs_approval and {held}. \
             Other cuts run.",
            opts.max_cut_seconds, opts.max_cut_total_seconds
        ));
    }
    None
}

impl Inner {
    fn ctx(&self, dry_run: bool) -> Ctx { Ctx { dry_run, plugins: self.plugins.clone(), ..Ctx::for_file(&self.project_file) } }

    fn call(&self, entry: &OpEntry, mut args: Value) -> Result<Value, OpError> {
        let op = entry.spec;
        if !args.is_object() { return Err(OpError::Usage(format!("{}: arguments must be a JSON object", op.name))); }
        let mut dry_run = false;
        if entry.takes_dry_run {
            if let Some(v) = args.as_object_mut().and_then(|m| m.remove(tools::DRY_RUN)) {
                dry_run = match v {
                    Value::Bool(b) => b,
                    Value::Null => false,
                    _ => return Err(OpError::Usage(format!("{}: dry_run must be true or false", op.name))),
                };
            }
        }
        guard::check_paths(&args, &self.dir, &self.allow)?;
        let _one = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if tools::writes_output(op) {
            let project = Project::load_draft(&self.project_file).ok();
            guard::check_outputs(&args, &self.dir, &self.project_file, project.as_ref())?;
        }
        if op.scope == Scope::None {
            return tapehand_ops::run_detached(op.name, args, self.plugins.clone());
        }
        let pre_applied = if self.opts.gated() && !dry_run {
            match self.gate(op, &args, &entry.schema)? {
                GateOutcome::Hold(pending) => return Ok(pending),
                GateOutcome::Pass(applied) => applied,
            }
        } else {
            None
        };
        let o = match pre_applied {
            Some(applied) => tapehand_ops::commit(&self.project_file, applied, false)?,
            None => tapehand_ops::run(&self.ctx(dry_run), op.name, args)?,
        };
        let a = o.applied;
        if tools::writes_output(op) && !o.dry_run {
            *self.last_render.lock().unwrap_or_else(|e| e.into_inner()) = Some(a.report.clone());
        }
        Ok(if a.op.changes_project {
            json!({ "op": a.op.name, "dry_run": o.dry_run, "written": o.written, "changes": a.changes, "report": a.report })
        } else {
            a.report
        })
    }

    /// The approval gate: `GateOutcome::Hold` when the call must wait for the user, or
    /// `GateOutcome::Pass(Some(applied))` when the op was already applied in memory to check cuts.
    fn gate(&self, op: &'static OpSpec, args: &Value, schema: &serde_json::Map<String, Value>) -> Result<GateOutcome, OpError> {
        if tools::writes_output(op) {
            if args.get("range").is_none_or(Value::is_null) {
                // Not run, so at least don't queue arguments the op would reject outright.
                guard::check_shape(op.name, args, schema)?;
                let reason = format!("a full {} (no range) needs the user's approval in auto mode", op.name);
                return self.queue(op, args.clone(), "full_render", reason, json!({})).map(GateOutcome::Hold);
            }
            return Ok(match self.gate_range(op, args)? {
                Some(pending) => GateOutcome::Hold(pending),
                None => GateOutcome::Pass(None),
            });
        }
        if op.scope == Scope::NewProject {
            if args.get("force") == Some(&Value::Bool(true)) && self.project_file.exists() {
                guard::check_shape(op.name, args, schema)?;
                let reason = format!("{} with force would replace the existing project (not undoable)", op.name);
                return self.queue(op, args.clone(), "replace_project", reason, json!({})).map(GateOutcome::Hold);
            }
            return Ok(GateOutcome::Pass(None));
        }
        if !(op.changes_project && op.scope == Scope::Project) { return Ok(GateOutcome::Pass(None)); }
        // Apply in memory to see what it would cut. Errors here are the op's own errors.
        let before = Project::load_draft(&self.project_file)?;
        let ctx = self.ctx(false);
        let applied = tapehand_ops::apply(&ctx, &before, op.name, args.clone())?;
        let Some(after) = &applied.project else { return Ok(GateOutcome::Pass(Some(applied))) };
        let rate = before.sample_rate.max(1);
        let max = (self.opts.max_cut_seconds.max(0.0) * rate as f64).round() as u64;
        let len = std::cell::OnceCell::new();
        let source_len = || *len.get_or_init(|| source_len(&ctx, &before));
        let long = guard::long_cuts(&before, after, max, source_len);
        if !long.is_empty() {
            let regions: Vec<Value> = long.iter().map(|r| guard::region_json(rate, *r)).collect();
            let reason = format!(
                "{} would cut {} region{} longer than {} s (the user approves long cuts in auto mode)",
                op.name,
                long.len(),
                if long.len() == 1 { "" } else { "s" },
                self.opts.max_cut_seconds
            );
            return self.queue(op, applied.args, "long_cut", reason, json!({ "regions": regions })).map(GateOutcome::Hold);
        }
        // The session's cut total: everything cut now that wasn't when the server started.
        let max_total = (self.opts.max_cut_total_seconds.max(0.0) * rate as f64).round() as u64;
        let cov_after = guard::coverage(after);
        let new_now = guard::newly_cut(&guard::coverage(&before), &cov_after);
        if new_now.is_empty() { return Ok(GateOutcome::Pass(Some(applied))); }
        let total = guard::total_cut(&guard::newly_cut(&self.baseline, &cov_after), max_total, source_len);
        if total <= max_total { return Ok(GateOutcome::Pass(Some(applied))); }
        let this_call = guard::total_cut(&new_now, 0, source_len);
        let reason = format!(
            "{} would bring the material cut in this session to {:.2} s, more than {} s in total (the user approves that much cutting in \
             auto mode)",
            op.name,
            total as f64 / rate as f64,
            self.opts.max_cut_total_seconds
        );
        let details = json!({
            "total_s": total as f64 / rate as f64,
            "this_call_s": this_call as f64 / rate as f64,
            "max_total_s": self.opts.max_cut_total_seconds,
        });
        self.queue(op, applied.args, "cut_total", reason, details).map(GateOutcome::Hold)
    }

    /// A render with a `range`: a preview, unless the range covers most of the program or is long.
    fn gate_range(&self, op: &'static OpSpec, args: &Value) -> Result<Option<Value>, OpError> {
        // Arguments the op would reject fall through: the op reports the error.
        let Ok(a) = serde_json::from_value::<tapehand_ops::ops::render::Args>(args.clone()) else { return Ok(None) };
        let Some(r) = a.range else { return Ok(None) };
        let Ok(project) = Project::load_draft(&self.project_file) else { return Ok(None) };
        let ctx = self.ctx(true);
        let Some(program) = tapehand_ops::apply(&ctx, &project, "info", json!({ "files": true }))
            .ok()
            .and_then(|i| i.report["output_frames"].as_u64())
            .filter(|&n| n > 0)
        else {
            return Ok(None);
        };
        let rate = project.sample_rate.max(1) as f64;
        let len = r.end.min(program).saturating_sub(r.start);
        let share = len as f64 / program as f64;
        let long = len as f64 > self.opts.max_preview_seconds.max(0.0) * rate;
        if share < FULL_RENDER_RATIO && !long { return Ok(None); }
        let reason = format!(
            "a {} whose range covers {:.0}% of the program ({:.1} s) counts as a full render ({:.0}% or more, or longer than {} s) and needs \
             the user's approval in auto mode",
            op.name,
            share * 100.0,
            len as f64 / rate,
            FULL_RENDER_RATIO * 100.0,
            self.opts.max_preview_seconds
        );
        let details = json!({ "range_frames": len, "program_frames": program, "share": share });
        self.queue(op, args.clone(), "full_render", reason, details).map(Some)
    }

    fn queue(&self, op: &OpSpec, args: Value, kind: &str, reason: String, extra: Value) -> Result<Value, OpError> {
        let project = self.project_file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let item = pending::Item { id: String::new(), project, op: op.name.to_string(), args, kind: kind.to_string(), reason, details: extra };
        let (id, file) = pending::add(&self.dir, item.clone())?;
        eprintln!("tapeh mcp: {} needs approval ({}), queued as {id}", op.name, item.reason);
        // A tool result can't ask the user anything, so it mustn't say that somebody will. It names only
        // the command that shows the request: an agent with a shell could run `tapeh approve` itself.
        let who = if self.opts.asks_after {
            "It is queued and the user will be asked to approve it after this session; don't retry it.".to_string()
        } else {
            format!(
                "It waits as request {id} until the user approves or rejects it. They aren't asked automatically, so tell them to run `{}`, \
                 which shows it and how to answer. The answer is theirs: don't give it yourself, and don't retry the call.",
                pending::command("requests", &self.project_file, None),
            )
        };
        let mut out = json!({
            "status": "needs_approval",
            "pending_id": id,
            "op": op.name,
            "args": item.args,
            "kind": kind,
            "reason": item.reason,
            "pending_file": file.display().to_string(),
            "next": format!("Not executed. {who} Continue with other work (previews with range, analysis, shorter edits)."),
        });
        if let (Some(o), Value::Object(e)) = (out.as_object_mut(), item.details) { o.extend(e); }
        Ok(out)
    }

    fn read_resource(&self, uri: &str) -> Option<String> {
        match uri {
            PROJECT_URI => std::fs::read_to_string(&self.project_file).ok(),
            RENDER_URI => self.last_render.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|v| serde_json::to_string_pretty(v).expect("JSON prints")),
            _ => None,
        }
    }
}

/// The longest track, in source samples (reads the files; None if none could be read).
fn source_len(ctx: &Ctx, p: &Project) -> Option<u64> {
    let info = tapehand_ops::apply(ctx, p, "info", json!({ "files": true })).ok()?;
    info.report["tracks"].as_array()?.iter().filter_map(|t| t["frames"].as_u64()).max()
}

fn result_ok(v: Value) -> CallToolResult {
    let mut r = CallToolResult::success(vec![ContentBlock::text(serde_json::to_string(&v).expect("JSON prints"))]);
    if v.is_object() { r.structured_content = Some(v); }
    r
}

fn result_err(e: &OpError) -> CallToolResult {
    let v = json!({ "error": e.to_json() });
    let mut r = CallToolResult::error(vec![ContentBlock::text(serde_json::to_string(&v).expect("JSON prints"))]);
    r.structured_content = Some(v);
    r
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        let caps = ServerCapabilities::builder().enable_tools().enable_resources().build();
        let mut imp = Implementation::new("tapeh", env!("CARGO_PKG_VERSION"));
        imp.title = Some("tapehand".into());
        let o = &self.0.opts;
        let mut text = format!(
            "tapehand: offline, deterministic audio mixing of one project, {}: podcasts, music, and the audio of videos and motion \
             pieces (place and loop audio with clip, fix the program length with master). Every tool is a tapehand op; \
             paths are relative to the project directory. Typical loop: info / analysis ops, then plan (dry-run a list of ops), then the \
             write ops, then render with range for a preview, then check again. Write ops accept dry_run. Every change is recorded and \
             undo reverts the last one.",
            self.0.project_file.display()
        );
        if o.gated() {
            text.push_str(&format!(
                " Approval gate on: a full render (no range, or a range covering {:.0}% or more of the program or longer than {} s), any cut \
                 longer than {} s and cutting more than {} s in total this session are queued for the user (status needs_approval) \
                 instead of run.",
                FULL_RENDER_RATIO * 100.0,
                o.max_preview_seconds,
                o.max_cut_seconds,
                o.max_cut_total_seconds
            ));
        }
        ServerConfig::new(caps).with_server_info(imp).with_instructions(text)
    }

    async fn list_tools(&self, _: Option<PaginatedRequestParams>, _: RequestContext<RoleServer>) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.0.tools.clone()))
    }

    async fn call_tool(&self, req: CallToolRequestParams, _: RequestContext<RoleServer>) -> Result<CallToolResponse, ErrorData> {
        let Some(op_name) = self.0.ops.get(req.name.as_ref()).map(|e| e.spec.name) else {
            return Err(ErrorData::invalid_params(format!("unknown tool {:?}", req.name), None));
        };
        let tool_key = req.name.to_string();
        let args = Value::Object(req.arguments.unwrap_or_default());
        let inner = self.0.clone();
        let out = tokio::task::spawn_blocking(move || inner.call(&inner.ops[&tool_key], args))
            .await
            .map_err(|e| ErrorData::internal_error(format!("{op_name} panicked: {e}"), None))?;
        Ok(match out {
            Ok(v) => result_ok(v),
            Err(e) => {
                eprintln!("tapeh mcp: {op_name} failed ({}): {}", e.kind(), e.message());
                result_err(&e)
            }
        }
        .into())
    }

    async fn list_resources(&self, _: Option<PaginatedRequestParams>, _: RequestContext<RoleServer>) -> Result<ListResourcesResult, ErrorData> {
        let mut items = vec![Resource::new(PROJECT_URI, "project")
            .with_description("The project file (*.tapeh.json) as it is on disk now.")
            .with_mime_type("application/json")];
        if self.0.last_render.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            items.push(
                Resource::new(RENDER_URI, "latest render")
                    .with_description("The report of the last render this server ran (output, hash, peaks, loudness).")
                    .with_mime_type("application/json"),
            );
        }
        Ok(ListResourcesResult::with_all_items(items))
    }

    async fn read_resource(&self, req: ReadResourceRequestParams, _: RequestContext<RoleServer>) -> Result<ReadResourceResponse, ErrorData> {
        match self.0.read_resource(&req.uri) {
            Some(text) => Ok(ReadResourceResult::new(vec![ResourceContents::text(text, req.uri).with_mime_type("application/json")]).into()),
            None => Err(ErrorData::resource_not_found(format!("no resource {:?}", req.uri), None)),
        }
    }
}

/// Serve `opts.project` over stdio until the client closes stdin. Blocks.
pub fn run(opts: Options) -> Result<(), String> {
    let server = Server::new(opts);
    let inner = &server.0;
    if !inner.dir.is_dir() {
        return Err(format!("the project directory {} doesn't exist", inner.dir.display()));
    }
    eprintln!(
        "tapeh mcp: serving {} ({} tools{})",
        inner.project_file.display(),
        inner.tools.len(),
        if inner.opts.gated() {
            format!(", approval gate on: full renders, cuts > {} s, > {} s cut in total", inner.opts.max_cut_seconds, inner.opts.max_cut_total_seconds)
        } else {
            String::new()
        }
    );
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().map_err(|e| format!("cannot start the runtime: {e}"))?;
    let result = rt.block_on(async move {
        let service = server.serve(rmcp::transport::stdio()).await.map_err(|e| format!("MCP initialization failed: {e}"))?;
        service.waiting().await.map_err(|e| format!("MCP server stopped: {e}"))?;
        Ok::<(), String>(())
    });
    // Tokio's stdin reader is a blocking thread that can keep the runtime from shutting down.
    rt.shutdown_background();
    result
}
