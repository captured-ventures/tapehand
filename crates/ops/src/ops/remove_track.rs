//! `remove-track`: remove a track and everything that names it.

use tapehand_project::Project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{track_index, Ctx, Done, Kind, Op, OpError};

pub struct RemoveTrack;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Track id.
    pub id: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    pub id: String,
    /// Its file (left on disk).
    pub file: String,
    /// Automation entries on this track that were removed too.
    pub automation_removed: usize,
    /// Tracks that were ducked by it (it was taken out of their duck_by).
    pub duck_by_updated: Vec<String>,
}

impl Op for RemoveTrack {
    const NAME: &'static str = "remove-track";
    const DESCRIPTION: &'static str = "Remove a track from the project (its audio file stays on disk). \
        Also removes its automation (targets ch/<id>/...) and takes it out of other tracks' duck_by. Undoable.";
    const KIND: Kind = Kind::Destructive;
    type Args = Args;
    type Report = Report;

    fn run(_: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let i = track_index(p, &a.id)?;
        let mut next = p.clone();
        let t = next.tracks.remove(i);
        let prefix = format!("ch/{}/", a.id);
        let before = next.timeline.automation.len();
        next.timeline.automation.retain(|x| !x.target.trim().starts_with(&prefix));
        let mut updated = Vec::new();
        for u in next.tracks.iter_mut() {
            if u.duck_by.contains(&a.id) {
                u.duck_by.retain(|k| *k != a.id);
                updated.push(u.id.clone());
            }
        }
        let report = Report { id: a.id, file: t.file, automation_removed: before - next.timeline.automation.len(), duck_by_updated: updated };
        Ok(Done::write(next, report))
    }
}
