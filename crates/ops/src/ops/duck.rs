//! `duck`: duck a track (a music bed) under voice tracks.

use std::collections::BTreeMap;

use tapehand_project::Project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::builtins::{check_value, ducker_params, find_param};
use crate::{track_index, Ctx, Done, Kind, Op, OpError};

pub struct Duck;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// The track to duck (e.g. the music bed).
    pub track: String,
    /// The voice tracks that duck it; empty = stop ducking this track.
    pub by: Vec<String>,
    /// Ducker settings to change (shared by every ducked track): depth (dB, 0..24, default 9),
    /// threshold (dBFS key level where ducking starts, default -40), range (dB over which it
    /// reaches full depth, default 12), band_lo / band_hi (Hz, the voice band that is reduced,
    /// 150 / 5000), attack, hold, release (ms, 10 / 150 / 400), enabled (0/1).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, f64>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    pub track: String,
    pub by: Vec<String>,
    /// All ducker settings now in the project (master.ducker).
    pub ducker: BTreeMap<String, f64>,
}

impl Op for Duck {
    const NAME: &'static str = "duck";
    const DESCRIPTION: &'static str = "Duck a track under voice tracks: while any of the `by` tracks is speaking, the track's mid in the voice band (150 Hz-5 kHz) is reduced by up to `depth` dB, \
        so the music bed makes room without losing width or bass. The engine has one ducker: every ducked track names the same voices, and a voice track can't be ducked. \
        by=[] stops ducking the track. params sets the shared ducker (depth dB 0..24, threshold dBFS, range dB, band_lo/band_hi Hz, attack/hold/release ms).";
    const KIND: Kind = Kind::Write;
    type Args = Args;
    type Report = Report;

    fn run(_: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let ti = track_index(p, &a.track)?;
        for k in &a.by { track_index(p, k)?; }
        for (k, v) in &a.params {
            let s = find_param(ducker_params(), k, "the ducker").map_err(OpError::Usage)?;
            check_value(s, *v).map_err(OpError::Usage)?;
        }
        let mut next = p.clone();
        let mut by = a.by.clone();
        by.dedup();
        next.tracks[ti].duck_by = by.clone();
        next.master.ducker.extend(a.params);
        let ducker = next.master.ducker.clone();
        Ok(Done::write(next, Report { track: a.track, by, ducker }))
    }
}
