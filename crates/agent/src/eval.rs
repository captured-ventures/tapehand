//! `tapeh eval`: run `tapeh auto` on each agent task in `corpus/agent/*.json` and report the pass
//! rate, turns and cost (spec §6.5, the evidence G6 needs).
//!
//! A task file:
//!
//! ```json
//! {
//!   "version": 1,
//!   "name": "two_voices_gaps",
//!   "description": "for people",
//!   "goal": "the --goal text",
//!   "preset": "podcast-clean",
//!   "input": { "kind": "podcast", "seconds": 16, "voices": [...], "music": {...} },
//!   "setup": [{ "op": "track", "args": { "id": "guest", "gain_db": -6 } }],
//!   "forbidden_cuts": [{ "start_s": 0.3, "end_s": 4.0, "why": "host speaking" }],
//!   "criteria": { "voice_spread_lu": 3 },
//!   "max_turns": 30,
//!   "max_budget_usd": 1.0
//! }
//! ```
//!
//! `input` is generated ([crate::gen]) into a fresh work directory per task, `setup` ops are
//! applied to the new project, then `auto` runs with the task's goal and preset (approvals are
//! left pending: nobody is asked). Pass = every preset check (with `criteria` overriding the
//! preset's numbers) and no cut overlapping a `forbidden_cuts` region (source seconds).
//! Turns and cost come from Claude's result event when it has one.
//!
//! With `baseline` (`tapeh eval --dry-run`), Claude is not run: each task is generated and checked
//! as is, which shows the task is not already solved (and costs nothing).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tapehand_ops::OpError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::auto::{self, Approvals, AutoOptions};
use crate::gen::Input;
use crate::presets::Preset;
use crate::verify::{self, Forbidden};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub version: u32,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub goal: String,
    pub preset: Preset,
    pub input: Input,
    #[serde(default)]
    pub setup: Vec<Step>,
    #[serde(default)]
    pub forbidden_cuts: Vec<Forbidden>,
    #[serde(default)]
    pub criteria: Map<String, Value>,
    #[serde(default)]
    pub max_turns: Option<u32>,
    #[serde(default)]
    pub max_budget_usd: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub op: String,
    #[serde(default)]
    pub args: Value,
}

/// Read every `*.json` task in `dir` (sorted by file name).
pub fn load_tasks(dir: &Path) -> Result<Vec<Task>, OpError> {
    let rd = std::fs::read_dir(dir).map_err(|e| OpError::Io(format!("cannot read the task folder {}: {e}", dir.display())))?;
    let mut files: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
    files.sort();
    let mut out = Vec::new();
    for f in files {
        let text = auto::read_text(&f)?;
        let t: Task = serde_json::from_str(&text).map_err(|e| OpError::Invalid(format!("{}: not a task: {e}", f.display())))?;
        if t.version != 1 { return Err(OpError::Invalid(format!("{}: version {} (expected 1)", f.display(), t.version))); }
        t.preset.criteria().with_overrides(&t.criteria).map_err(|e| OpError::Invalid(format!("{}: {e}", f.display())))?;
        out.push(t);
    }
    Ok(out)
}

/// Generate a task's project into `dir` (inputs, project, setup ops). Returns the project file.
pub fn prepare(task: &Task, dir: &Path) -> Result<PathBuf, OpError> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| OpError::Io(format!("cannot create {}: {e}", dir.display())))?;
    let project = crate::gen::generate(&task.input, dir, &task.name)?;
    for s in &task.setup {
        let args = if s.args.is_null() { json!({}) } else { s.args.clone() };
        tapehand_ops::run_file(&project, &s.op, args, false).map_err(|e| OpError::Invalid(format!("task {}: setup {}: {}", task.name, s.op, e.message())))?;
    }
    Ok(project)
}

#[derive(Clone, Debug)]
pub struct EvalOptions {
    pub dir: PathBuf,
    /// Only tasks whose name contains one of these (empty: all).
    pub only: Vec<String>,
    pub claude_bin: Option<String>,
    pub claude_args: Vec<String>,
    /// Override the tasks' own limits.
    pub max_turns: Option<u32>,
    pub max_budget_usd: Option<f64>,
    pub model: Option<String>,
    pub yes: bool,
    /// Where the task copies go (default: a new folder in the system temp directory).
    pub work_dir: Option<PathBuf>,
    /// Keep the task copies (default: removed at the end).
    pub keep: bool,
    /// Check the generated tasks as they are; don't run Claude.
    pub baseline: bool,
    pub progress: bool,
    pub timeout: Duration,
}

impl EvalOptions {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        EvalOptions {
            dir: dir.into(),
            only: Vec::new(),
            claude_bin: None,
            claude_args: Vec::new(),
            max_turns: None,
            max_budget_usd: None,
            model: None,
            yes: false,
            work_dir: None,
            keep: false,
            baseline: false,
            progress: true,
            timeout: Duration::from_secs(30 * 60),
        }
    }
}

/// Run the tasks. The report carries `pass_rate`, per-task results and totals.
pub fn run(opts: &EvalOptions) -> Result<Value, OpError> {
    let mut tasks = load_tasks(&opts.dir)?;
    if !opts.only.is_empty() { tasks.retain(|t| opts.only.iter().any(|o| t.name.contains(o.as_str()))); }
    if tasks.is_empty() { return Err(OpError::Usage(format!("no tasks to run in {}", opts.dir.display()))); }
    // Find claude before generating anything (a missing claude is the common first error).
    if !opts.baseline { auto::resolve_claude(opts.claude_bin.as_deref())?; }
    let run_id = crate::util::run_id();
    let root = opts.work_dir.clone().unwrap_or_else(|| std::env::temp_dir().join(format!("tapeh-eval-{run_id}")));
    let say = |s: &str| { if opts.progress { eprintln!("{s}"); } };
    say(&format!("tapeh eval: {} task{}{}, work folder {}", tasks.len(), if tasks.len() == 1 { "" } else { "s" },
        if opts.baseline { " (baseline: no Claude)" } else { "" }, root.display()));
    let mut results = Vec::new();
    for t in &tasks {
        let started = Instant::now();
        let dir = root.join(&t.name);
        let criteria = t.preset.criteria().with_overrides(&t.criteria).map_err(OpError::Invalid)?;
        say(&format!("[{}] {} ({})", t.name, t.description, t.preset.name()));
        let project = match prepare(t, &dir) {
            Ok(p) => p,
            Err(e) => {
                say(&format!("[{}] setup failed: {}", t.name, e.message()));
                results.push(json!({ "name": t.name, "preset": t.preset.name(), "pass": false, "error": e.to_json() }));
                continue;
            }
        };
        let mut r = if opts.baseline {
            let checks = verify::verify(&project, t.preset, &criteria, &t.forbidden_cuts, None);
            json!({ "pass": verify::all_pass(&checks), "checks": checks, "turns": null, "cost_usd": null, "tool_calls": 0, "exit_code": null })
        } else {
            let mut a = AutoOptions::new(&project, t.goal.clone(), t.preset);
            a.criteria = criteria;
            a.forbidden = t.forbidden_cuts.clone();
            a.max_turns = opts.max_turns.or(t.max_turns).unwrap_or(a.max_turns);
            a.max_budget_usd = opts.max_budget_usd.or(t.max_budget_usd).unwrap_or(1.0);
            a.model = opts.model.clone();
            a.yes = opts.yes;
            a.claude_bin = opts.claude_bin.clone();
            a.claude_args = opts.claude_args.clone();
            a.timeout = opts.timeout;
            a.approvals = Approvals::Leave;
            a.progress = opts.progress;
            a.progress_prefix = format!("[{}] ", t.name);
            match auto::run(&a) {
                Ok(rep) => json!({
                    "pass": rep["pass"], "checks": rep["checks"], "turns": rep["turns"], "cost_usd": rep["cost_usd"],
                    "tool_calls": rep["tool_calls"], "exit_code": rep["exit_code"], "claude_result": rep["claude"]["result"]["subtype"],
                    "stopped_by": rep["claude"]["stopped_by"], "tool_violations": rep["tool_violations"], "pending": rep["pending"].as_array().map_or(0, Vec::len),
                }),
                Err(e) => json!({ "pass": false, "error": e.to_json() }),
            }
        };
        r["name"] = t.name.clone().into();
        r["preset"] = t.preset.name().into();
        r["seconds"] = ((started.elapsed().as_secs_f64() * 10.0).round() / 10.0).into();
        if opts.keep { r["work_dir"] = dir.display().to_string().into(); }
        let failed: Vec<&str> = r["checks"].as_array().into_iter().flatten().filter(|c| c["pass"] == false).filter_map(|c| c["name"].as_str()).collect();
        say(&format!("[{}] {}{}", t.name, if r["pass"] == true { "PASS" } else { "FAIL" }, if failed.is_empty() { String::new() } else { format!(" ({})", failed.join(", ")) }));
        results.push(r);
    }
    if !opts.keep { let _ = std::fs::remove_dir_all(&root); }
    let passed = results.iter().filter(|r| r["pass"] == true).count();
    let costs: Vec<f64> = results.iter().filter_map(|r| r["cost_usd"].as_f64()).collect();
    let turns: Vec<f64> = results.iter().filter_map(|r| r["turns"].as_f64()).collect();
    let total = results.len();
    Ok(json!({
        "run_id": run_id,
        "baseline": opts.baseline,
        "tasks": results,
        "total": total,
        "passed": passed,
        "pass_rate": passed as f64 / total as f64,
        "total_cost_usd": if costs.is_empty() { Value::Null } else { costs.iter().sum::<f64>().into() },
        "cost_known_for": costs.len(),
        "mean_turns": if turns.is_empty() { Value::Null } else { (turns.iter().sum::<f64>() / turns.len() as f64).into() },
        "work_dir": if opts.keep { Value::from(root.display().to_string()) } else { Value::Null },
    }))
}

/// The report for people.
pub fn human(r: &Value) -> String {
    let mut s = String::new();
    for t in r["tasks"].as_array().into_iter().flatten() {
        let failed: Vec<&str> = t["checks"].as_array().into_iter().flatten().filter(|c| c["pass"] == false).filter_map(|c| c["name"].as_str()).collect();
        s.push_str(&format!(
            "{} {:<28} turns {:>4}  cost {:>9}  {}{}\n",
            if t["pass"] == true { "PASS" } else { "FAIL" },
            t["name"].as_str().unwrap_or(""),
            t["turns"].as_u64().map_or("-".into(), |x| x.to_string()),
            t["cost_usd"].as_f64().map_or("-".into(), |c| format!("${c:.4}")),
            if failed.is_empty() { String::new() } else { format!("failed: {}", failed.join(", ")) },
            t["error"]["message"].as_str().map_or(String::new(), |m| format!("error: {m}")),
        ));
    }
    s.push_str(&format!(
        "pass rate {}/{} ({:.0}%){}, total cost {}, mean turns {}",
        r["passed"],
        r["total"],
        r["pass_rate"].as_f64().unwrap_or(0.0) * 100.0,
        if r["baseline"] == true { " (baseline: no Claude)" } else { "" },
        r["total_cost_usd"].as_f64().map_or("unknown".into(), |c| format!("${c:.4}")),
        r["mean_turns"].as_f64().map_or("-".into(), |t| format!("{t:.1}")),
    ));
    if let Some(w) = r["work_dir"].as_str() { s.push_str(&format!("\nwork folder kept: {w}")); }
    s
}
