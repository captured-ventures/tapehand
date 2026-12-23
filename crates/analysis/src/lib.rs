//! tapehand-analysis: measurements on 48 kHz stereo buffers for the `analyze`, `detect` and
//! `diff` ops (spec §6.4). Pure functions, no I/O, deterministic (f64 arithmetic in a fixed
//! order; the only transcendental calls are `log10` / `sqrt` on the results).
//!
//! # Conventions
//!
//! - A [Signal] is planar stereo at 48 kHz. A mono track is measured **as the engine plays it**:
//!   the same samples on L and R ([Signal::mono]). Its BS.1770 loudness is therefore 3.01 LU above
//!   a one-channel reading of the same file; levels and peaks are unaffected.
//! - **Frame levels** are the unweighted RMS of 10 ms frames ([FRAME] = 480 samples; the last
//!   frame may be shorter), the power mean over both channels, in dBFS where a full-scale square
//!   wave reads 0 (a full-scale sine reads −3.01). Digital silence reads [SILENT_DB].
//! - Loudness (integrated, LRA, max momentary / short-term) comes from the engine's EBU R128
//!   meter ([tapehand_engine::loudness::LoudnessMeter], EBU Tech 3341/3342 conformant, tested
//!   there); true-peak from the engine's BS.1770 Annex 2 4x interpolator
//!   ([tapehand_engine::truepeak]), flushed with 12 zeros so the last samples are covered.
//!   "No reading" (silence, everything gated, too short) is `None`, never −200 or NaN.
//!
//! # Heuristics (v1, documented so agents know what they get)
//!
//! - **Noise floor** ([noise_floor]): the 10th percentile of the frame levels that are not digital
//!   silence. On material with few pauses it reads high (it is then the level of the quietest
//!   tenth of the speech).
//! - **Activity / VAD** ([vad]): energy with hysteresis. `on = max(min(floor + 10, p95 − 20), −55)`
//!   dBFS (`p95` = 95th percentile of the non-silent frame levels), `off = on − 3`. An active
//!   region is a run of frames ≥ `off` containing at least one frame ≥ `on`; regions closer than
//!   200 ms are merged (hangover) and regions shorter than 50 ms are dropped (clicks). It finds
//!   sound, not speech: music or loud noise counts as active.
//! - **Crosstalk / bleed** ([bleed]) from track A into track B: over the frames where A is
//!   active, `d = level_B − level_A`. The frames with `d` ≤ its 25th percentile + 6 dB are the
//!   "single-speaker" frames (B is not louder than its usual bleed level, so B is probably not
//!   talking). Bleed is reported when, over those frames, the dB envelopes of A and B correlate
//!   (Pearson ≥ 0.6) and B is at least 6 dB above its own noise floor; its level is the median
//!   `d` (e.g. −20 dB: B hears A 20 dB down). Needs ≥ 1 s of A activity.
//! - **Overlap** ([overlap]): both tracks active and each one louder than the other's bleed into
//!   it would explain, by 6 dB (`level_A > level_B + bleed(B→A) + 6` and vice versa).
//! - **Silence** ([silence]): frames where every given track is below the threshold; runs
//!   separated by up to [SILENCE_BRIDGE_FRAMES] louder frames (a click) are joined.
//! - **Clipping** ([clipping]): a run of ≥ `min_run` consecutive samples at or above the
//!   threshold on one channel, or any sample above full scale (float files).
//! - **Level jumps** ([level_jumps]): every 100 ms, the power mean of the active frames in the
//!   3 s before and the 3 s after (each side needs ≥ 1 s of activity); a jump is a local maximum
//!   of |after − before| at or above the threshold.
//! - **Tempo, bars and loop points** ([rhythm]): its module docs.
//! - **Spectrum** in third octaves ([spectrum]): its module docs.

use tapehand_engine::loudness::{integrated_lufs_offline, measure_offline, IntegratedScanner};
use tapehand_engine::truepeak::{StereoTruePeak, TruePeakInterpolator, TP_TAPS_PER_PHASE};
use schemars::JsonSchema;
use serde::Serialize;

/// The analysis sample rate (the engine's).
pub const SAMPLE_RATE: u32 = 48_000;
/// Analysis frame: 10 ms.
pub const FRAME: usize = 480;
/// The level of a digitally silent frame.
pub const SILENT_DB: f64 = -200.0;
/// Frame levels at or below this are digital silence (excluded from percentiles).
const SILENT_BELOW: f64 = -150.0;
/// VAD: lowest `on` threshold, dBFS.
pub const VAD_MIN_ON_DB: f64 = -55.0;
/// VAD: `on` sits this far above the noise floor ...
pub const VAD_FLOOR_MARGIN_DB: f64 = 10.0;
/// ... or this far below the loud (95th percentile) frames, whichever is lower.
pub const VAD_RANGE_DB: f64 = 20.0;
/// VAD hysteresis (`off = on − this`).
pub const VAD_HYSTERESIS_DB: f64 = 3.0;
/// VAD hangover: gaps up to this many frames inside activity are bridged (200 ms).
pub const VAD_HANGOVER_FRAMES: usize = 20;
/// VAD: shorter regions are dropped (50 ms).
pub const VAD_MIN_FRAMES: usize = 5;
/// Silence: louder runs up to this many frames (20 ms) inside a silence don't break it.
pub const SILENCE_BRIDGE_FRAMES: usize = 2;
/// Overlap / bleed: margin over the bleed level, dB.
pub const BLEED_MARGIN_DB: f64 = 6.0;
/// Bleed: minimum envelope correlation.
pub const BLEED_MIN_CORRELATION: f64 = 0.6;
/// Level jumps: window each side (3 s) and the activity each side needs (1 s), in frames; hop 100 ms.
pub const JUMP_WINDOW_FRAMES: usize = 300;
pub const JUMP_MIN_ACTIVE_FRAMES: usize = 100;
pub const JUMP_HOP_FRAMES: usize = 10;
/// Near-mono: side energy at least this far below mid energy.
pub const NEAR_MONO_DB: f64 = -30.0;
/// A channel this far below the other is reported as (nearly) silent.
pub const SILENT_CHANNEL_DB: f64 = -40.0;

/// Samples to seconds at 48 kHz.
pub fn seconds(samples: u64) -> f64 { samples as f64 / SAMPLE_RATE as f64 }

/// Round to `d` decimals (report values; deterministic).
pub fn round(x: f64, d: i32) -> f64 {
    let k = 10f64.powi(d);
    (x * k).round() / k
}
fn r3(x: Option<f64>) -> Option<f64> { x.map(|v| round(v, 3)) }

/// Power to dB, `None` for 0 / non-finite.
pub fn pow_db(p: f64) -> Option<f64> { (p.is_finite() && p > 0.0).then(|| 10.0 * p.log10()) }
/// Amplitude to dB, `None` for 0 / non-finite.
pub fn amp_db(a: f64) -> Option<f64> { (a.is_finite() && a > 0.0).then(|| 20.0 * a.log10()) }
/// An engine meter reading (−200 = none) as an option.
fn reading(v: f32) -> Option<f64> { (v.is_finite() && v > -100.0).then_some(v as f64) }

/// Planar stereo at 48 kHz (equal lengths).
#[derive(Clone, Copy, Debug)]
pub struct Signal<'a> {
    pub l: &'a [f32],
    pub r: &'a [f32],
}

impl<'a> Signal<'a> {
    /// A stereo signal (the longer channel is cut to the shorter).
    pub fn stereo(l: &'a [f32], r: &'a [f32]) -> Self {
        let n = l.len().min(r.len());
        Self { l: &l[..n], r: &r[..n] }
    }
    /// A mono signal, played (and measured) on both channels.
    pub fn mono(x: &'a [f32]) -> Self { Self { l: x, r: x } }
    pub fn frames(&self) -> usize { self.l.len() }
    /// The same samples on both channels.
    pub fn is_mono(&self) -> bool { std::ptr::eq(self.l, self.r) }
    /// Samples `[start, end)` (clamped).
    pub fn slice(&self, start: usize, end: usize) -> Signal<'a> {
        let e = end.min(self.frames());
        let s = start.min(e);
        Signal { l: &self.l[s..e], r: &self.r[s..e] }
    }
}

/// `[start, end)` in samples at 48 kHz, with the same in seconds.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct Span {
    pub start: u64,
    pub end: u64,
    pub start_s: f64,
    pub end_s: f64,
}

impl Span {
    pub fn new(start: u64, end: u64) -> Self { Self { start, end, start_s: seconds(start), end_s: seconds(end) } }
    /// Frames `[a, b)` (10 ms) of a signal of `len` samples.
    pub fn of_frames(a: usize, b: usize, len: usize) -> Self { Self::new(((a * FRAME).min(len)) as u64, ((b * FRAME).min(len)) as u64) }
    pub fn len(&self) -> u64 { self.end - self.start }
    pub fn is_empty(&self) -> bool { self.end <= self.start }
}

// ---------------------------------------------------------------------------------------------
// Loudness and level statistics

/// EBU R128 / BS.1770 loudness of a signal.
#[derive(Clone, Debug, Default, PartialEq, Serialize, JsonSchema)]
pub struct Loudness {
    /// Integrated loudness, LUFS (gated); null if no 400 ms block passed the −70 LUFS gate.
    pub integrated_lufs: Option<f64>,
    /// Loudness range (EBU Tech 3342), LU; null when there are no gated short-term values (< 3 s).
    pub loudness_range_lu: Option<f64>,
    /// Max momentary loudness (400 ms), LUFS.
    pub max_momentary_lufs: Option<f64>,
    /// Max short-term loudness (3 s), LUFS.
    pub max_short_term_lufs: Option<f64>,
    /// True-peak (4x oversampled, BS.1770 Annex 2), dBTP.
    pub true_peak_dbtp: Option<f64>,
}

/// Loudness through the engine's R128 meter, values rounded to 0.001.
pub fn loudness(s: Signal) -> Loudness {
    let m = measure_offline(s.l, s.r, s.is_mono());
    Loudness {
        integrated_lufs: r3(reading(m.integrated)),
        loudness_range_lu: r3(reading(m.loudness_range)),
        max_momentary_lufs: r3(reading(m.momentary_max)),
        max_short_term_lufs: r3(reading(m.short_term_max)),
        true_peak_dbtp: r3(amp_db(m.true_peak_lin as f64)),
    }
}

/// Integrated loudness only (LUFS, unrounded f32 meter value), for loudness normalization.
pub fn integrated_lufs(s: Signal) -> Option<f64> {
    reading(integrated_lufs_offline(s.l, s.r, s.is_mono()))
}

/// Streaming EBU R128 integrated loudness meter: gives the exact same reading as
/// [integrated_lufs] without materializing the full audio buffer.
pub struct IntegratedMeter(IntegratedScanner);

impl IntegratedMeter {
    pub fn new() -> Self { Self(IntegratedScanner::new()) }
    pub fn push(&mut self, l: &[f32], r: &[f32]) { self.0.push(l, r); }
    pub fn finish(self) -> Option<f64> { reading(self.0.finish()) }
}

impl Default for IntegratedMeter {
    fn default() -> Self { Self::new() }
}

/// Linear true-peak (max over both channels), the interpolator flushed with zeros.
pub fn true_peak(s: Signal) -> f32 {
    let zeros = [0.0f32; TP_TAPS_PER_PHASE];
    if s.is_mono() {
        let mut tp = TruePeakInterpolator::new();
        let m = tp.block_max_above(s.l, 0.0);
        tp.block_max_above(&zeros, m)
    } else {
        let mut tp = StereoTruePeak::new();
        let m = tp.block_max_above(s.l, s.r, 0.0);
        tp.block_max_above(&zeros, &zeros, m)
    }
}

/// Sample-level statistics.
#[derive(Clone, Debug, Default, PartialEq, Serialize, JsonSchema)]
pub struct Stats {
    /// Highest |sample| over both channels, dBFS; null for digital silence.
    pub sample_peak_dbfs: Option<f64>,
    /// RMS over the whole signal (both channels), dBFS (full-scale square = 0).
    pub rms_dbfs: Option<f64>,
    /// Samples (L and R counted separately) in clipping runs (see [clipping], default settings).
    pub clipped_samples: u64,
    /// Mean sample value [L, R] (DC offset, linear).
    pub dc_offset: [f64; 2],
    /// |DC offset| [L, R] in dBFS; null when exactly 0.
    pub dc_offset_dbfs: [Option<f64>; 2],
    /// Phase correlation of L and R, Σlr / √(Σl²·Σr²): 1 = identical, 0 = unrelated, −1 =
    /// inverted; null when a channel is silent.
    pub correlation: Option<f64>,
    /// L energy over R energy, dB; null when a channel is silent.
    pub balance_db: Option<f64>,
    /// L and R (nearly) the same: side energy ≥ 30 dB below mid energy. Always true for a mono file.
    pub near_mono: bool,
    /// "left" or "right" when that channel is silent or ≥ 40 dB below the other (a mono source
    /// recorded on one side of a stereo file: set the track's mono mode to the other side).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub silent_channel: Option<&'static str>,
}

/// Sample statistics of a signal.
pub fn stats(s: Signal) -> Stats {
    let n = s.frames();
    let (mut ll, mut rr, mut lr, mut sl, mut sr, mut mid, mut side) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
    let mut peak = 0.0f32;
    for (&a, &b) in s.l.iter().zip(s.r) {
        let (x, y) = (a as f64, b as f64);
        ll += x * x;
        rr += y * y;
        lr += x * y;
        sl += x;
        sr += y;
        mid += (x + y) * (x + y);
        side += (x - y) * (x - y);
        peak = peak.max(a.abs()).max(b.abs());
    }
    let dc = if n > 0 { [sl / n as f64, sr / n as f64] } else { [0.0, 0.0] };
    let both = ll > 0.0 && rr > 0.0;
    let silent_channel = if ll > 0.0 || rr > 0.0 {
        let floor = 10f64.powf(SILENT_CHANNEL_DB / 10.0);
        if ll <= rr * floor { Some("left") } else if rr <= ll * floor { Some("right") } else { None }
    } else {
        None
    };
    // Skip the two clipping scans whenever the sample peak is below the clipping threshold.
    let clipped_samples = if peak >= CLIP_THRESHOLD {
        clipping(s, CLIP_THRESHOLD, CLIP_MIN_RUN).iter().map(|c| c.samples).sum()
    } else {
        0
    };
    Stats {
        sample_peak_dbfs: r3(amp_db(peak as f64)),
        rms_dbfs: if n > 0 { r3(pow_db((ll + rr) / (2 * n) as f64)) } else { None },
        clipped_samples,
        dc_offset: dc.map(|d| round(d, 9)),
        dc_offset_dbfs: dc.map(|d| r3(amp_db(d.abs()))),
        correlation: both.then(|| round(lr / (ll * rr).sqrt(), 4)),
        balance_db: both.then(|| round(10.0 * (ll / rr).log10(), 3)),
        near_mono: s.is_mono() || (mid > 0.0 && side <= mid * 10f64.powf(NEAR_MONO_DB / 10.0)),
        silent_channel,
    }
}

// ---------------------------------------------------------------------------------------------
// Frame levels, noise floor, activity

/// 10 ms RMS levels in dBFS (power mean over both channels; [SILENT_DB] for digital silence).
pub fn frame_levels(s: Signal) -> Vec<f64> {
    s.l.chunks(FRAME)
        .zip(s.r.chunks(FRAME))
        .map(|(l, r)| {
            let p: f64 = l.iter().zip(r).map(|(a, b)| (*a as f64) * (*a as f64) + (*b as f64) * (*b as f64)).sum::<f64>() / (2 * l.len()) as f64;
            pow_db(p).unwrap_or(SILENT_DB).max(SILENT_DB)
        })
        .collect()
}

/// The `p`-th percentile (0..=100, nearest rank) of the levels that are not digital silence.
pub fn percentile(levels: &[f64], p: f64) -> Option<f64> {
    let mut v: Vec<f64> = levels.iter().copied().filter(|x| *x > SILENT_BELOW).collect();
    if v.is_empty() { return None; }
    let rank = (((p / 100.0) * (v.len() - 1) as f64).round() as usize).min(v.len() - 1);
    Some(*v.select_nth_unstable_by(rank, f64::total_cmp).1)
}

/// Noise floor estimate, dBFS: the 10th percentile of the non-silent frame levels.
pub fn noise_floor(levels: &[f64]) -> Option<f64> { percentile(levels, 10.0) }

/// Voice / sound activity of one signal ([vad]).
#[derive(Clone, Debug, Default)]
pub struct Vad {
    pub floor_db: Option<f64>,
    pub on_db: Option<f64>,
    pub off_db: Option<f64>,
    /// Per frame.
    pub active: Vec<bool>,
    /// Active regions, frames `[a, b)`.
    pub regions: Vec<(usize, usize)>,
}

impl Vad {
    pub fn active_frames(&self) -> usize { self.regions.iter().map(|(a, b)| b - a).sum() }
}

/// Merge runs closer than `gap` frames, then drop runs shorter than `min` frames.
fn merge_runs(runs: Vec<(usize, usize)>, gap: usize, min: usize) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (a, b) in runs {
        match out.last_mut() {
            Some(last) if a <= last.1 + gap => last.1 = b,
            _ => out.push((a, b)),
        }
    }
    out.retain(|(a, b)| b - a >= min);
    out
}

/// Runs of `true`, frames `[a, b)`.
fn runs(mask: impl IntoIterator<Item = bool>) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    let mut n = 0;
    for (i, m) in mask.into_iter().enumerate() {
        match (m, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push((s, i));
                start = None;
            }
            _ => {}
        }
        n = i + 1;
    }
    if let Some(s) = start { out.push((s, n)); }
    out
}

/// Energy VAD with hysteresis (see the crate docs).
pub fn vad(levels: &[f64]) -> Vad {
    let mut v: Vec<f64> = levels.iter().copied().filter(|x| *x > SILENT_BELOW).collect();
    if v.is_empty() {
        return Vad { active: vec![false; levels.len()], ..Vad::default() };
    }
    let last = v.len() - 1;
    let r10 = ((0.10 * last as f64).round() as usize).min(last);
    let r95 = ((0.95 * last as f64).round() as usize).min(last);
    let floor = *v.select_nth_unstable_by(r10, f64::total_cmp).1;
    let p95 = if r95 == r10 {
        floor
    } else {
        *v[r10 + 1..].select_nth_unstable_by(r95 - r10 - 1, f64::total_cmp).1
    };
    let on = (floor + VAD_FLOOR_MARGIN_DB).min(p95 - VAD_RANGE_DB).max(VAD_MIN_ON_DB);
    let off = on - VAD_HYSTERESIS_DB;
    let above_off = runs(levels.iter().map(|l| *l >= off));
    let hyst: Vec<(usize, usize)> = above_off.into_iter().filter(|(a, b)| levels[*a..*b].iter().any(|l| *l >= on)).collect();
    let regions = merge_runs(hyst, VAD_HANGOVER_FRAMES, VAD_MIN_FRAMES);
    let mut active = vec![false; levels.len()];
    for (a, b) in &regions { active[*a..*b].iter_mut().for_each(|x| *x = true); }
    Vad { floor_db: Some(floor), on_db: Some(on), off_db: Some(off), active, regions }
}

// ---------------------------------------------------------------------------------------------
// Crosstalk, overlap

/// Bleed of one track into another ([bleed]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BleedEstimate {
    /// Bleed found (see the crate docs).
    pub detected: bool,
    /// Median level of the receiving track relative to the source track during the source's
    /// single-speaker frames, dB.
    pub level_db: Option<f64>,
    /// Pearson correlation of the two dB envelopes over those frames.
    pub envelope_correlation: Option<f64>,
    /// Frames measured.
    pub frames: usize,
}

fn median(v: &mut [f64]) -> Option<f64> {
    if v.is_empty() { return None; }
    v.sort_by(f64::total_cmp);
    Some(v[v.len() / 2])
}

fn pearson(x: &[f64], y: &[f64]) -> Option<f64> {
    let n = x.len().min(y.len());
    if n < 2 { return None; }
    let mx = x[..n].iter().sum::<f64>() / n as f64;
    let my = y[..n].iter().sum::<f64>() / n as f64;
    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for i in 0..n {
        let (a, b) = (x[i] - mx, y[i] - my);
        sxy += a * b;
        sxx += a * a;
        syy += b * b;
    }
    (sxx > 0.0 && syy > 0.0).then(|| sxy / (sxx * syy).sqrt())
}

/// Bleed of `from` (levels and VAD) into `to` (levels and noise floor). See the crate docs.
pub fn bleed(from: &[f64], from_vad: &Vad, to: &[f64], to_floor: Option<f64>) -> BleedEstimate {
    let n = from.len().min(to.len());
    let frames: Vec<usize> = (0..n).filter(|&i| from_vad.active[i] && from[i] > SILENT_BELOW && to[i] > SILENT_BELOW).collect();
    if frames.len() < 100 { return BleedEstimate { frames: frames.len(), ..Default::default() }; }
    let mut d: Vec<f64> = frames.iter().map(|&i| to[i] - from[i]).collect();
    let p25 = percentile(&d, 25.0).expect("non-empty");
    let single: Vec<usize> = frames.iter().zip(&d).filter(|(_, x)| **x <= p25 + BLEED_MARGIN_DB).map(|(i, _)| *i).collect();
    let xs: Vec<f64> = single.iter().map(|&i| from[i]).collect();
    let ys: Vec<f64> = single.iter().map(|&i| to[i]).collect();
    let corr = pearson(&xs, &ys);
    d.retain(|x| *x <= p25 + BLEED_MARGIN_DB);
    let level = median(&mut d);
    let mut to_levels = ys.clone();
    let to_med = median(&mut to_levels);
    let above_floor = match (to_med, to_floor) {
        (Some(m), Some(f)) => m >= f + BLEED_MARGIN_DB,
        _ => false,
    };
    BleedEstimate {
        detected: corr.is_some_and(|c| c >= BLEED_MIN_CORRELATION) && above_floor,
        level_db: r3(level),
        envelope_correlation: corr.map(|c| round(c, 4)),
        frames: single.len(),
    }
}

/// An overlap between two tracks, frames `[a, b)`, with a score 0..=1.
#[derive(Clone, Debug, PartialEq)]
pub struct Overlap {
    pub frames: (usize, usize),
    pub score: f64,
}

/// Frames where both tracks are active and neither is explained by the other's bleed.
/// `bleed_ab`: level of B relative to A when only A talks (A into B), when detected.
/// Overlaps closer than 100 ms are merged; shorter than `min_frames` dropped.
pub fn overlap(a: &[f64], a_vad: &Vad, b: &[f64], b_vad: &Vad, bleed_ab: Option<f64>, bleed_ba: Option<f64>, min_frames: usize) -> Vec<Overlap> {
    let n = a.len().min(b.len());
    let margin = |i: usize| -> f64 {
        let ma = a[i] - bleed_ba.map_or(f64::NEG_INFINITY, |x| b[i] + x + BLEED_MARGIN_DB);
        let mb = b[i] - bleed_ab.map_or(f64::NEG_INFINITY, |x| a[i] + x + BLEED_MARGIN_DB);
        // and both above their activity (off) threshold in this frame
        let oa = a[i] - a_vad.off_db.unwrap_or(f64::INFINITY);
        let ob = b[i] - b_vad.off_db.unwrap_or(f64::INFINITY);
        ma.min(mb).min(oa).min(ob)
    };
    let hit: Vec<bool> = (0..n).map(|i| a_vad.active[i] && b_vad.active[i] && margin(i) > 0.0).collect();
    let regions = merge_runs(runs(hit.iter().copied()), 10, min_frames.max(1));
    regions
        .into_iter()
        .map(|(s, e)| {
            let hits = hit[s..e].iter().filter(|h| **h).count();
            let m: f64 = (s..e).filter(|i| hit[*i]).map(|i| margin(i).min(20.0)).sum::<f64>() / hits.max(1) as f64;
            let score = round((hits as f64 / (e - s) as f64) * (m / 10.0).clamp(0.2, 1.0), 3);
            Overlap { frames: (s, e), score }
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Silence, clipping, level jumps

/// Default silence threshold, dBFS (10 ms RMS).
pub const SILENCE_THRESHOLD_DB: f64 = -50.0;
/// Default minimum silence, ms.
pub const SILENCE_MIN_MS: f64 = 1500.0;
/// Default silence left after a suggested trim, ms.
pub const SILENCE_KEEP_MS: f64 = 500.0;

/// A silent region, frames `[a, b)`; `level_db` = the loudest frame inside (max over tracks).
#[derive(Clone, Debug, PartialEq)]
pub struct Silence {
    pub frames: (usize, usize),
    pub level_db: f64,
    pub score: f64,
}

/// Frames where every track's level is below `threshold_db`, at least `min_frames` long.
pub fn silence(tracks: &[&[f64]], threshold_db: f64, min_frames: usize) -> Vec<Silence> {
    let n = tracks.iter().map(|t| t.len()).max().unwrap_or(0);
    let lvl = |i: usize| tracks.iter().map(|t| t.get(i).copied().unwrap_or(SILENT_DB)).fold(SILENT_DB, f64::max);
    let quiet = runs((0..n).map(|i| lvl(i) < threshold_db));
    merge_runs(quiet, SILENCE_BRIDGE_FRAMES, min_frames.max(1))
        .into_iter()
        .map(|(a, b)| {
            let level = (a..b).map(lvl).fold(SILENT_DB, f64::max);
            // how clearly silent: the loudest frame 10 dB under the threshold or more = 1
            let score = round(((threshold_db - level) / 10.0).clamp(0.1, 1.0), 3);
            Silence { frames: (a, b), level_db: round(level, 3), score }
        })
        .collect()
}

/// Default clip level: −0.01 dBFS.
pub const CLIP_THRESHOLD: f32 = 0.998_85;
/// Default minimum clipping run (consecutive samples on one channel).
pub const CLIP_MIN_RUN: usize = 3;

/// A clipped region (runs within 10 ms of each other merged, both channels).
#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    pub span: Span,
    /// Samples in clipping runs (L and R counted separately).
    pub samples: u64,
    /// Longest run, samples.
    pub max_run: u64,
    /// Highest |sample|, linear.
    pub peak: f32,
}

/// Clipping runs (see the crate docs), merged into regions.
pub fn clipping(s: Signal, threshold: f32, min_run: usize) -> Vec<Clip> {
    let mut found: Vec<(usize, usize)> = Vec::new();
    let chans: &[&[f32]] = if s.is_mono() { &[s.l] } else { &[s.l, s.r] };
    for x in chans {
        let mut i = 0;
        while i < x.len() {
            if x[i].abs() >= threshold {
                let mut j = i;
                let mut over = false;
                while j < x.len() && x[j].abs() >= threshold {
                    over |= x[j].abs() > 1.0;
                    j += 1;
                }
                if j - i >= min_run.max(1) || over { found.push((i, j)); }
                i = j;
            } else {
                i += 1;
            }
        }
    }
    found.sort();
    let mut regions: Vec<(usize, usize, u64, u64)> = Vec::new(); // start, end, samples, max run
    for (a, b) in found {
        let len = (b - a) as u64;
        match regions.last_mut() {
            Some(r) if a <= r.1 + FRAME => {
                r.1 = r.1.max(b);
                r.2 += len;
                r.3 = r.3.max(len);
            }
            _ => regions.push((a, b, len, len)),
        }
    }
    let k = if s.is_mono() { 2 } else { 1 }; // a mono file clips on both output channels
    regions
        .into_iter()
        .map(|(a, b, n, run)| {
            let peak = s.l[a..b].iter().chain(&s.r[a..b]).fold(0.0f32, |m, v| m.max(v.abs()));
            Clip { span: Span::new(a as u64, b as u64), samples: n * k, max_run: run, peak }
        })
        .collect()
}

/// A level jump at a frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Jump {
    pub frame: usize,
    pub before_db: f64,
    pub after_db: f64,
    pub delta_db: f64,
    pub score: f64,
}

/// Level jumps of at least `threshold_db` (see the crate docs). `active`: which frames count.
pub fn level_jumps(levels: &[f64], active: &[bool], threshold_db: f64) -> Vec<Jump> {
    let n = levels.len().min(active.len());
    // prefix sums of active power and active count
    let mut pw = vec![0.0f64; n + 1];
    let mut cnt = vec![0usize; n + 1];
    for i in 0..n {
        let on = active[i] && levels[i] > SILENT_BELOW;
        pw[i + 1] = pw[i] + if on { 10f64.powf(levels[i] / 10.0) } else { 0.0 };
        cnt[i + 1] = cnt[i] + on as usize;
    }
    let side = |a: usize, b: usize| -> Option<f64> {
        let c = cnt[b] - cnt[a];
        (c >= JUMP_MIN_ACTIVE_FRAMES).then(|| 10.0 * ((pw[b] - pw[a]) / c as f64).log10())
    };
    let mut cands: Vec<Jump> = Vec::new();
    let mut t = JUMP_HOP_FRAMES;
    while t < n {
        let (a, b) = (t.saturating_sub(JUMP_WINDOW_FRAMES), (t + JUMP_WINDOW_FRAMES).min(n));
        if let (Some(before), Some(after)) = (side(a, t), side(t, b)) {
            let d = after - before;
            if d.abs() >= threshold_db {
                cands.push(Jump { frame: t, before_db: round(before, 3), after_db: round(after, 3), delta_db: round(d, 3), score: round((d.abs() / (2.0 * threshold_db)).min(1.0), 3) });
            }
        }
        t += JUMP_HOP_FRAMES;
    }
    // one jump per group of consecutive candidates of the same sign: the largest
    let mut out: Vec<Jump> = Vec::new();
    let mut prev: Option<usize> = None;
    for c in cands {
        let joins = prev.is_some_and(|p| c.frame == p + JUMP_HOP_FRAMES) && out.last().is_some_and(|l| (l.delta_db > 0.0) == (c.delta_db > 0.0));
        prev = Some(c.frame);
        if joins {
            let l = out.last_mut().expect("joins needs a last");
            if c.delta_db.abs() > l.delta_db.abs() { *l = c; }
        } else {
            out.push(c);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Diff

/// A sample-level comparison of two signals ([diff]).
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct Diff {
    /// Same length and every sample equal (bit-for-bit, as f32).
    pub identical: bool,
    pub frames_a: u64,
    pub frames_b: u64,
    /// Frames compared (the shorter length).
    pub compared_frames: u64,
    /// Max |a − b| over both channels, linear (exact, not rounded).
    pub max_abs_diff: f64,
    /// The same in dBFS; null when 0.
    pub max_abs_diff_dbfs: Option<f64>,
    /// Frame of the max difference (null when 0).
    pub max_abs_diff_at: Option<u64>,
    /// RMS of a − b over the compared frames, both channels, linear.
    pub rms_diff: f64,
    pub rms_diff_dbfs: Option<f64>,
    /// Samples (L and R counted separately) that differ at all.
    pub differing_samples: u64,
    /// 10 ms frames where |a − b| exceeds the threshold, merged, plus any length difference.
    pub changed_regions: Vec<Span>,
    /// More regions than listed.
    pub regions_truncated: bool,
}

/// Compare `a` and `b`. A frame (10 ms) is changed when some |a − b| in it is above `threshold`
/// (linear; 0 = any difference). At most `max_regions` regions are listed.
pub fn diff(a: Signal, b: Signal, threshold: f64, max_regions: usize) -> Diff {
    let n = a.frames().min(b.frames());
    let (mut max, mut at, mut sum, mut differing) = (0.0f64, None, 0.0f64, 0u64);
    let mut changed: Vec<bool> = Vec::with_capacity(n.div_ceil(FRAME) + 1);
    let mut frame_max = 0.0f64;
    for i in 0..n {
        for (x, y) in [(a.l[i], b.l[i]), (a.r[i], b.r[i])] {
            if x.to_bits() != y.to_bits() { differing += 1; }
            let d = (x as f64 - y as f64).abs();
            let d = if d.is_nan() { f64::INFINITY } else { d };
            sum += if d.is_finite() { d * d } else { 0.0 };
            if d > max {
                max = d;
                at = Some(i as u64);
            }
            frame_max = frame_max.max(d);
        }
        if (i + 1) % FRAME == 0 || i + 1 == n {
            changed.push(frame_max > threshold);
            frame_max = 0.0;
        }
    }
    let mut regions: Vec<Span> = runs(changed.iter().copied()).into_iter().map(|(s, e)| Span::of_frames(s, e, n)).collect();
    let longer = a.frames().max(b.frames());
    if longer > n {
        match regions.last_mut() {
            Some(r) if r.end == n as u64 => *r = Span::new(r.start, longer as u64),
            _ => regions.push(Span::new(n as u64, longer as u64)),
        }
    }
    let truncated = regions.len() > max_regions;
    regions.truncate(max_regions);
    let rms = if n > 0 { (sum / (2 * n) as f64).sqrt() } else { 0.0 };
    Diff {
        identical: a.frames() == b.frames() && differing == 0,
        frames_a: a.frames() as u64,
        frames_b: b.frames() as u64,
        compared_frames: n as u64,
        max_abs_diff: max,
        max_abs_diff_dbfs: r3(amp_db(max)),
        max_abs_diff_at: at,
        rms_diff: rms,
        rms_diff_dbfs: r3(amp_db(rms)),
        differing_samples: differing,
        changed_regions: regions,
        regions_truncated: truncated,
    }
}

pub mod rhythm;
pub mod spectrum;

#[cfg(test)]
mod tests;
