//! `undo`: revert the last history entry.

use tapehand_project::Project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::history::{apply_patches, project_value};
use crate::{Ctx, Done, Kind, Op, OpError};

pub struct Undo;

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    /// The op undone and its arguments.
    pub undone: String,
    pub args: Value,
    /// History entries left.
    pub remaining: usize,
}

impl Op for Undo {
    const NAME: &'static str = "undo";
    const DESCRIPTION: &'static str = "Undo the last write op recorded in the project's history (restores every value it changed and drops the entry). \
        Repeat to go further back. An undo is not itself recorded, so it can't be redone. Files the op copied stay on disk.";
    const KIND: Kind = Kind::Destructive;
    const RECORDS_HISTORY: bool = false;
    type Args = Args;
    type Report = Report;

    fn run(_: &Ctx, p: &Project, _: Args) -> Result<Done<Report>, OpError> {
        let mut history = p.history.clone();
        let last = history.pop().ok_or_else(|| OpError::Invalid("nothing to undo: the history is empty".into()))?;
        let mut v = project_value(p);
        apply_patches(&mut v, &last.undo).map_err(|e| OpError::Invalid(format!("cannot undo {}: {e} (the project was changed outside tapeh since)", last.op)))?;
        let mut next: Project = serde_json::from_value(v).map_err(|e| OpError::Invalid(format!("cannot undo {}: {e}", last.op)))?;
        next.history = history;
        let report = Report { undone: last.op, args: last.args, remaining: next.history.len() };
        Ok(Done::write(next, report))
    }
}
