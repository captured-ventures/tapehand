//! `master`: master and render settings.

use tapehand_project::{Limiter, Loudness, Master, Project};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Ctx, Done, Kind, Op, OpError};

pub struct MasterOp;

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Master fader, dB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute: Option<bool>,
    /// Integrated loudness target, LUFS (podcast -16, music -14); the render normalizes to it in two passes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_lufs: Option<f64>,
    /// True-peak ceiling for the loudness target, dBTP (default -1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub true_peak_dbtp: Option<f64>,
    /// Remove the loudness target.
    #[serde(default)]
    pub no_loudness: bool,
    /// Master true-peak limiter on (true) or off (false).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limiter: Option<bool>,
    /// Limiter ceiling, dBTP (-6..=-1, default -1); turns the limiter on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceiling_dbtp: Option<f64>,
    /// Extra render time after the longest track, ms (0..=60000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail_ms: Option<f64>,
    /// Crossfade at each edit join, ms (0..=1000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crossfade_ms: Option<f64>,
    /// Fix the program length (e.g. to a video's): the render is exactly this long, padded with silence or cut off.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "tapehand_project::opt_time")]
    #[schemars(schema_with = "tapehand_project::opt_time_schema")]
    pub length: Option<u64>,
    /// Remove the fixed length: the render ends with the longest track again.
    #[serde(default)]
    pub no_length: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    /// The master settings after the change.
    pub master: Master,
    pub crossfade_ms: f64,
    /// The fixed program length, samples (null: the longest track plus the tail).
    pub length: Option<u64>,
}

impl Op for MasterOp {
    const NAME: &'static str = "master";
    const DESCRIPTION: &'static str = "Set master and render settings (only the fields given change): gain_db (master fader), mute, \
        target_lufs + true_peak_dbtp (loudness target: render normalizes to it in two passes and reports pass/fail), no_loudness (remove it), \
        limiter (true/false: master true-peak limiter), ceiling_dbtp (limiter ceiling -6..-1, turns it on), tail_ms (render past the longest track), \
        crossfade_ms (edit join crossfade), length (fix the program length, e.g. to a video's \"1800f@29.97\" or \"60s\": the render is exactly that long, \
        and a loop without a length runs to it), no_length (remove it).";
    const KIND: Kind = Kind::Write;
    type Args = Args;
    type Report = Report;

    fn run(_: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let mut next = p.clone();
        let m = &mut next.master;
        let mut any = false;
        if let Some(v) = a.gain_db { m.gain_db = v; any = true; }
        if let Some(v) = a.mute { m.mute = v; any = true; }
        if a.no_loudness {
            if a.target_lufs.is_some() || a.true_peak_dbtp.is_some() { return Err(OpError::Usage("no_loudness takes no target_lufs or true_peak_dbtp".into())); }
            m.loudness = None;
            any = true;
        } else if a.target_lufs.is_some() || a.true_peak_dbtp.is_some() {
            let target = a.target_lufs.or(m.loudness.as_ref().map(|l| l.target_lufs))
                .ok_or_else(|| OpError::Usage("true_peak_dbtp needs a loudness target: give target_lufs too".into()))?;
            let tp = a.true_peak_dbtp.or(m.loudness.as_ref().map(|l| l.true_peak_dbtp)).unwrap_or(-1.0);
            m.loudness = Some(Loudness { target_lufs: target, true_peak_dbtp: tp });
            any = true;
        }
        match (a.limiter, a.ceiling_dbtp) {
            (Some(false), Some(_)) => return Err(OpError::Usage("ceiling_dbtp turns the limiter on: don't combine it with limiter=false".into())),
            (Some(false), None) => { m.limiter = None; any = true; }
            (_, Some(c)) => { m.limiter = Some(Limiter { ceiling_dbtp: c }); any = true; }
            (Some(true), None) => { if m.limiter.is_none() { m.limiter = Some(Limiter { ceiling_dbtp: -1.0 }); } any = true; }
            (None, None) => {}
        }
        if let Some(v) = a.tail_ms { m.tail_ms = v; any = true; }
        if let Some(v) = a.crossfade_ms { next.timeline.crossfade_ms = v; any = true; }
        match (a.length, a.no_length) {
            (Some(_), true) => return Err(OpError::Usage("no_length takes no length".into())),
            (Some(n), false) => { next.timeline.length = Some(n); any = true; }
            (None, true) => { next.timeline.length = None; any = true; }
            (None, false) => {}
        }
        if !any { return Err(OpError::Usage("master: give at least one setting".into())); }
        let report = Report { master: next.master.clone(), crossfade_ms: next.timeline.crossfade_ms, length: next.timeline.length };
        Ok(Done::write(next, report))
    }
}
