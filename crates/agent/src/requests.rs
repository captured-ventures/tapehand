//! Requests: the calls an agent made that wait for the user (`tapeh requests`, `tapeh approve`,
//! `tapeh reject`, and the questions of `tapeh auto`). The server holds them ([tapehand_mcp],
//! "Approval gate"); an approval is the user's answer, and running an approved one happens here.
//!
//! The list (`.tapeh/pending.json`) is plain JSON that anyone can edit, so what it asks for is
//! checked again before it runs, like a call from the agent itself.

use std::path::{Path, PathBuf};

use tapehand_mcp::guard;
use tapehand_mcp::pending::{self, command, Item};
use tapehand_ops::paths::{absolute, is_file};
use tapehand_ops::{Ctx, OpError, Plugins};
use tapehand_project::{project_dir, Project};
use serde_json::{json, Value};

/// Why a held undo doesn't run.
pub const UNDO_DROPPED: &str = "it was asked for earlier, and would undo a different change now";

/// The requests for this project (one folder can hold several projects, and has one list).
pub fn waiting(project_file: &Path) -> Result<Vec<Item>, OpError> {
    let dir = project_dir(project_file);
    Ok(pending::load(&dir)?.items.into_iter().filter(|i| is_file(&dir.join(&i.project), project_file)).collect())
}

/// [waiting], for a project the user typed: a wrong name would otherwise look like an empty list.
fn waiting_in(project_file: &Path) -> Result<Vec<Item>, OpError> {
    let items = waiting(project_file)?;
    if items.is_empty() && !project_file.exists() { return Err(OpError::Io(format!("there is no project file {}", project_file.display()))); }
    Ok(items)
}

/// How a request may run when it is approved.
#[derive(Clone, Debug, Default)]
pub struct Limits {
    /// Folders outside the project's that it may name.
    pub allow: Vec<PathBuf>,
    /// The installed plugins, if it may run them.
    pub plugins: Option<Plugins>,
    /// Report what it would do; write nothing.
    pub dry_run: bool,
}

/// Run a request through the ops layer, after the same path and output checks as in the server.
/// The list is left as it is.
pub fn execute(project_file: &Path, item: &Item, limits: &Limits) -> Result<Value, OpError> {
    let dir = project_dir(project_file);
    let op = tapehand_ops::find(&item.op).ok_or_else(|| OpError::Usage(format!("unknown op {:?}", item.op)))?;
    guard::check_paths(&item.args, &dir, &limits.allow)?;
    if tapehand_mcp::tools::writes_output(op) {
        let project = Project::load_draft(project_file).ok();
        guard::check_outputs(&item.args, &dir, project_file, project.as_ref())?;
    }
    let ctx = Ctx { plugins: limits.plugins.clone(), dry_run: limits.dry_run, ..Ctx::for_file(project_file) };
    let o = tapehand_ops::run(&ctx, &item.op, item.args.clone())?;
    let a = o.applied;
    Ok(if a.op.changes_project { json!({ "op": a.op.name, "dry_run": o.dry_run, "written": o.written, "changes": a.changes, "report": a.report }) } else { a.report })
}

/// One line describing a request. The words in it are the agent's: without control characters, which
/// could make a terminal show something else than what will run.
pub fn describe(i: &Item) -> String {
    let mut s = format!("{} ({})", i.op, i.kind);
    if let Some(o) = i.args["output"].as_str() { s.push_str(&format!(" output {o}")); }
    if let Some(a) = i.args["action"].as_str() { s.push_str(&format!(" {a}")); }
    if let (Some(a), Some(b)) = (i.args["start"].as_u64(), i.args["end"].as_u64()) {
        s.push_str(&format!(" {:.2}..{:.2} s", a as f64 / 48_000.0, b as f64 / 48_000.0));
    }
    plain(&s)
}

fn plain(s: &str) -> String { s.chars().map(|c| if c.is_control() { '?' } else { c }).collect() }

/// `tapeh requests`: what waits, as JSON and for people.
pub fn list(project: &Path) -> Result<(Value, String), OpError> {
    let file = absolute(project);
    let items = waiting_in(&file)?;
    let mut text = match items.len() {
        0 => "nothing is waiting for your approval".to_string(),
        1 => "1 request is waiting for your approval:".to_string(),
        n => format!("{n} requests are waiting for your approval:"),
    };
    for i in &items {
        // all of the arguments: they are what will run, and the line above names only some
        text.push_str(&format!("\n  {} {}\n    reason: {}\n    arguments: {}", plain(&i.id), describe(i), plain(&i.reason), plain(&i.args.to_string())));
        text.push_str(&format!("\n    approve: {}\n    reject:  {}", command("approve", project, Some(&i.id)), command("reject", project, Some(&i.id))));
    }
    Ok((json!({ "project": file.display().to_string(), "requests": items }), text))
}

fn find(file: &Path, id: &str) -> Result<Item, OpError> {
    let items = waiting_in(file)?;
    let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
    items.into_iter().find(|i| i.id == id).ok_or_else(|| {
        OpError::Invalid(format!("no request {id:?} is waiting for {} (waiting: {})", file.display(), if ids.is_empty() { "none".into() } else { ids.join(", ") }))
    })
}

fn answer(item: &Item, decision: &str) -> Value {
    json!({ "id": item.id, "op": item.op, "kind": item.kind, "args": item.args, "reason": item.reason, "decision": decision })
}

/// `tapeh approve`: run a request and take it off the list. When it fails, or on a dry run, it
/// stays. A held undo is taken off without running it ([UNDO_DROPPED]).
pub fn approve(project: &Path, id: &str, limits: &Limits) -> Result<Value, OpError> {
    let file = absolute(project);
    let item = find(&file, id)?;
    let mut out;
    if item.op == "undo" {
        out = answer(&item, "dropped");
        out["executed"] = false.into();
        out["note"] = format!("not run: {UNDO_DROPPED}. To undo the last change, run tapeh undo").into();
    } else {
        let result = execute(&file, &item, limits).map_err(|e| {
            let m = format!("request {id} was not run and is still waiting: {}", e.message());
            match e { OpError::Usage(_) => OpError::Usage(m), OpError::Invalid(_) => OpError::Invalid(m), OpError::Io(_) => OpError::Io(m) }
        })?;
        out = answer(&item, "approved");
        out["executed"] = (!limits.dry_run).into();
        out["result"] = result;
    }
    out["dry_run"] = limits.dry_run.into();
    if !limits.dry_run { pending::remove(&project_dir(&file), &[item.id])?; }
    Ok(out)
}

/// `tapeh reject`: take a request off the list without running it.
pub fn reject(project: &Path, id: &str, dry_run: bool) -> Result<Value, OpError> {
    let file = absolute(project);
    let item = find(&file, id)?;
    let mut out = answer(&item, "rejected");
    out["executed"] = false.into();
    out["dry_run"] = dry_run.into();
    if !dry_run { pending::remove(&project_dir(&file), &[item.id])?; }
    Ok(out)
}
