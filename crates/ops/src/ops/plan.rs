//! `plan`: dry-run a list of ops in memory and report the result.

use tapehand_project::Project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::history::{diff, project_value, Change};
use crate::{apply, Ctx, Done, Kind, Op, OpError, Scope};

pub struct Plan;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// The ops to apply, in order.
    pub ops: Vec<Step>,
    /// Include the resulting project in the report.
    #[serde(default)]
    pub include_project: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Step {
    /// Op name (a project op: not init, schema, render or plan).
    pub op: String,
    /// Its arguments (see `tapeh schema <op>`).
    #[serde(default = "empty")]
    pub args: Value,
}
fn empty() -> Value { Value::Object(Default::default()) }

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    /// Each step's report, in order.
    pub steps: Vec<StepReport>,
    /// Everything that would change, from the project as it is to the result (history excluded).
    pub changes: Vec<Change>,
    /// History entries the steps would add.
    pub history_added: usize,
    /// The resulting project (include_project).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<Value>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct StepReport {
    pub op: String,
    pub report: Value,
}

/// Apply the steps in order; the resulting project and the report. Shared by the op and tests.
pub fn run_plan(ctx: &Ctx, p: &Project, a: Args) -> Result<(Project, Report), OpError> {
    let mut cur = p.clone();
    let mut steps = Vec::new();
    for (i, s) in a.ops.into_iter().enumerate() {
        let spec = crate::find(&s.op).ok_or_else(|| OpError::Usage(format!("ops[{i}]: unknown op {:?}", s.op)))?;
        if spec.scope != Scope::Project || !(spec.changes_project || spec.kind == Kind::Read) || spec.name == Plan::NAME {
            return Err(OpError::Usage(format!("ops[{i}]: {} can't be planned (only project ops: no init, schema, render or plan)", s.op)));
        }
        let applied = apply(ctx, &cur, &s.op, s.args).map_err(|e| match e {
            OpError::Usage(m) => OpError::Usage(format!("ops[{i}] ({}): {m}", s.op)),
            OpError::Invalid(m) => OpError::Invalid(format!("ops[{i}] ({}): {m}", s.op)),
            OpError::Io(m) => OpError::Io(format!("ops[{i}] ({}): {m}", s.op)),
        })?;
        if let Some(next) = applied.project { cur = next; }
        steps.push(StepReport { op: s.op, report: applied.report });
    }
    let changes = diff(&project_value(p), &project_value(&cur));
    let report = Report {
        steps,
        changes,
        history_added: cur.history.len().saturating_sub(p.history.len()),
        project: a.include_project.then(|| serde_json::to_value(&cur).expect("a project serializes")),
    };
    Ok((cur, report))
}

impl Op for Plan {
    const NAME: &'static str = "plan";
    const DESCRIPTION: &'static str = "Dry-run a list of ops [{op, args}] in order, in memory, writing nothing: returns each step's report, \
        every project change (JSON pointer, before, after) and optionally the resulting project. Use it to check a batch of edits before applying them. \
        Steps can be any project op (read or write) except init, schema, render and plan; the first failing step fails the plan with its error.";
    const KIND: Kind = Kind::Read;
    type Args = Args;
    type Report = Report;

    fn run(ctx: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let ctx = Ctx { dry_run: true, ..ctx.clone() };
        Ok(Done::read(run_plan(&ctx, p, a)?.1))
    }
}
