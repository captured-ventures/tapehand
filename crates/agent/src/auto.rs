//! `tapeh auto`: one headless Claude Code session on a project, then tapehand's own verdict.
//!
//! 1. Write a temporary MCP config (`.tapeh/auto-<run>.mcp.json`) that runs this same `tapeh`
//!    binary as `mcp <project> --auto-mode [--yes] [--plugins] --max-cut-seconds S --max-cut-total-seconds T`.
//! 2. Spawn `claude` ([claude_args] lists the flags and why) with the prompt on stdin, and read its
//!    stream-json events: each is appended to `.tapeh/auto-log.jsonl` with the run id and a
//!    timestamp, and summarized on stderr ([crate::stream]).
//! 3. After Claude exits, run the preset's checks ([crate::verify]) on the project as it is.
//! 4. Show the calls the approval gate queued (`.tapeh/pending.json`, this project's items) and,
//!    when there is someone to ask, run the approved ones through the ops layer (`run_file`, the
//!    CLI's code path) and verify again.
//!
//! The report's `exit_code` is 0 when every check passes and [EXIT_CHECKS_FAILED] otherwise; an
//! error before or while starting Claude is an [OpError] (2 usage, 3 validation, 4 I/O, which
//! includes "claude not found").

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::{Duration, Instant};

use tapehand_mcp::pending::{self, Item};
use tapehand_ops::{Ctx, OpError, Plugins};
use tapehand_project::Project;
use serde_json::{json, Value};

use crate::presets::{Criteria, Preset};
use crate::stream::{Summary, SERVER, TOOL_PREFIX};
use crate::util;
use crate::verify::{self, Check, Forbidden};

/// Exit code when Claude ran but the project fails a check.
pub const EXIT_CHECKS_FAILED: u8 = 5;

/// The environment variable naming the `claude` executable (tests point it at a fake).
pub const CLAUDE_BIN_ENV: &str = "TAPEH_CLAUDE_BIN";

/// Where the answers to the approval questions come from.
#[derive(Clone, Debug)]
pub enum Approvals {
    /// Ask on the terminal (stdin / stderr).
    Ask,
    /// Answers given up front, one per item in order (`true` = approve); items past the end are
    /// left pending. For tests and scripts.
    Answers(Vec<bool>),
    /// Nobody to ask: leave everything pending and list it.
    Leave,
}

#[derive(Clone, Debug)]
pub struct AutoOptions {
    pub project: PathBuf,
    pub goal: String,
    pub preset: Preset,
    pub criteria: Criteria,
    pub max_turns: u32,
    pub max_budget_usd: f64,
    pub model: Option<String>,
    /// Approve everything up front (the MCP gate is off).
    pub yes: bool,
    pub max_cut_seconds: f64,
    pub max_cut_total_seconds: f64,
    /// The `claude` executable (default: [CLAUDE_BIN_ENV], then `claude` on PATH).
    pub claude_bin: Option<String>,
    /// Extra arguments appended to the `claude` command line.
    pub claude_args: Vec<String>,
    /// Stop Claude after this long.
    pub timeout: Duration,
    pub approvals: Approvals,
    /// Source regions no cut may touch (eval tasks).
    pub forbidden: Vec<Forbidden>,
    /// Print progress lines on stderr.
    pub progress: bool,
    /// Put this before each progress line.
    pub progress_prefix: String,
    /// The `tapeh` binary the MCP config runs (default: this executable).
    pub tapeh_exe: Option<PathBuf>,
    /// Let the session use the plugins installed here.
    pub plugins: bool,
}

impl AutoOptions {
    pub fn new(project: impl Into<PathBuf>, goal: impl Into<String>, preset: Preset) -> Self {
        AutoOptions {
            project: project.into(),
            goal: goal.into(),
            preset,
            criteria: preset.criteria(),
            max_turns: 40,
            max_budget_usd: 2.0,
            model: None,
            yes: false,
            max_cut_seconds: 30.0,
            max_cut_total_seconds: 120.0,
            claude_bin: None,
            claude_args: Vec::new(),
            timeout: Duration::from_secs(60 * 60),
            approvals: Approvals::Leave,
            forbidden: Vec::new(),
            progress: true,
            progress_prefix: String::new(),
            tapeh_exe: None,
            plugins: false,
        }
    }
}

/// The `claude` command line (the prompt goes on stdin), most restrictive first:
///
/// - `-p` (print mode: one non-interactive session) with `--output-format stream-json
///   --verbose` (stream-json needs `--verbose` in print mode);
/// - `--mcp-config <file> --strict-mcp-config`: the tapeh server and no other MCP server from any
///   settings (claude.ai connectors are also turned off with `ENABLE_CLAUDEAI_MCP_SERVERS=false`
///   in the child's environment);
/// - `--tools ""`: no built-in tools at all (no Bash, Edit, Read, Web, Task, ...). `--allowedTools`
///   alone would only pre-approve the tapeh tools, not take the others away;
/// - `--allowedTools mcp__tapeh__*`: the tapeh tools run without a permission prompt;
/// - `--permission-mode dontAsk` and `--permission-prompts none`: anything not pre-approved is
///   refused, never asked about;
/// - `--restricted`: user, project and local settings files are ignored (so no allow rules,
///   hooks or default permission mode from them leak in);
/// - `--max-turns N` (accepted by Claude Code 2.1.354 but not listed in `claude --help`) and
///   `--max-budget-usd X`; `--model M` when given; then `extra` as is.
pub fn claude_args(config: &Path, max_turns: u32, max_budget_usd: f64, model: Option<&str>, extra: &[String]) -> Vec<String> {
    let mut a: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--mcp-config",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    a.push(config.display().to_string());
    let allowed = format!("{TOOL_PREFIX}*");
    for s in ["--strict-mcp-config", "--tools", "", "--allowedTools", allowed.as_str(), "--permission-mode", "dontAsk", "--permission-prompts", "none", "--restricted", "--max-turns"] {
        a.push(s.to_string());
    }
    a.push(max_turns.to_string());
    a.push("--max-budget-usd".into());
    a.push(format!("{max_budget_usd}"));
    if let Some(m) = model {
        a.push("--model".into());
        a.push(m.to_string());
    }
    a.extend(extra.iter().cloned());
    a
}

/// The MCP config: this `tapeh` serving the project in auto mode.
pub fn mcp_config(tapeh: &Path, project_file: &Path, yes: bool, plugins: bool, max_cut_seconds: f64, max_cut_total_seconds: f64) -> Value {
    let mut args = vec![
        "mcp".to_string(),
        project_file.display().to_string(),
        "--auto-mode".into(),
        "--max-cut-seconds".into(),
        format!("{max_cut_seconds}"),
        "--max-cut-total-seconds".into(),
        format!("{max_cut_total_seconds}"),
    ];
    if plugins { args.push("--plugins".into()); }
    if yes { args.push("--yes".into()); }
    json!({ "mcpServers": { SERVER: { "type": "stdio", "command": tapeh.display().to_string(), "args": args } } })
}

/// The install hint for a missing `claude`.
pub fn not_found(name: &str) -> OpError {
    OpError::Io(format!(
        "{name:?} (Claude Code) was not found. tapeh auto runs headless Claude Code with your Claude Code login: install it \
         (https://docs.anthropic.com/en/docs/claude-code, e.g. `npm install -g @anthropic-ai/claude-code`), run `claude` once to log in, \
         and make sure it is on PATH, or point --claude-bin or {CLAUDE_BIN_ENV} at it"
    ))
}

/// Resolve the `claude` executable.
pub fn resolve_claude(given: Option<&str>) -> Result<PathBuf, OpError> {
    let name = match given {
        Some(g) => g.to_string(),
        None => std::env::var(CLAUDE_BIN_ENV).ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "claude".into()),
    };
    util::find_program(&name).ok_or_else(|| not_found(&name))
}

/// `.tapeh/auto-log.jsonl`: one JSON object per line, `{"run", "ts", "source", "event"}`.
struct Log {
    file: std::fs::File,
    run: String,
}

impl Log {
    fn open(path: &Path, run: &str) -> Result<Log, OpError> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| OpError::Io(format!("cannot open {}: {e}", path.display())))?;
        Ok(Log { file, run: run.to_string() })
    }
    fn write(&mut self, source: &str, event: Value) {
        let line = json!({ "run": self.run, "ts": util::now(), "source": source, "event": event });
        // A log write failure must not end the run; it is reported once on stderr.
        if let Err(e) = writeln!(self.file, "{line}") { eprintln!("tapeh auto: cannot write the log: {e}"); }
        let _ = self.file.flush();
    }
}

enum Msg {
    Out(Vec<u8>),
    OutEnd,
    Err(String),
}

/// Run Claude, verify, handle approvals. The report (JSON) carries `exit_code`.
pub fn run(opts: &AutoOptions) -> Result<Value, OpError> {
    if opts.goal.trim().is_empty() { return Err(OpError::Usage("--goal: empty".into())); }
    if opts.max_turns == 0 { return Err(OpError::Usage("--max-turns must be at least 1".into())); }
    if !(opts.max_budget_usd.is_finite() && opts.max_budget_usd > 0.0) { return Err(OpError::Usage("--max-budget-usd must be a positive number".into())); }
    for (n, v) in [("--max-cut-seconds", opts.max_cut_seconds), ("--max-cut-total-seconds", opts.max_cut_total_seconds)] {
        if !(v.is_finite() && v >= 0.0) { return Err(OpError::Usage(format!("{n} must be a number >= 0"))); }
    }
    let project_file = tapehand_mcp::guard::absolute(&opts.project);
    let before = Project::load(&project_file)?;
    let plugins = opts.plugins.then(Plugins::here);
    match &plugins {
        // without the helper no plugin runs: say so before spending anything
        Some(p) => { p.host_exe()?; }
        None => {
            let used: Vec<String> = before.tracks.iter().flat_map(|t| &t.inserts).chain(before.buses.iter().flat_map(|b| &b.inserts))
                .filter(|i| i.kind.is_plugin() && !i.bypass).map(|i| i.plugin.as_ref().map_or_else(|| i.id.clone(), |p| p.name.clone())).collect();
            if !used.is_empty() { return Err(OpError::Usage(format!("the project uses plugins ({}): start with --plugins to let the session run them, or bypass them first", used.join(", ")))); }
        }
    }
    let mut criteria = opts.criteria.clone();
    // The picture is given, not something to adjust: hold the run to the length and the cuts the
    // project started with.
    if opts.preset == Preset::VideoMix {
        if criteria.program_length.is_none() { criteria.program_length = before.timeline.length; }
        if criteria.cuts.is_empty() { criteria.cuts = before.timeline.edits; }
    }
    let criteria = &criteria;
    let claude = resolve_claude(opts.claude_bin.as_deref())?;
    let tapeh = match &opts.tapeh_exe {
        Some(p) => p.clone(),
        None => std::env::current_exe().map_err(|e| OpError::Io(format!("cannot find the tapeh executable: {e}")))?,
    };
    let dir = tapehand_project::project_dir(&project_file);
    let state = dir.join(".tapeh");
    std::fs::create_dir_all(&state).map_err(|e| OpError::Io(format!("cannot create {}: {e}", state.display())))?;
    let project_name = project_file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();

    let run_id = util::run_id();
    let log_path = state.join("auto-log.jsonl");
    let mut log = Log::open(&log_path, &run_id)?;
    let say = |line: &str| {
        if opts.progress { eprintln!("{}{line}", opts.progress_prefix); }
    };

    let config_path = state.join(format!("auto-{run_id}.mcp.json"));
    let config = mcp_config(&tapeh, &project_file, opts.yes, opts.plugins, opts.max_cut_seconds, opts.max_cut_total_seconds);
    std::fs::write(&config_path, serde_json::to_string_pretty(&config).expect("JSON prints"))
        .map_err(|e| OpError::Io(format!("cannot write {}: {e}", config_path.display())))?;
    let prompt = crate::presets::prompt(opts.preset, criteria, &opts.goal, &project_name, opts.max_cut_seconds, opts.max_cut_total_seconds, opts.yes, opts.plugins);
    let args = claude_args(&config_path, opts.max_turns, opts.max_budget_usd, opts.model.as_deref(), &opts.claude_args);
    let pending_before: Vec<String> = pending::load(&dir).map(|p| p.items.into_iter().map(|i| i.id).collect()).unwrap_or_default();

    log.write("tapeh", json!({
        "type": "run_start", "tapeh_version": env!("CARGO_PKG_VERSION"), "project": project_file.display().to_string(),
        "preset": opts.preset.name(), "goal": opts.goal, "criteria": criteria, "forbidden_cuts": opts.forbidden,
        "claude_bin": claude.display().to_string(), "claude_args": args, "mcp_config": config, "prompt": prompt,
        "yes": opts.yes, "plugins": opts.plugins, "max_turns": opts.max_turns, "max_budget_usd": opts.max_budget_usd,
    }));
    say(&format!("tapeh auto: run {run_id}, preset {}, budget ${}, at most {} turns", opts.preset.name(), opts.max_budget_usd, opts.max_turns));

    let spawned = Command::new(&claude)
        .args(&args)
        .current_dir(&dir)
        .env("ENABLE_CLAUDEAI_MCP_SERVERS", "false")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_file(&config_path);
            log.write("tapeh", json!({ "type": "run_error", "message": format!("cannot start {}: {e}", claude.display()) }));
            return Err(if e.kind() == std::io::ErrorKind::NotFound { not_found(&claude.display().to_string()) } else { OpError::Io(format!("cannot start {}: {e}", claude.display())) });
        }
    };
    let started = Instant::now();
    let mut stdin = child.stdin.take().expect("piped");
    let prompt_bytes = prompt.clone().into_bytes();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&prompt_bytes);
        // dropping stdin closes it: claude -p reads the prompt to the end
    });
    let (tx, rx) = channel::<Msg>();
    let out = child.stdout.take().expect("piped");
    let txo = tx.clone();
    std::thread::spawn(move || {
        let mut r = BufReader::new(out);
        loop {
            let mut buf = Vec::new();
            match r.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if txo.send(Msg::Out(buf)).is_err() { return; }
                }
            }
        }
        let _ = txo.send(Msg::OutEnd);
    });
    let err = child.stderr.take().expect("piped");
    std::thread::spawn(move || {
        let mut r = BufReader::new(err);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match r.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx.send(Msg::Err(String::from_utf8_lossy(&buf).trim_end().to_string())).is_err() { return; }
                }
            }
        }
    });

    let mut summary = Summary::default();
    let mut stderr_tail: std::collections::VecDeque<String> = Default::default();
    let mut stopped_by: Option<&str> = None;
    let deadline = started + opts.timeout;
    // Claude Code enforces --max-turns; this is a backstop in case the flag is ignored.
    let turn_backstop = opts.max_turns as usize + 3;
    let mut out_open = true;
    while out_open {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Msg::Out(bytes)) => {
                let line = String::from_utf8_lossy(&bytes);
                let line = line.trim();
                if line.is_empty() { continue; }
                match serde_json::from_str::<Value>(line) {
                    Ok(v) => {
                        for l in summary.handle(&v) { say(&l); }
                        log.write("claude", v);
                    }
                    Err(_) => {
                        summary.unparsed_line();
                        log.write("claude", json!({ "type": "unparsed", "line": line }));
                    }
                }
                if stopped_by.is_none() && summary.assistant_messages > turn_backstop {
                    stopped_by = Some("turn_limit");
                    say(&format!("tapeh auto: {} assistant messages, past --max-turns {}: stopping claude", summary.assistant_messages, opts.max_turns));
                    let _ = child.kill();
                }
            }
            Ok(Msg::Err(l)) => {
                log.write("claude-stderr", json!({ "line": l }));
                if stderr_tail.len() == 20 { stderr_tail.pop_front(); }
                stderr_tail.push_back(l);
            }
            Ok(Msg::OutEnd) => out_open = false,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => out_open = false,
        }
        if stopped_by.is_none() && Instant::now() > deadline {
            stopped_by = Some("timeout");
            say(&format!("tapeh auto: timeout after {} s: stopping claude", opts.timeout.as_secs()));
            let _ = child.kill();
        }
    }
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| OpError::Io(format!("waiting for claude: {e}")))? { break st; }
        if Instant::now() > deadline + Duration::from_secs(10) {
            let _ = child.kill();
        }
        // stderr may still be draining
        while let Ok(Msg::Err(l)) = rx.try_recv() {
            log.write("claude-stderr", json!({ "line": l }));
            if stderr_tail.len() == 20 { stderr_tail.pop_front(); }
            stderr_tail.push_back(l);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // Late stderr lines.
    while let Ok(m) = rx.recv_timeout(Duration::from_millis(200)) {
        if let Msg::Err(l) = m {
            log.write("claude-stderr", json!({ "line": l }));
            if stderr_tail.len() == 20 { stderr_tail.pop_front(); }
            stderr_tail.push_back(l);
        }
    }
    let _ = writer.join();
    let _ = std::fs::remove_file(&config_path);
    let elapsed = started.elapsed().as_secs_f64();
    log.write("tapeh", json!({ "type": "claude_exit", "exit_code": status.code(), "stopped_by": stopped_by, "seconds": elapsed,
        "result": summary.result_json(), "stderr_tail": stderr_tail }));
    if !status.success() && summary.result.is_none() {
        say(&format!("tapeh auto: claude exited with {:?} and no result{}", status.code(), if stderr_tail.is_empty() { String::new() } else { format!(": {}", stderr_tail.iter().cloned().collect::<Vec<_>>().join(" | ")) }));
    }

    say("tapeh auto: verifying the result (tapehand's own measurements)");
    let mut checks = verify::verify(&project_file, opts.preset, criteria, &opts.forbidden, plugins.clone());
    for c in &checks { say(&check_line(c)); }
    log.write("tapeh", json!({ "type": "verify", "checks": checks, "pass": verify::all_pass(&checks) }));

    // Approvals.
    let items: Vec<Item> = pending::load(&dir)?.items.into_iter().filter(|i| i.project == project_name).collect();
    let mut decisions = Vec::new();
    let mut handled = Vec::new();
    let mut executed = 0usize;
    let mut answers = match &opts.approvals {
        Approvals::Answers(a) => Some(a.iter().copied()),
        _ => None,
    };
    if !items.is_empty() { say(&format!("tapeh auto: {} call{} waiting for approval", items.len(), if items.len() == 1 { "" } else { "s" })); }
    for item in &items {
        let this_run = !pending_before.contains(&item.id);
        let desc = describe(item);
        let mut d = json!({ "id": item.id, "op": item.op, "kind": item.kind, "args": item.args, "reason": item.reason, "from_this_run": this_run });
        if item.op == "undo" {
            // An undo queued during the session would now undo whatever was recorded last.
            d["decision"] = "dropped".into();
            d["note"] = "an undo queued during the session would undo a different change now; dropped, not run".into();
            say(&format!("  {} {desc}: dropped (an undo queued earlier would undo a different change now)", item.id));
            if !matches!(opts.approvals, Approvals::Leave) { handled.push(item.id.clone()); }
            decisions.push(d);
            continue;
        }
        let answer = match &opts.approvals {
            Approvals::Leave => None,
            Approvals::Answers(_) => answers.as_mut().and_then(|a| a.next()),
            Approvals::Ask => ask(&format!("  {} {desc}\n    reason: {}\n    run it now? [y/N] ", item.id, item.reason)),
        };
        match answer {
            None => {
                d["decision"] = "left_pending".into();
                say(&format!("  {} {desc}: left pending (run it with: tapeh op {} {} --args '{}')", item.id, item.op, project_file.display(), item.args));
            }
            Some(false) => {
                d["decision"] = "declined".into();
                handled.push(item.id.clone());
                say(&format!("  {} {desc}: declined, dropped", item.id));
            }
            Some(true) => {
                d["decision"] = "approved".into();
                handled.push(item.id.clone());
                match execute(&project_file, &dir, item, plugins.clone()) {
                    Ok(v) => {
                        executed += 1;
                        say(&format!("  {} {desc}: done", item.id));
                        d["executed"] = true.into();
                        d["result"] = v;
                    }
                    Err(e) => {
                        say(&format!("  {} {desc}: failed: {}", item.id, e.message()));
                        d["executed"] = false.into();
                        d["error"] = e.to_json();
                    }
                }
            }
        }
        log.write("tapeh", json!({ "type": "approval", "item": d }));
        decisions.push(d);
    }
    if !handled.is_empty() { pending::remove(&dir, &handled)?; }
    let mut checks_before = Value::Null;
    if executed > 0 {
        say("tapeh auto: verifying again after the approved calls");
        let again = verify::verify(&project_file, opts.preset, criteria, &opts.forbidden, plugins.clone());
        for c in &again { say(&check_line(c)); }
        log.write("tapeh", json!({ "type": "verify", "after_approvals": true, "checks": again, "pass": verify::all_pass(&again) }));
        checks_before = serde_json::to_value(&checks).expect("checks serialize");
        checks = again;
    }
    let still_pending: Vec<Item> = pending::load(&dir)?.items.into_iter().filter(|i| i.project == project_name).collect();
    let pass = verify::all_pass(&checks);
    let exit_code = if pass { 0 } else { EXIT_CHECKS_FAILED };
    let gated: Vec<Value> = summary.calls.iter().filter_map(|c| c.needs_approval.as_ref().map(|k| json!({ "tool": c.name, "kind": k }))).collect();
    let report = json!({
        "run_id": run_id,
        "project": project_file.display().to_string(),
        "preset": opts.preset.name(),
        "goal": opts.goal,
        "pass": pass,
        "exit_code": exit_code,
        "checks": checks,
        "checks_before_approvals": checks_before,
        "claude": {
            "bin": claude.display().to_string(),
            "args": args,
            "exit_code": status.code(),
            "stopped_by": stopped_by,
            "seconds": (elapsed * 10.0).round() / 10.0,
            "result": summary.result_json(),
            "assistant_messages": summary.assistant_messages,
            "events": summary.events,
            "stderr_tail": stderr_tail,
        },
        "cost_usd": summary.cost_usd(),
        "turns": summary.turns(),
        "tool_calls": summary.calls.len(),
        "tool_errors": summary.calls.iter().filter(|c| c.is_error == Some(true)).count(),
        "gated_calls": gated,
        "tool_violations": summary.violations,
        "approvals": decisions,
        "pending": still_pending,
        "log_file": log_path.display().to_string(),
    });
    log.write("tapeh", json!({ "type": "run_end", "pass": pass, "exit_code": exit_code, "cost_usd": summary.cost_usd(), "turns": summary.turns(),
        "tool_calls": summary.calls.len(), "pending": still_pending.len() }));
    Ok(report)
}

fn check_line(c: &Check) -> String {
    format!("  {} {}: {}", if c.skipped { "n/a " } else if c.pass { "PASS" } else { "FAIL" }, c.name, c.summary)
}

/// One line describing a queued call.
fn describe(i: &Item) -> String {
    let mut s = format!("{} ({})", i.op, i.kind);
    if let Some(o) = i.args["output"].as_str() { s.push_str(&format!(" output {o}")); }
    if let Some(a) = i.args["action"].as_str() { s.push_str(&format!(" {a}")); }
    if let (Some(a), Some(b)) = (i.args["start"].as_u64(), i.args["end"].as_u64()) {
        s.push_str(&format!(" {:.2}..{:.2} s", a as f64 / 48_000.0, b as f64 / 48_000.0));
    }
    s
}

/// Ask a y/n question on the terminal (None when stdin is closed).
fn ask(q: &str) -> Option<bool> {
    eprint!("{q}");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")),
    }
}

/// Run an approved call through the ops layer, with the MCP server's path and output guards
/// (the pending file is plain JSON someone could have edited).
fn execute(project_file: &Path, dir: &Path, item: &Item, plugins: Option<Plugins>) -> Result<Value, OpError> {
    let op = tapehand_ops::find(&item.op).ok_or_else(|| OpError::Usage(format!("unknown op {:?}", item.op)))?;
    tapehand_mcp::guard::check_paths(&item.args, dir, &[])?;
    if op.kind == tapehand_ops::Kind::Destructive && !op.changes_project {
        let project = Project::load_draft(project_file).ok();
        tapehand_mcp::guard::check_outputs(&item.args, dir, project_file, project.as_ref())?;
    }
    let o = tapehand_ops::run(&Ctx { plugins, ..Ctx::for_file(project_file) }, &item.op, item.args.clone())?;
    let a = o.applied;
    Ok(if a.op.changes_project { json!({ "op": a.op.name, "written": o.written, "changes": a.changes }) } else { a.report })
}

/// The report for people (stdout without --json).
pub fn human(report: &Value) -> String {
    let mut s = String::new();
    let checks = report["checks"].as_array().map_or(&[][..], Vec::as_slice);
    let passed = checks.iter().filter(|c| c["pass"] == true).count();
    s.push_str(&format!(
        "{}: {passed}/{} checks pass (preset {}, run {})\n",
        if report["pass"] == true { "PASS" } else { "FAIL" },
        checks.len(),
        report["preset"].as_str().unwrap_or(""),
        report["run_id"].as_str().unwrap_or("")
    ));
    for c in checks {
        s.push_str(&format!(
            "  {} {}: {}\n",
            if c["skipped"] == true { "n/a " } else if c["pass"] == true { "PASS" } else { "FAIL" },
            c["name"].as_str().unwrap_or(""),
            c["summary"].as_str().unwrap_or("")
        ));
    }
    let r = &report["claude"]["result"];
    s.push_str(&format!(
        "claude: {}, {} turns, cost {}, {} tool calls ({} errors){}\n",
        r["subtype"].as_str().unwrap_or("no result"),
        report["turns"].as_u64().map_or("?".into(), |t| t.to_string()),
        report["cost_usd"].as_f64().map_or("unknown".into(), |c| format!("${c:.4}")),
        report["tool_calls"],
        report["tool_errors"],
        report["claude"]["stopped_by"].as_str().map_or(String::new(), |b| format!(", stopped by tapeh: {b}")),
    ));
    if let Some(v) = report["tool_violations"].as_array().filter(|v| !v.is_empty()) {
        s.push_str(&format!("warning: claude tried non-tapeh tools: {}\n", v.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")));
    }
    if let Some(t) = r["summary"].as_str() {
        s.push_str("claude's summary (not trusted; the checks above are tapehand's own):\n");
        for l in t.lines().take(12) { s.push_str(&format!("  | {l}\n")); }
    }
    if let Some(p) = report["pending"].as_array().filter(|p| !p.is_empty()) {
        s.push_str(&format!("{} call{} still waiting for approval (.tapeh/pending.json):\n", p.len(), if p.len() == 1 { "" } else { "s" }));
        for i in p {
            s.push_str(&format!("  {} {} ({}): {}\n", i["id"].as_str().unwrap_or(""), i["op"].as_str().unwrap_or(""), i["kind"].as_str().unwrap_or(""), i["reason"].as_str().unwrap_or("")));
            s.push_str(&format!("    tapeh op {} {} --args '{}'\n", i["op"].as_str().unwrap_or(""), report["project"].as_str().unwrap_or(""), i["args"]));
        }
    }
    s.push_str(&format!("log: {}", report["log_file"].as_str().unwrap_or("")));
    s
}

/// Read a whole file into a string (for tests and eval).
pub fn read_text(p: &Path) -> Result<String, OpError> {
    let mut s = String::new();
    std::fs::File::open(p).and_then(|mut f| f.read_to_string(&mut s)).map_err(|e| OpError::Io(format!("cannot read {}: {e}", p.display())))?;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_restricts_claude_to_tapeh() {
        let a = claude_args(Path::new("cfg.json"), 12, 0.5, Some("sonnet"), &["--effort".into(), "low".into()]);
        let s = a.join(" ");
        for f in ["-p", "--output-format stream-json", "--verbose", "--mcp-config cfg.json", "--strict-mcp-config", "--allowedTools mcp__tapeh__*",
            "--permission-mode dontAsk", "--permission-prompts none", "--restricted", "--max-turns 12", "--max-budget-usd 0.5", "--model sonnet"] {
            assert!(s.contains(f), "{f} missing: {s}");
        }
        let t = a.iter().position(|x| x == "--tools").unwrap();
        assert_eq!(a[t + 1], "", "--tools \"\": no built-in tools");
        assert_eq!(&a[a.len() - 2..], ["--effort", "low"]);
        assert!(!claude_args(Path::new("c"), 1, 1.0, None, &[]).contains(&"--model".to_string()));
    }

    #[test]
    fn the_mcp_config_runs_tapeh_in_auto_mode() {
        let c = mcp_config(Path::new("/bin/tapeh"), Path::new("/p/show.tapeh.json"), false, false, 30.0, 120.0);
        let s = &c["mcpServers"]["tapeh"];
        assert_eq!(s["type"], "stdio");
        assert_eq!(s["args"], json!(["mcp", Path::new("/p/show.tapeh.json").display().to_string(), "--auto-mode", "--max-cut-seconds", "30", "--max-cut-total-seconds", "120"]));
        let c = mcp_config(Path::new("/bin/tapeh"), Path::new("/p/show.tapeh.json"), true, true, 2.5, 60.0);
        assert!(c["mcpServers"]["tapeh"]["args"].as_array().unwrap().ends_with(&["--plugins".into(), "--yes".into()]));
    }

    #[test]
    fn a_missing_claude_is_an_io_error_with_a_hint() {
        let e = resolve_claude(Some("tapeh-no-such-claude-binary")).unwrap_err();
        assert_eq!(e.code(), 4);
        assert!(e.message().contains("npm install -g @anthropic-ai/claude-code"), "{e}");
    }
}
