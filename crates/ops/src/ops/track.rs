//! `track`: change several static settings of one track at once.

use tapehand_project::{Mono, Project, Role};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{track_index, Ctx, Done, Kind, Op, OpError};

pub struct TrackOp;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Track id.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mono: Option<Mono>,
    /// Fader gain, dB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
    /// -1 (left) ..= 1 (right).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute: Option<bool>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    pub id: String,
    /// Fields set.
    pub set: Vec<String>,
}

impl Op for TrackOp {
    const NAME: &'static str = "track";
    const DESCRIPTION: &'static str = "Set a track's static settings in one step: role (voice|music|sfx|other), mono (none|left|right|sum), \
        gain_db (fader, dB), pan (-1 left .. 1 right), mute. Only the fields given change. For timed changes use set with at.";
    const KIND: Kind = Kind::Write;
    type Args = Args;
    type Report = Report;

    fn run(_: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let i = track_index(p, &a.id)?;
        let mut next = p.clone();
        let t = &mut next.tracks[i];
        let mut set = Vec::new();
        if let Some(v) = a.role { t.role = v; set.push("role".to_string()); }
        if let Some(v) = a.mono { t.mono = v; set.push("mono".into()); }
        if let Some(v) = a.gain_db { t.gain_db = v; set.push("gain_db".into()); }
        if let Some(v) = a.pan { t.pan = v; set.push("pan".into()); }
        if let Some(v) = a.mute { t.mute = v; set.push("mute".into()); }
        if set.is_empty() { return Err(OpError::Usage("track: give at least one of role, mono, gain_db, pan, mute".into())); }
        Ok(Done::write(next, Report { id: a.id, set }))
    }
}
