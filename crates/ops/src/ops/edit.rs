//! `edit`: ripple edits on the timeline (source time).

use tapehand_project::{Edit as ProjectEdit, EditOp, Project, MAX_TIME};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Ctx, Done, Kind, Op, OpError};

pub struct Edit;

/// The edit to make. Times are source samples at 48 kHz (the tracks' own time, before any edit)
/// or time strings ("1:02.500", "12.5s", "250ms"); `[start, end)` half-open.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Args {
    /// Remove `[start, end)` from every track (a ripple cut, crossfaded at the join).
    Cut {
        #[serde(with = "tapehand_project::time")]
        #[schemars(schema_with = "tapehand_project::time_schema")]
        start: u64,
        #[serde(with = "tapehand_project::time")]
        #[schemars(schema_with = "tapehand_project::time_schema")]
        end: u64,
        /// Why (free text, e.g. "silence").
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// Who (free text, e.g. "agent").
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// Keep only `[start, end)`: cut everything before `start` and from `end` to the end.
    KeepOnly {
        #[serde(with = "tapehand_project::time")]
        #[schemars(schema_with = "tapehand_project::time_schema")]
        start: u64,
        #[serde(with = "tapehand_project::time")]
        #[schemars(schema_with = "tapehand_project::time_schema")]
        end: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// Restore `[start, end)`: remove it from every cut that covers it (cuts are trimmed or split).
    Uncut {
        #[serde(with = "tapehand_project::time")]
        #[schemars(schema_with = "tapehand_project::time_schema")]
        start: u64,
        #[serde(with = "tapehand_project::time")]
        #[schemars(schema_with = "tapehand_project::time_schema")]
        end: u64,
    },
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    /// `cut`, `keep_only` or `uncut`.
    pub action: &'static str,
    /// Cuts added, `[start, end)` source samples.
    pub added: Vec<[u64; 2]>,
    /// Cuts removed or replaced by trimmed parts (uncut).
    pub removed: Vec<[u64; 2]>,
    /// Edits in the project after this one.
    pub edits: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

fn range(start: u64, end: u64) -> Result<(), OpError> {
    if start >= end { return Err(OpError::Usage(format!("start {start} must be before end {end}"))); }
    if end > MAX_TIME { return Err(OpError::Usage(format!("end {end} is past the 24 h limit ({MAX_TIME} samples)"))); }
    Ok(())
}

fn cut(start: u64, end: u64, reason: Option<String>, by: Option<String>) -> ProjectEdit {
    ProjectEdit { op: EditOp::Cut, start, end, reason, by }
}

impl Op for Edit {
    const NAME: &'static str = "edit";
    const DESCRIPTION: &'static str = "Ripple-edit the timeline (applies to every track, before any processing, with a crossfade at each join). \
        action=cut removes [start, end); action=keep_only cuts everything outside [start, end); action=uncut restores [start, end) by trimming or splitting the cuts that cover it. \
        Times are SOURCE time (the timeline before any cut, which is the files' own time for tracks without clips; not shifted by other cuts): integer samples at 48 kHz or strings like \"1:02.500\", \"12.5s\", \"250ms\". \
        Optional reason and by (free text) are kept with a cut.";
    const KIND: Kind = Kind::Destructive;
    type Args = Args;
    type Report = Report;

    fn run(_: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let mut next = p.clone();
        let edits = &mut next.timeline.edits;
        let (action, added, removed) = match a {
            Args::Cut { start, end, reason, by } => {
                range(start, end)?;
                edits.push(cut(start, end, reason, by));
                ("cut", vec![[start, end]], vec![])
            }
            Args::KeepOnly { start, end, reason, by } => {
                range(start, end)?;
                let reason = reason.or_else(|| Some("keep-only".into()));
                let mut added = Vec::new();
                if start > 0 {
                    edits.push(cut(0, start, reason.clone(), by.clone()));
                    added.push([0, start]);
                }
                if end < MAX_TIME {
                    edits.push(cut(end, MAX_TIME, reason, by));
                    added.push([end, MAX_TIME]);
                }
                ("keep_only", added, vec![])
            }
            Args::Uncut { start, end } => {
                range(start, end)?;
                let mut out = Vec::with_capacity(edits.len() + 1);
                let (mut added, mut removed) = (Vec::new(), Vec::new());
                for e in edits.drain(..) {
                    if e.end <= start || e.start >= end {
                        out.push(e);
                        continue;
                    }
                    removed.push([e.start, e.end]);
                    if e.start < start {
                        added.push([e.start, start]);
                        out.push(ProjectEdit { end: start, ..e.clone() });
                    }
                    if e.end > end {
                        added.push([end, e.end]);
                        out.push(ProjectEdit { start: end, ..e });
                    }
                }
                *edits = out;
                if removed.is_empty() { return Err(OpError::Invalid(format!("no cut overlaps [{start}, {end})"))); }
                ("uncut", added, removed)
            }
        };
        let n = next.timeline.edits.len();
        let mut notes = Vec::new();
        if action != "uncut" && next.timeline.length.is_some() {
            notes.push("this project has a fixed length (a video's, say): a cut moves everything after it earlier, so it no longer lines up with the picture".into());
        }
        Ok(Done::write(next, Report { action, added, removed, edits: n, notes }))
    }
}
