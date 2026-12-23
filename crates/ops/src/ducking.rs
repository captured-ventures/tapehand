//! How much the music is really ducked while someone speaks: measured from renders, not read from
//! the settings. `analyze` reports it (`ducking: true`) and `tapeh auto` checks it.
//!
//! Three renders in memory, with the loudness target and limiter off and the master 24 dB down so
//! the mix stays linear: `A` as is, `B` with the music muted, `C` with only the music and nothing
//! ducking it. `A - B` is the music as it sits in the mix, `C` the same music not ducked. Both are
//! compared over the samples where some voice track is active (the VAD on the edited sources):
//!
//! - `attenuation_db`: the whole signal, both channels.
//! - `voice_band_db`: the **mid** (L+R)/2 between [BAND_LO_HZ] and [BAND_HI_HZ] only. The engine's
//!   ducker is a mid-side one: it lowers the mid in the voice band and leaves the sides, the lows
//!   and the air alone. On wide or bass-heavy music the whole-signal figure is therefore much
//!   smaller than the room actually made for the voice; this is the one that shows it.
//!
//! What the music sends to an effect return is ducked there too and counts as music. A compressor
//! on a return that voices and music share breaks the difference (it reacts to the sum), so there
//! the figures are approximate.

use std::collections::HashMap;

use tapehand_analysis as an;
use tapehand_engine::offline::PreMaster;
use tapehand_engine::tapehand_core::db_to_gain;
use tapehand_project::{Project, Role};
use schemars::JsonSchema;
use serde::Serialize;

use crate::plugins::Session;
use crate::render::{load, pass, scale_master_cmds, Loaded, MasterCmd};
use crate::{Ctx, OpError};

/// The band `voice_band_db` looks at: the core of speech, inside the ducker's default band
/// (150 Hz - 5 kHz) and clear of its half-depth edges.
pub const BAND_LO_HZ: f64 = 300.0;
pub const BAND_HI_HZ: f64 = 3000.0;

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct DuckingAnalysis {
    /// The voice tracks whose speech counts (unmuted, role voice; if there are none, the tracks named in duck_by).
    pub voices: Vec<String>,
    /// The music measured (unmuted, role music; if there is none, the tracks with duck_by).
    pub music: Vec<String>,
    /// Music tracks without duck_by.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub not_ducked: Vec<String>,
    /// Seconds of speech measured.
    pub speech_s: f64,
    /// How far the music is down during speech, dB, whole signal (null: no music or no speech there).
    pub attenuation_db: Option<f64>,
    /// The same for the mid between 300 Hz and 3 kHz: where the voice sits and what the mid-side ducker lowers.
    pub voice_band_db: Option<f64>,
}

/// RBJ biquad (Q = 1/√2), transposed direct form II, f64.
struct Biquad { b: [f64; 3], a: [f64; 2], z: [f64; 2] }
impl Biquad {
    fn new(hz: f64, high: bool) -> Self {
        let w = std::f64::consts::TAU * hz / 48_000.0;
        let (sin, cos) = w.sin_cos();
        let alpha = sin / std::f64::consts::SQRT_2;
        let a0 = 1.0 + alpha;
        let k = if high { 1.0 + cos } else { 1.0 - cos };
        let b1 = if high { -k } else { k };
        Self { b: [k / 2.0 / a0, b1 / a0, k / 2.0 / a0], a: [-2.0 * cos / a0, (1.0 - alpha) / a0], z: [0.0; 2] }
    }
    fn tick(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}
struct Band(Biquad, Biquad);
impl Band {
    fn new() -> Self { Band(Biquad::new(BAND_LO_HZ, true), Biquad::new(BAND_HI_HZ, false)) }
    fn tick(&mut self, x: f64) -> f64 { self.1.tick(self.0.tick(x)) }
}

fn ids(p: &Project, f: impl Fn(&tapehand_project::Track) -> bool) -> Vec<String> {
    p.tracks.iter().filter(|t| !t.mute && f(t)).map(|t| t.id.clone()).collect()
}

/// Measure it (see the module docs).
#[allow(dead_code)]
pub(crate) fn measure(ctx: &Ctx, p: &Project) -> Result<DuckingAnalysis, OpError> {
    p.validate()?;
    let bad = crate::builtins::check(p);
    if !bad.is_empty() { return Err(OpError::Invalid(format!("invalid project: {}", bad.join("; ")))); }
    let loaded = load(ctx, p, |_| true)?;
    measure_loaded(ctx, p, &loaded, None, &HashMap::new())
}

/// Measure ducking reusing already-[load]ed sources, an optional cached [PreMaster] stem from the
/// main mix (avoids the full `as_is` render), and any voice VADs already computed by `analyze`.
pub(crate) fn measure_loaded(
    ctx: &Ctx,
    p: &Project,
    loaded: &Loaded,
    pre_master: Option<(&PreMaster, &[(usize, MasterCmd)])>,
    cached_vads: &HashMap<&str, &an::Vad>,
) -> Result<DuckingAnalysis, OpError> {
    p.validate()?;
    let bad = crate::builtins::check(p);
    if !bad.is_empty() { return Err(OpError::Invalid(format!("invalid project: {}", bad.join("; ")))); }
    let mut voices = ids(p, |t| t.role == Role::Voice);
    if voices.is_empty() { voices = ids(p, |t| p.tracks.iter().any(|u| u.duck_by.contains(&t.id))); }
    let mut music = ids(p, |t| t.role == Role::Music);
    if music.is_empty() { music = ids(p, |t| !t.duck_by.is_empty()); }
    let not_ducked = p.tracks.iter().filter(|t| music.contains(&t.id) && t.duck_by.is_empty()).map(|t| t.id.clone()).collect();
    let mut report = DuckingAnalysis { voices, music, not_ducked, speech_s: 0.0, attenuation_db: None, voice_band_db: None };
    if report.voices.is_empty() || report.music.is_empty() { return Ok(report); }

    // Speech, merged: the voices' regions overlap (each mic hears the others) and a sample counts once.
    let mut all: Vec<(usize, usize)> = Vec::new();
    for (t, src) in p.tracks.iter().zip(&loaded.sources).filter(|(t, _)| report.voices.contains(&t.id)) {
        let s = src.signal();
        let owned;
        let vad = match cached_vads.get(t.id.as_str()) {
            Some(v) => *v,
            None => {
                owned = an::vad(&an::frame_levels(s));
                &owned
            }
        };
        all.extend(vad.regions.iter().map(|(a, b)| an::Span::of_frames(*a, *b, s.frames())).map(|sp| (sp.start as usize, sp.end as usize)));
    }
    all.sort_unstable();
    let mut speech: Vec<(usize, usize)> = Vec::new();
    for (s, e) in all {
        match speech.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => speech.push((s, e)),
        }
    }
    report.speech_s = an::seconds(speech.iter().map(|(a, b)| (b - a) as u64).sum());
    if speech.is_empty() { return Ok(report); }

    let plugins = Session::new(ctx);
    let mut as_is = p.clone();
    as_is.master.gain_db -= 24.0;
    let mut no_music = as_is.clone();
    for t in no_music.tracks.iter_mut().filter(|t| report.music.contains(&t.id)) { t.mute = true; }
    let mut music_only = as_is.clone();
    for t in &mut music_only.tracks {
        if !report.music.contains(&t.id) { t.mute = true; }
        t.duck_by.clear();
    }
    let a = match pre_master {
        Some((pm, master_cmds)) => {
            let g = if as_is.master.gain_db != 0.0 { db_to_gain(as_is.master.gain_db as f32) } else { 1.0 };
            pm.render_master(g, as_is.master.mute, None, scale_master_cmds(master_cmds, 0.0)).0
        }
        None => pass(&as_is, loaded, &plugins, None, 0.0, None)?.out,
    };
    let b = pass(&no_music, loaded, &plugins, None, 0.0, None)?.out;
    let c = pass(&music_only, loaded, &plugins, None, 0.0, None)?.out;
    let n = a.frames().min(b.frames()).min(c.frames());
    let (mut ducked, mut plain, mut ducked_mid, mut plain_mid) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    let (mut fd, mut fp) = (Band::new(), Band::new());
    let mut regions = speech.iter().copied().peekable();
    for i in 0..n {
        let (dl, dr) = ((a.left[i] - b.left[i]) as f64, (a.right[i] - b.right[i]) as f64);
        let (pl, pr) = (c.left[i] as f64, c.right[i] as f64);
        // the filters run over everything, so their state is right when a region starts
        let (md, mp) = (fd.tick(0.5 * (dl + dr)), fp.tick(0.5 * (pl + pr)));
        while regions.peek().is_some_and(|r| i >= r.1) { regions.next(); }
        if regions.peek().is_some_and(|r| i >= r.0) {
            ducked += dl * dl + dr * dr;
            plain += pl * pl + pr * pr;
            ducked_mid += md * md;
            plain_mid += mp * mp;
        }
    }
    let att = |plain: f64, ducked: f64| (plain >= 1e-12).then(|| an::round(10.0 * (plain / ducked.max(1e-30)).log10(), 3));
    report.attenuation_db = att(plain, ducked);
    report.voice_band_db = att(plain_mid, ducked_mid);
    Ok(report)
}
