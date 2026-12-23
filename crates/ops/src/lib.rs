//! tapehand-ops: the operation set (spec §6.4), shared by the `tapeh` CLI, the MCP server and the
//! agent loop.
//!
//! # Ops
//!
//! An op is a type implementing [Op]: a name, a description written for an LLM tool user, a
//! [Kind] (read, write, destructive), serde + JSON Schema `Args` and `Report` types, and a `run`
//! function `(&Ctx, &Project, Args) -> Done<Report>`. A write op returns the new project in
//! [Done::project]; it never writes files itself. Side effects on other files (the copy
//! `add-track --copy` makes) are returned as [Effect]s and only [run_file] carries them out, so a
//! dry run and [plan](ops::plan) write nothing. Ops are deterministic, never prompt, and resolve
//! every path against the project directory ([Ctx::dir]).
//!
//! [registry] lists every op as an [OpSpec] (name, description, kind, argument and report JSON
//! Schemas, a type-erased runner). Everything dispatches through it by name with JSON arguments:
//! the CLI subcommands, [plan](ops::plan), and the MCP server next stage.
//!
//! # Adding an op
//!
//! 1. Write `src/ops/<name>.rs` with a unit struct implementing [Op] (`Args` / `Report` deriving
//!    `Serialize`, `Deserialize`, `JsonSchema`; `#[serde(deny_unknown_fields)]` on the args).
//! 2. Add one line `<module> => <Type>,` to the `registry!` list in `src/ops/mod.rs`.
//!
//! History, undo, `--dry-run`, `plan`, `schema` and the CLI's generic `tapeh op <name> --args`
//! then work for it with no more code. A dedicated CLI subcommand with flags is optional
//! (`crates/cli/src/main.rs`).
//!
//! # History and undo
//!
//! [apply] runs a write op, then diffs the project JSON before and after (history excluded;
//! objects key by key, arrays of equal length element by element, anything else replaced whole)
//! and appends a [tapehand_project::HistoryEntry] holding the op name, its arguments as applied
//! (times as integer samples, defaults filled in) and, for every changed JSON pointer, the value
//! it held before or that it was absent ([history]). `undo` applies those values back and drops
//! the entry, so op → undo gives the identical project JSON. Ops need no inverse code of their
//! own. Undo is not itself recorded (undo of an undo is not supported).
//!
//! # Errors
//!
//! [OpError] maps to the spec's exit codes: 2 invalid arguments (malformed, unknown fields,
//! values out of their domain), 3 validation (the arguments don't fit the project, or the result
//! breaks a project rule; nothing is written), 4 I/O.

pub mod builtins;
pub mod ducking;
pub mod history;
pub mod ops;
pub mod paths;
pub mod plugins;
pub mod render;

mod address;
mod automation;
mod buses;
pub mod signals;

use std::path::{Path, PathBuf};

pub use tapehand_plugins::Plugins;
use tapehand_project::{HistoryEntry, Project, ProjectError};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

pub use history::Change;
pub use ops::registry;

/// A failure, by exit code (spec §6.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpError {
    /// 2: invalid arguments.
    Usage(String),
    /// 3: validation failure.
    Invalid(String),
    /// 4: I/O.
    Io(String),
}

impl OpError {
    pub fn code(&self) -> u8 {
        match self {
            OpError::Usage(_) => 2,
            OpError::Invalid(_) => 3,
            OpError::Io(_) => 4,
        }
    }
    pub fn kind(&self) -> &'static str {
        match self {
            OpError::Usage(_) => "usage",
            OpError::Invalid(_) => "validation",
            OpError::Io(_) => "io",
        }
    }
    pub fn message(&self) -> &str {
        match self {
            OpError::Usage(m) | OpError::Invalid(m) | OpError::Io(m) => m,
        }
    }
    /// The same, saying where.
    pub(crate) fn at(self, place: &str) -> Self {
        let m = |m: String| format!("{place}: {m}");
        match self { OpError::Usage(s) => OpError::Usage(m(s)), OpError::Invalid(s) => OpError::Invalid(m(s)), OpError::Io(s) => OpError::Io(m(s)) }
    }
    /// `{"code": .., "kind": .., "message": ..}`.
    pub fn to_json(&self) -> Value { serde_json::json!({ "code": self.code(), "kind": self.kind(), "message": self.message() }) }
}

impl std::fmt::Display for OpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.message()) }
}
impl std::error::Error for OpError {}

impl From<ProjectError> for OpError {
    fn from(e: ProjectError) -> Self { if e.is_io() { OpError::Io(e.to_string()) } else { OpError::Invalid(e.to_string()) } }
}

/// What an op may know about where it runs.
#[derive(Clone, Debug)]
pub struct Ctx {
    /// The project directory: every path is resolved against it.
    pub dir: PathBuf,
    /// The project file, when there is one (`init` checks it doesn't exist yet).
    pub project_file: Option<PathBuf>,
    /// Report what would happen, write nothing (`render` computes but doesn't write its WAV).
    pub dry_run: bool,
    /// The installed plugins, when they may be run ([plugins]). None, the default: a project's
    /// plugin inserts can't be added or rendered.
    pub plugins: Option<Plugins>,
}

impl Ctx {
    /// A context for a project file (its directory, not a dry run).
    pub fn for_file(project_file: &Path) -> Self {
        Self { dir: tapehand_project::project_dir(project_file), project_file: Some(project_file.to_path_buf()), dry_run: false, plugins: None }
    }
    /// A context for a project directory with no file (tests, `plan`).
    pub fn for_dir(dir: impl Into<PathBuf>) -> Self { Self { dir: dir.into(), project_file: None, dry_run: false, plugins: None } }
}

/// How an op touches things, for callers that gate on it (the MCP server marks read ops
/// read-only and asks before destructive ones).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Changes nothing.
    Read,
    /// Changes the project; undoable.
    Write,
    /// Removes something (still undoable through history) or overwrites a file outside the
    /// project (`render`).
    Destructive,
}

/// What an op works on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// An existing project file.
    Project,
    /// Creates the project file (`init`).
    NewProject,
    /// No project (`schema`, `plugins`).
    None,
}

/// A side effect a write op asks for, carried out by [run_file] after the project is written
/// (never on a dry run or in [plan](ops::plan)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Copy a file into the project directory (`to` is absolute; its directory is created).
    CopyFile { from: PathBuf, to: PathBuf },
}

/// What an op's run returns.
pub struct Done<R> {
    /// Write ops: the new project. Read ops: None.
    pub project: Option<Project>,
    pub report: R,
    pub effects: Vec<Effect>,
}

impl<R> Done<R> {
    pub fn read(report: R) -> Self { Self { project: None, report, effects: Vec::new() } }
    pub fn write(project: Project, report: R) -> Self { Self { project: Some(project), report, effects: Vec::new() } }
}

/// An operation. See the crate docs for how to add one.
pub trait Op: 'static {
    /// Name on the command line and in MCP (`add-track`).
    const NAME: &'static str;
    /// For an LLM tool user: what it does, the units, what it needs.
    const DESCRIPTION: &'static str;
    const KIND: Kind;
    const SCOPE: Scope = Scope::Project;
    /// Changes the project file (write ops; `render` writes a WAV instead, so it doesn't).
    const CHANGES_PROJECT: bool = !matches!(Self::KIND, Kind::Read);
    /// Append a history entry (every project-changing op but `init` and `undo`).
    const RECORDS_HISTORY: bool = true;
    type Args: DeserializeOwned + Serialize + JsonSchema;
    type Report: Serialize + JsonSchema;
    fn run(ctx: &Ctx, project: &Project, args: Self::Args) -> Result<Done<Self::Report>, OpError>;
}

/// A registered op, type-erased (JSON in, JSON out).
pub struct OpSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub kind: Kind,
    pub scope: Scope,
    pub changes_project: bool,
    pub records_history: bool,
    args_schema: fn() -> schemars::Schema,
    report_schema: fn() -> schemars::Schema,
    run: Runner,
}

/// A type-erased op: JSON arguments in, (canonical arguments, JSON result) out.
type Runner = fn(&Ctx, &Project, Value) -> Result<(Value, Done<Value>), OpError>;

impl OpSpec {
    pub fn args_schema(&self) -> Value { (self.args_schema)().to_value() }
    pub fn report_schema(&self) -> Value { (self.report_schema)().to_value() }
    /// `{name, description, kind, scope, changes_project, args_schema, report_schema}`.
    pub fn describe(&self) -> Value {
        serde_json::json!({
            "name": self.name,
            "description": self.description,
            "kind": self.kind,
            "scope": self.scope,
            "changes_project": self.changes_project,
            "args_schema": self.args_schema(),
            "report_schema": self.report_schema(),
        })
    }
}

/// The registry entry of an op.
pub const fn spec<O: Op>() -> OpSpec {
    OpSpec {
        name: O::NAME,
        description: O::DESCRIPTION,
        kind: O::KIND,
        scope: O::SCOPE,
        changes_project: O::CHANGES_PROJECT,
        records_history: O::RECORDS_HISTORY,
        args_schema: schema_of::<O::Args>,
        report_schema: report_schema_of::<O::Report>,
        run: run_erased::<O>,
    }
}

/// Arguments: the schema of what deserializes.
fn schema_of<T: JsonSchema>() -> schemars::Schema { schemars::schema_for!(T) }
/// Reports: the schema of what serializes (fields skipped when empty are not required).
fn report_schema_of<T: JsonSchema>() -> schemars::Schema {
    schemars::generate::SchemaSettings::draft2020_12().for_serialize().into_generator().into_root_schema_for::<T>()
}

fn run_erased<O: Op>(ctx: &Ctx, p: &Project, args: Value) -> Result<(Value, Done<Value>), OpError> {
    let a: O::Args = serde_json::from_value(args).map_err(|e| OpError::Usage(format!("{}: invalid arguments: {e}", O::NAME)))?;
    let canonical = serde_json::to_value(&a).expect("op arguments serialize");
    let d = O::run(ctx, p, a)?;
    let report = serde_json::to_value(&d.report).expect("op reports serialize");
    Ok((canonical, Done { project: d.project, report, effects: d.effects }))
}

/// The op with this name.
pub fn find(name: &str) -> Option<&'static OpSpec> { registry().iter().find(|s| s.name == name) }

fn unknown_op(name: &str) -> OpError {
    let names: Vec<&str> = registry().iter().map(|s| s.name).collect();
    OpError::Usage(format!("unknown op {name:?} (ops: {})", names.join(", ")))
}

/// An op applied in memory.
pub struct Applied {
    pub op: &'static OpSpec,
    /// The arguments as applied (canonical JSON: times as samples, defaults filled in).
    pub args: Value,
    /// The new project, when the op changes the project (history appended).
    pub project: Option<Project>,
    pub report: Value,
    pub effects: Vec<Effect>,
    /// What changed in the project (history excluded).
    pub changes: Vec<Change>,
}

/// Apply op `name` to `project` in memory: parse the arguments, run, check the result against
/// every project rule ([Project::validate_draft] and [builtins::check]) and append the history
/// entry. Writes nothing.
pub fn apply(ctx: &Ctx, project: &Project, name: &str, args: Value) -> Result<Applied, OpError> {
    let op = find(name).ok_or_else(|| unknown_op(name))?;
    let (args, done) = (op.run)(ctx, project, args)?;
    let mut applied = Applied { op, args, project: None, report: done.report, effects: done.effects, changes: Vec::new() };
    if let Some(mut next) = done.project.filter(|_| op.changes_project) {
        let mut bad = match next.validate_draft() {
            Ok(()) => Vec::new(),
            Err(ProjectError::Invalid(v)) => v,
            Err(e) => vec![e.to_string()],
        };
        bad.extend(builtins::check(&next));
        if !bad.is_empty() {
            return Err(OpError::Invalid(format!("{}: the result would be an invalid project: {}", op.name, bad.join("; "))));
        }
        let before = history::project_value(project);
        let after = history::project_value(&next);
        applied.changes = history::diff(&before, &after);
        if op.records_history {
            next.history = project.history.clone();
            next.history.push(HistoryEntry { op: op.name.to_string(), args: applied.args.clone(), undo: history::undo_patches(&applied.changes) });
        }
        applied.project = Some(next);
    }
    Ok(applied)
}

/// The outcome of [run_file].
pub struct Outcome {
    pub applied: Applied,
    pub dry_run: bool,
    /// The project file was written.
    pub written: bool,
}

/// [run], without plugins.
pub fn run_file(project_file: &Path, name: &str, args: Value, dry_run: bool) -> Result<Outcome, OpError> {
    run(&Ctx { dry_run, ..Ctx::for_file(project_file) }, name, args)
}

/// Persist an already-[apply]-ed op to `project_file` and execute its side effects (unless
/// `dry_run`). Shared by [run] and the MCP server so gated write ops run once instead of twice.
pub fn commit(project_file: &Path, applied: Applied, dry_run: bool) -> Result<Outcome, OpError> {
    let mut written = false;
    if !dry_run {
        if let Some(p) = &applied.project {
            write_atomic(project_file, p.to_pretty_json().as_bytes())?;
            written = true;
        }
        for e in &applied.effects {
            match e {
                Effect::CopyFile { from, to } => {
                    if let Some(parent) = to.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| OpError::Io(format!("cannot create {}: {e}", parent.display())))?;
                    }
                    copy_atomic(from, to)?;
                }
            }
        }
    }
    Ok(Outcome { applied, dry_run, written })
}

/// The CLI / MCP entry point: load the context's project file (as a draft), [apply] the op, then
/// (unless `dry_run`) write the project atomically and carry out the op's effects. `init` creates
/// the file; `schema` and `plugins` need none (use [run_detached]).
pub fn run(ctx: &Ctx, name: &str, args: Value) -> Result<Outcome, OpError> {
    let op = find(name).ok_or_else(|| unknown_op(name))?;
    let project_file = ctx.project_file.as_deref().ok_or_else(|| OpError::Usage(format!("{name}: no project file")))?;
    let dry_run = ctx.dry_run;
    let project = match op.scope {
        Scope::Project => Project::load_draft(project_file)?,
        Scope::NewProject => Project::new(),
        Scope::None => return Err(OpError::Usage(format!("{name} takes no project"))),
    };
    let applied = apply(ctx, &project, name, args)?;
    commit(project_file, applied, dry_run)
}

/// Run an op that takes no project (`schema`, `plugins`).
pub fn run_detached(name: &str, args: Value, plugins: Option<Plugins>) -> Result<Value, OpError> {
    let op = find(name).ok_or_else(|| unknown_op(name))?;
    if op.scope != Scope::None { return Err(OpError::Usage(format!("{name} needs a project"))); }
    let ctx = Ctx { plugins, ..Ctx::for_dir(".") };
    Ok(apply(&ctx, &Project::new(), name, args)?.report)
}

/// Create a sibling `.partial-<pid>` file, run `f` to populate it, fsync, and rename over `path`.
/// Any error removes the partial file so nothing half-written is ever left behind.
pub(crate) fn write_atomic_with(path: &Path, f: impl FnOnce(&mut std::fs::File) -> Result<(), OpError>) -> Result<(), OpError> {
    let io = |e: std::io::Error| OpError::Io(format!("cannot write {}: {e}", path.display()));
    let mut tmp: PathBuf = path.to_path_buf();
    let mut name = path.file_name().ok_or_else(|| OpError::Usage(format!("{} is not a file path", path.display())))?.to_os_string();
    name.push(format!(".partial-{}", std::process::id()));
    tmp.set_file_name(name);
    let mut file = match std::fs::File::create(&tmp) {
        Ok(file) => file,
        Err(e) => return Err(io(e)),
    };
    if let Err(e) = f(&mut file) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = file.sync_all() {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(io(e));
    }
    drop(file);
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io(e)
    })
}

/// Stream-copy `from` atomically to `to` without loading the file into memory.
pub(crate) fn copy_atomic(from: &Path, to: &Path) -> Result<(), OpError> {
    let mut src = std::fs::File::open(from).map_err(|e| OpError::Io(format!("cannot read {}: {e}", from.display())))?;
    write_atomic_with(to, |dst| {
        std::io::copy(&mut src, dst).map_err(|e| OpError::Io(format!("cannot write {}: {e}", to.display())))?;
        Ok(())
    })
}

/// Write next to the target, fsync, then rename over it, so a failure never leaves a partial
/// file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), OpError> {
    write_atomic_with(path, |f| {
        use std::io::Write;
        f.write_all(bytes).map_err(|e| OpError::Io(format!("cannot write {}: {e}", path.display())))
    })
}

/// A track's index by id, or a validation error naming the ids there are.
pub(crate) fn track_index(p: &Project, id: &str) -> Result<usize, OpError> {
    p.tracks.iter().position(|t| t.id == id).ok_or_else(|| {
        let ids: Vec<&str> = p.tracks.iter().map(|t| t.id.as_str()).collect();
        OpError::Invalid(format!("no track {id:?} in this project (tracks: {})", if ids.is_empty() { "none".to_string() } else { ids.join(", ") }))
    })
}
