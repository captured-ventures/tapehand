//! `history`: list the recorded write ops.

use tapehand_project::Project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Ctx, Done, Kind, Op, OpError};

pub struct History;

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Only the last n entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<usize>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    pub entries: Vec<EntryReport>,
    /// Entries in the project.
    pub total: usize,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct EntryReport {
    /// 0 = oldest.
    pub index: usize,
    pub op: String,
    pub args: Value,
    /// The JSON pointers it changed (what undo restores).
    pub changed: Vec<String>,
}

impl Op for History {
    const NAME: &'static str = "history";
    const DESCRIPTION: &'static str = "List the write ops applied to the project, oldest first, with their arguments and the paths each changed. \
        undo reverts the last one. last=n shows only the most recent n.";
    const KIND: Kind = Kind::Read;
    type Args = Args;
    type Report = Report;

    fn run(_: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let total = p.history.len();
        let from = a.last.map_or(0, |n| total.saturating_sub(n));
        let entries = p.history.iter().enumerate().skip(from).map(|(index, e)| EntryReport {
            index,
            op: e.op.clone(),
            args: e.args.clone(),
            changed: e.undo.iter().map(|u| u.path.clone()).collect(),
        }).collect();
        Ok(Done::read(Report { entries, total }))
    }
}
