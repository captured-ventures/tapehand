//! Loudness master for the Stream bus: an EBU R128 / ITU-R BS.1770 loudness meter, a true-peak
//! limiter and a slow loudness "auto-ride", as pure DSP modules (no engine wiring here).
//!
//! # Signal flow (wave 2 wires this into the engine)
//! ```text
//!   master bus -> [LoudnessMaster: AutoRide -> TruePeakLimiter] -> soft clip -> LoudnessMeter (post-clip tap)
//! ```
//! [LoudnessMaster::process] runs in place. The meter is separate ([LoudnessMeter::process]) so the
//! engine can tap it after its soft clip. With the default ceiling (-1 dBTP, i.e. 0.891 linear),
//! the limiter output stays under the engine's 0.9 soft-clip knee, so the clip never touches it.
//!
//! # LoudnessMeter ("EBU Mode", EBU Tech 3341 v4 / ITU-R BS.1770-5)
//! - K-weighting: the BS.1770 48 kHz two-stage coefficients (Tables 1 and 2), f64 state, channel
//!   weights G = 1 (stereo), `L = -0.691 + 10 log10(sum of channel mean squares)`.
//! - Energy is accumulated in 10 ms **sub-slices** (480 samples, counted by samples, not by process
//!   calls). Momentary = the last 40 sub-slices (400 ms), Short-term = the last 300 (3 s).
//!   DESIGN DECISION: the brief asked for 100 ms slices. Values are still *published* every 100 ms
//!   (Tech 3341: S >= 10 Hz), gating blocks still hop by 100 ms and LRA samples S at 10 Hz, but the
//!   max-M / max-S trackers run every 10 ms: with a 100 ms hop, Tech 3341 case 14 (400 ms tones
//!   offset by i * 20 ms) under-reads max M by up to 0.46 LU (tolerance 0.1) and case 11 by 0.07.
//! - Integrated: 400 ms gating blocks at 75 % overlap (every 100 ms; the hop grid starts at the
//!   reset), absolute gate -70 LUFS, relative gate -10 LU (BS.1770-5 / Tech 3341 sec. 2.3). An
//!   incomplete block at the end is never counted. Blocks go into a fixed histogram of 8000 bins
//!   (0.01 LU, -70..+10 LUFS; louder blocks land in the top bin) holding a count AND the f64 energy
//!   sum per bin, so the gated mean is exact except for the one bin straddling the relative gate
//!   (included when its own mean loudness passes the gate). Memory is bounded for multi-hour (or
//!   multi-year: u32 counts) streams. Rescanned once a second (and on [LoudnessMeter::refresh]).
//! - LRA (EBU Tech 3342, parameters VERIFIED against the 2023 PDF and its MATLAB reference): short-
//!   term (3 s) values at 10 Hz from complete windows only, absolute gate -70 LUFS (`>=`), relative
//!   gate -20 LU below the abs-gated power mean (`>=`), LRA = P95 - P10 with the reference's
//!   1-based rank `round((n - 1) * p / 100 + 1)`. Same histogram scheme (0.01 LU bins).
//! - Max momentary / short-term (reset with the integrated measurement), true-peak max in dBTP
//!   (4x BS.1770 Annex 2 interpolator, [crate::truepeak]), running / stand-by state and reset
//!   (Tech 3341 sec. 2.2), applied lock-free through [LoudnessControl]. In stand-by, M and S keep
//!   updating (live), I / LRA / maxima / true-peak max are frozen; on resume the gating grid
//!   restarts (blocks straddling the pause are dropped). `led:lra_settling` is lit for the first
//!   60 s of measurement (Tech 3341 sec. 2.4).
//!
//! # TruePeakLimiter
//! Stereo-linked, lookahead, true-peak-aware:
//! ```text
//!   x -> 4x TP detector (max over L/R, incl. sample peak) -> g_req = min(1, ceil' / tp)
//!     -> sliding minimum over LIM_HOLD_LEN (monotonic deque, fixed arrays)
//!     -> release (instant attack; one-pole release, fixed or AUTO)
//!     -> moving average over LIM_AVG_LEN        -> gain
//!   x -> delay LIM_LATENCY ------------------------------------------------------> * gain -> out
//! ```
//! `ceil' = ceiling - LIM_MARGIN_DB` (internal margin, 0.3 dB: covers the 4x interpolator's
//! under-read and passband ripple, see [crate::truepeak]). The hold window is the average
//! length plus LIM_PRE + LIM_POST samples and the delay is centred so the averaged gain is FULLY
//! arrived (<= g_req) on every output sample from LIM_PRE samples before to LIM_POST samples after
//! the detected inter-sample peak (whose interpolator support spans those neighbours). Latency =
//! TP_DETECTOR_DELAY (6) + LIM_AVG_LEN - 1 + LIM_PRE = 96 samples (2.0 ms), see
//! [TruePeakLimiter::latency]. With no gain reduction the output is the delayed input BIT-EXACTLY
//! (a counter of non-unity values in the average window forces gain = 1.0 and re-seeds the running
//! sum; the release snaps to 1.0 once within 1e-6). Ceiling range -6..-1 dBTP (capped at -1.0).
//! AUTO release: tau = 30 ms + 470 ms * clamp(avgGR / 6 dB, 0, 1) where avgGR is a 1 s average of
//! the per-block max GR: isolated peaks release fast, sustained limiting releases slowly
//! (less distortion / pumping). The average advances once per [BLOCK_FRAMES] frames processed
//! (once per call when a call is longer), with the max GR over those frames, so a 480-frame block
//! split into shorter calls (the offline renderer splitting at a scheduled command) releases
//! exactly as the whole block would.
//!
//! # AutoRide
//! A slow loudness rider with its own K-weighted M/S measurement of its INPUT (open loop: the
//! post-clip meter would close a loop with ~3 s of lag and let boosted noise lift itself over the
//! freeze gate). Every 100 ms: if `S_in > max(target - 20, -50)` and `M_in > target - 15`
//! (silence / pauses freeze the gain), `err = target - (S_in + gain)`; when |err| > 1 LU (dead band)
//! it starts chasing, stepping at most `speed * 0.1 s` dB per tick (rate limit) until |err| <= 0.1,
//! clamped to [max cut, max boost]. The linear gain ramps per sample over the next 100 ms.
//! DESIGN DECISION: `S_in` is an *activity-gated* short-term loudness: the power mean over the last
//! 3 s of only those 10 ms sub-slices whose momentary loudness passed the M gate, and at least 1 s
//! of such audio is required. A plain S still contains the silence before a start / after a long
//! pause for up to 3 s, during which the rider would boost by mistake (and then undo it).
//!
//! # LoudnessMaster
//! AutoRide -> TruePeakLimiter, both governed by [LOUDNESS_PARAMS]. Engaging / disengaging either
//! one fades the output out over 5 ms, switches (latency changes 0 <-> 96), and fades back in over
//! 5 ms. When the ride switches while the limiter stays in the path, the output stays muted for a
//! further 96 samples (2 ms) so the old ride gain flushes out of the limiter's delay line first. With both off (the defaults) the buffer is not touched at all and latency is 0, so an old
//! session's Stream bus stays bit-identical.
//!
//! # Meter-name convention (new prefixes, see [LOUDNESS_METERS])
//! | prefix   | unit / meaning                                                            |
//! |----------|---------------------------------------------------------------------------|
//! | `lufs:`  | absolute loudness level, LUFS (`lufs:m`, `lufs:s`, `lufs:i`, `..._max`)     |
//! | `lu:`    | loudness difference or range, LU (>= 0), e.g. `lu:lra`                     |
//! | `tp:`    | true-peak level, dBTP (`tp:max` = max since reset)                         |
//! | `gr:`    | gain reduction, dB, positive (existing convention)                        |
//! | `db:`    | signed gain, dB (+ boost / - cut), e.g. `db:ride`                          |
//! | `led:`   | 0.0 / 1.0 indicator (existing convention)                                 |
//!
//! These are written with `store()` and must be read with `load()` (never `take()`: it zeroes the
//! slot and 0.0 would read as "0 LUFS"). [LUFS_NONE] (-200.0; anything <= -100 means "no reading")
//! is stored for "no value yet / silence / everything gated" in `lufs:`, `lu:` and `tp:` slots.
//!
//! # Realtime
//! `process` paths allocate nothing, take no locks and do no I/O (tests/loudness_alloc.rs counts);
//! histograms and delay lines are preallocated in `new`; params are re-read only when
//! [ParamBank::generation] changes; every gain change is ramped per sample; non-finite input is
//! treated as 0.0 and filter states are flushed against denormals / NaN every 10 ms.
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use tapehand_core::{BLOCK_FRAMES, SAMPLE_RATE};

use crate::params::{MeterBank, ParamBank, ParamSpec, Taper};
use crate::truepeak::{to_dbtp, StereoTruePeak, TruePeakInterpolator, TP_DETECTOR_DELAY, TP_MAX_GAIN, TP_TAPS_PER_PHASE};

// =====================================================================================
// Constants
// =====================================================================================

const FS: usize = SAMPLE_RATE as usize;
/// Sub-slice length: 10 ms.
pub const SUB_FRAMES: usize = FS / 100;
/// Sub-slices per 100 ms slice (publish / gating hop / LRA sampling).
pub const SUBS_PER_SLICE: usize = 10;
/// Momentary window: 400 ms.
pub const MOMENTARY_SUBS: usize = 40;
/// Short-term window: 3 s.
pub const SHORT_TERM_SUBS: usize = 300;
/// Integrated / LRA rescan period: 1 s.
const SCAN_SUBS: u64 = 100;
/// LRA "not yet stable" indication: first 60 s (Tech 3341 sec. 2.4).
const LRA_SETTLE_SUBS: u64 = 6000;
/// "No reading" sentinel for `lufs:` / `lu:` / `tp:` meter slots and accessors.
pub const LUFS_NONE: f32 = -200.0;

const LUFS_OFFSET: f64 = -0.691;
/// Absolute gate (BS.1770 / Tech 3342).
pub const ABS_GATE_LUFS: f64 = -70.0;
/// Integrated relative gate (BS.1770-5, Tech 3341 v4).
pub const REL_GATE_I_LU: f64 = -10.0;
/// LRA relative gate (Tech 3342).
pub const REL_GATE_LRA_LU: f64 = -20.0;
const LRA_PCT_LOW: f64 = 10.0;
const LRA_PCT_HIGH: f64 = 95.0;
/// Histogram resolution and size: 0.01 LU bins from -70 to +10 LUFS.
const HIST_BIN_LU: f64 = 0.01;
pub const HIST_BINS: usize = 8000;

// BS.1770-5 K-weighting at 48 kHz: stage 1 (head shelf, Table 1), stage 2 (RLB high-pass, Table 2).
const K1_B: [f64; 3] = [1.53512485958697, -2.69169618940638, 1.19839281085285];
const K1_A: [f64; 2] = [-1.69065929318241, 0.73248077421585];
const K2_B: [f64; 3] = [1.0, -2.0, 1.0];
const K2_A: [f64; 2] = [-1.99004745483398, 0.99007225036621];

/// Limiter moving-average length (samples).
pub const LIM_AVG_LEN: usize = 83;
/// Samples before the detected peak that get the full gain.
pub const LIM_PRE: usize = 8;
/// Samples after the detected peak (interval start) that get the full gain (covers n+1 too).
pub const LIM_POST: usize = 9;
/// Sliding-minimum (hold) window.
pub const LIM_HOLD_LEN: usize = LIM_AVG_LEN + LIM_PRE + LIM_POST;
/// Limiter audio delay in samples (96 = 2.0 ms at 48 kHz).
pub const LIM_LATENCY: usize = TP_DETECTOR_DELAY + LIM_AVG_LEN - 1 + LIM_PRE;
/// Internal detector margin below the ceiling (dB).
pub const LIM_MARGIN_DB: f32 = 0.3;
pub const LIM_CEILING_MIN_DBTP: f32 = -6.0;
pub const LIM_CEILING_MAX_DBTP: f32 = -1.0;
pub const LIM_RELEASE_MIN_MS: f32 = 20.0;
pub const LIM_RELEASE_MAX_MS: f32 = 500.0;
const LIM_AUTO_FAST_S: f32 = 0.030;
const LIM_AUTO_SLOW_S: f32 = 0.500;
const LIM_AUTO_GR_FULL_DB: f32 = 6.0;
const LIM_AUTO_AVG_S: f32 = 1.0;
/// Release snaps to the target once this close (keeps the bit-exact path reachable).
const LIM_SNAP: f64 = 1.0e-6;

/// AutoRide: dead band (LU).
pub const RIDE_DEADBAND_LU: f32 = 1.0;
/// AutoRide: a chase stops once within this many LU of the target.
const RIDE_SETTLE_LU: f32 = 0.1;
/// AutoRide: minimum active audio (sub-slices) in the 3 s window before it steers: 1 s.
const RIDE_MIN_ACTIVE_SUBS: usize = 100;
/// AutoRide decision period (samples): 100 ms.
const RIDE_TICK_SAMPLES: u32 = (SUB_FRAMES * SUBS_PER_SLICE) as u32;

/// Engage / disengage fade length: 5 ms out, then 5 ms in.
pub const SWITCH_FADE_FRAMES: u32 = (FS / 200) as u32;

// =====================================================================================
// Public contract: params, meters, presets
// =====================================================================================

pub const LOUDNESS_MAGIC: &[u8; 8] = b"SMXLOUD1";

/// Parameter indices into [LOUDNESS_PARAMS].
pub mod p {
    pub const LIM_ON: usize = 0;
    pub const LIM_CEILING: usize = 1;
    pub const LIM_RELEASE: usize = 2;
    pub const LIM_AUTO_REL: usize = 3;
    pub const RIDE_ON: usize = 4;
    pub const RIDE_TARGET: usize = 5;
    pub const RIDE_MAX_BOOST: usize = 6;
    pub const RIDE_MAX_CUT: usize = 7;
    pub const RIDE_SPEED: usize = 8;
    pub const COUNT: usize = 9;
}

/// Meter indices into [LOUDNESS_METERS].
pub mod m {
    pub const LUFS_M: usize = 0;
    pub const LUFS_S: usize = 1;
    pub const LUFS_I: usize = 2;
    pub const LU_LRA: usize = 3;
    pub const TP_MAX: usize = 4;
    pub const LUFS_M_MAX: usize = 5;
    pub const LUFS_S_MAX: usize = 6;
    pub const LED_LRA_SETTLING: usize = 7;
    pub const LED_RUNNING: usize = 8;
    pub const GR_LIM: usize = 9;
    pub const DB_RIDE: usize = 10;
    pub const COUNT: usize = 11;
}

/// One bank shared by [LoudnessMeter] (slots 0..=8) and [LoudnessMaster] (`gr:lim`, `db:ride`).
pub static LOUDNESS_METERS: [&str; m::COUNT] = [
    "lufs:m", "lufs:s", "lufs:i", "lu:lra", "tp:max", "lufs:m_max", "lufs:s_max", "led:lra_settling", "led:running",
    "gr:lim", "db:ride",
];

fn fmt_toggle(v: f32) -> String { if v >= 0.5 { "ON".into() } else { "OFF".into() } }
fn fmt_dbtp(v: f32) -> String { format!("{v:.1} dBTP") }
fn fmt_ms(v: f32) -> String { format!("{v:.0} ms") }
fn fmt_lufs(v: f32) -> String { format!("{v:.1} LUFS") }
fn fmt_db(v: f32) -> String { format!("{v:+.1} dB") }
fn fmt_rate(v: f32) -> String { format!("{v:.2} dB/s") }

pub static LOUDNESS_PARAMS: [ParamSpec; p::COUNT] = [
    ParamSpec { id: "lim_on", name: "LIMITER", min: 0.0, max: 1.0, default: 0.0, taper: Taper::Toggle, off_at_min: true, format: fmt_toggle },
    ParamSpec { id: "lim_ceiling", name: "CEILING", min: LIM_CEILING_MIN_DBTP, max: LIM_CEILING_MAX_DBTP, default: -1.0, taper: Taper::Linear, off_at_min: false, format: fmt_dbtp },
    ParamSpec { id: "lim_release", name: "RELEASE", min: LIM_RELEASE_MIN_MS, max: LIM_RELEASE_MAX_MS, default: 100.0, taper: Taper::Log, off_at_min: false, format: fmt_ms },
    ParamSpec { id: "lim_auto_rel", name: "AUTO REL", min: 0.0, max: 1.0, default: 1.0, taper: Taper::Toggle, off_at_min: false, format: fmt_toggle },
    ParamSpec { id: "ride_on", name: "AUTO-RIDE", min: 0.0, max: 1.0, default: 0.0, taper: Taper::Toggle, off_at_min: true, format: fmt_toggle },
    ParamSpec { id: "ride_target", name: "TARGET", min: -30.0, max: -10.0, default: -14.0, taper: Taper::Linear, off_at_min: false, format: fmt_lufs },
    ParamSpec { id: "ride_max_boost", name: "MAX BOOST", min: 0.0, max: 12.0, default: 6.0, taper: Taper::Linear, off_at_min: false, format: fmt_db },
    ParamSpec { id: "ride_max_cut", name: "MAX CUT", min: -24.0, max: 0.0, default: -12.0, taper: Taper::Linear, off_at_min: false, format: fmt_db },
    ParamSpec { id: "ride_speed", name: "SPEED", min: 0.1, max: 5.0, default: 0.5, taper: Taper::Log, off_at_min: false, format: fmt_rate },
];

/// A delivery target: integrated loudness target and true-peak ceiling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoudnessPreset {
    pub name: &'static str,
    pub target_lufs: f32,
    pub ceiling_dbtp: f32,
    /// Where the numbers come from (UI tooltip).
    pub source: &'static str,
}

pub static LOUDNESS_PRESETS: [LoudnessPreset; 4] = [
    LoudnessPreset {
        name: "Twitch / YouTube",
        target_lufs: -14.0,
        ceiling_dbtp: -1.0,
        source: "community convention (not a published platform specification)",
    },
    LoudnessPreset { name: "Podcast", target_lufs: -16.0, ceiling_dbtp: -1.0, source: "common podcast / spoken-word practice" },
    LoudnessPreset { name: "EBU R128", target_lufs: -23.0, ceiling_dbtp: -1.0, source: "EBU R 128 (broadcast)" },
    LoudnessPreset { name: "ATSC A/85", target_lufs: -24.0, ceiling_dbtp: -2.0, source: "ATSC A/85 (US broadcast)" },
];

/// Sets the ride TARGET and limiter CEILING from a preset (UI thread). Does not switch anything on.
pub fn apply_loudness_preset(params: &ParamBank, preset: &LoudnessPreset) {
    params.set(p::RIDE_TARGET, preset.target_lufs);
    params.set(p::LIM_CEILING, preset.ceiling_dbtp);
}

fn bank_ok(b: &MeterBank) -> bool {
    b.names().len() == m::COUNT && b.names().iter().zip(LOUDNESS_METERS.iter()).all(|(a, b)| a == b)
}

// =====================================================================================
// Helpers
// =====================================================================================

#[inline]
fn power_to_lufs(p: f64) -> f64 { if p > 0.0 && p.is_finite() { LUFS_OFFSET + 10.0 * p.log10() } else { f64::NEG_INFINITY } }

/// LUFS as f32 with the [LUFS_NONE] floor.
#[inline]
fn lufs_f32(l: f64) -> f32 { if l.is_finite() && l > LUFS_NONE as f64 { l as f32 } else { LUFS_NONE } }

#[inline]
fn sane(x: f32) -> f32 { if x.is_finite() { x } else { 0.0 } }

#[inline]
fn clean(z: &mut f64) { if !(z.is_finite() && z.abs() >= 1.0e-30) { *z = 0.0; } }

#[inline]
fn db_to_lin(db: f32) -> f32 { 10f32.powf(db / 20.0) }

#[derive(Clone, Copy)]
struct Biquad { b0: f64, b1: f64, b2: f64, a1: f64, a2: f64, z1: f64, z2: f64 }

impl Biquad {
    const fn new(b: [f64; 3], a: [f64; 2]) -> Self { Self { b0: b[0], b1: b[1], b2: b[2], a1: a[0], a2: a[1], z1: 0.0, z2: 0.0 } }
    #[inline]
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
    fn flush(&mut self) { clean(&mut self.z1); clean(&mut self.z2); }
}

/// K-weighting + 10 ms sub-slice energy ring (shared by the meter and the auto-ride).
#[derive(Clone)]
struct KCore {
    f: [[Biquad; 2]; 2],
    acc: f64,
    n: usize,
    /// Mean power (sum over channels of the K-weighted mean square) per sub-slice.
    ring: [f64; SHORT_TERM_SUBS],
    pos: usize,
    m_pow: f64,
    s_pow: f64,
}

impl KCore {
    fn new() -> Self {
        let ch = [Biquad::new(K1_B, K1_A), Biquad::new(K2_B, K2_A)];
        Self { f: [ch, ch], acc: 0.0, n: 0, ring: [0.0; SHORT_TERM_SUBS], pos: 0, m_pow: 0.0, s_pow: 0.0 }
    }
    /// Push one stereo sample; true when a sub-slice just completed (m_pow / s_pow updated).
    #[inline]
    fn push(&mut self, l: f32, r: f32) -> bool {
        let yl = { let [a, b] = &mut self.f[0]; b.run(a.run(sane(l) as f64)) };
        let yr = { let [a, b] = &mut self.f[1]; b.run(a.run(sane(r) as f64)) };
        self.acc += yl * yl + yr * yr;
        self.n += 1;
        if self.n == SUB_FRAMES { self.end_sub(); true } else { false }
    }
    fn end_sub(&mut self) {
        self.end_sub_inner(true);
    }
    fn end_sub_inner(&mut self, short_term: bool) {
        let p = self.acc / SUB_FRAMES as f64;
        self.acc = 0.0;
        self.n = 0;
        self.ring[self.pos] = if p.is_finite() { p } else { 0.0 };
        self.pos += 1;
        if self.pos == SHORT_TERM_SUBS { self.pos = 0; }
        let mut msum = 0.0;
        let mut i = self.pos;
        for _ in 0..MOMENTARY_SUBS {
            i = if i == 0 { SHORT_TERM_SUBS - 1 } else { i - 1 };
            msum += self.ring[i];
        }
        self.m_pow = msum / MOMENTARY_SUBS as f64;
        if short_term {
            let ssum: f64 = self.ring.iter().sum();
            self.s_pow = ssum / SHORT_TERM_SUBS as f64;
        }
        for ch in self.f.iter_mut() { for b in ch.iter_mut() { b.flush(); } }
    }
    /// Batch-process a stereo or mono signal in exact 10 ms sub-slices, keeping biquad state in
    /// local registers and running one filter pair on mono (`L == R`). Bit-exact to [Self::push].
    fn process_batch(&mut self, l: &[f32], r: &[f32], mono: bool, short_term: bool, mut on_sub: impl FnMut(&Self)) {
        let n = l.len().min(r.len());
        let mut off = 0;
        while off < n {
            let take = (n - off).min(SUB_FRAMES - self.n);
            let mut acc = self.acc;
            if mono {
                let [mut a, mut b] = self.f[0];
                for &x in &l[off..off + take] {
                    let y = b.run(a.run(sane(x) as f64));
                    let yy = y * y;
                    // Exact IEEE-754 identity: yy + yy == 2.0 * yy (exponent increment only).
                    acc += yy + yy;
                }
                self.f[0] = [a, b];
                self.f[1] = [a, b];
            } else {
                let [mut a0, mut b0] = self.f[0];
                let [mut a1, mut b1] = self.f[1];
                for (&xl, &xr) in l[off..off + take].iter().zip(&r[off..off + take]) {
                    let yl = b0.run(a0.run(sane(xl) as f64));
                    let yr = b1.run(a1.run(sane(xr) as f64));
                    acc += yl * yl + yr * yr;
                }
                self.f[0] = [a0, b0];
                self.f[1] = [a1, b1];
            }
            self.acc = acc;
            self.n += take;
            off += take;
            if self.n == SUB_FRAMES {
                self.end_sub_inner(short_term);
                on_sub(self);
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Bin { n: u32, e: f64 }

/// Fixed 0.01 LU histogram of block powers (count + energy sum per bin).
struct Hist { bins: Box<[Bin]>, total_n: u64, total_e: f64 }

impl Hist {
    fn new() -> Self { Self { bins: vec![Bin::default(); HIST_BINS].into_boxed_slice(), total_n: 0, total_e: 0.0 } }
    fn clear(&mut self) {
        for b in self.bins.iter_mut() { *b = Bin::default(); }
        self.total_n = 0;
        self.total_e = 0.0;
    }
    #[inline]
    fn bin_of(l: f64) -> usize { (((l - ABS_GATE_LUFS) / HIST_BIN_LU).floor().max(0.0) as usize).min(HIST_BINS - 1) }
    /// Adds a block (mean power); applies the absolute gate (`>= -70 LUFS`).
    fn add(&mut self, p: f64) {
        let l = power_to_lufs(p);
        if l.is_nan() || l < ABS_GATE_LUFS { return; }
        let b = &mut self.bins[Self::bin_of(l)];
        b.n = b.n.saturating_add(1);
        b.e += p;
        self.total_n += 1;
        self.total_e += p;
    }
    /// First candidate bin for a relative gate `thr` (LUFS) and whether that bin is included
    /// (it straddles `thr`: decided by its own mean loudness).
    fn gate_start(&self, thr: f64, strict: bool) -> (usize, bool) {
        if thr < ABS_GATE_LUFS { return (0, true); }
        let s = Self::bin_of(thr);
        let b = self.bins[s];
        let inc = b.n > 0 && {
            let l = power_to_lufs(b.e / b.n as f64);
            if strict { l > thr } else { l >= thr }
        };
        (s, inc)
    }
    /// BS.1770 gated integrated loudness (abs -70, relative -10 LU).
    fn integrated(&self) -> Option<f64> {
        if self.total_n == 0 { return None; }
        let thr = power_to_lufs(self.total_e / self.total_n as f64) + REL_GATE_I_LU;
        let (s, inc) = self.gate_start(thr, true);
        let (mut n, mut e) = (0u64, 0.0f64);
        for (i, b) in self.bins[s..].iter().enumerate() {
            if i == 0 && !inc { continue; }
            n += b.n as u64;
            e += b.e;
        }
        if n == 0 { None } else { Some(power_to_lufs(e / n as f64)) }
    }
    /// Tech 3342 loudness range.
    fn lra(&self) -> Option<f64> {
        if self.total_n == 0 { return None; }
        let thr = power_to_lufs(self.total_e / self.total_n as f64) + REL_GATE_LRA_LU;
        let (s, inc) = self.gate_start(thr, false);
        let first = if inc { s } else { s + 1 };
        if first >= HIST_BINS { return None; }
        let bins = &self.bins[first..];
        let n: u64 = bins.iter().map(|b| b.n as u64).sum();
        if n == 0 { return None; }
        let rank = |pct: f64| ((n - 1) as f64 * pct / 100.0 + 1.0).round() as u64;
        let (r_lo, r_hi) = (rank(LRA_PCT_LOW), rank(LRA_PCT_HIGH));
        let (mut lo, mut hi) = (None, None);
        let mut cum = 0u64;
        for b in bins.iter() {
            if b.n == 0 { continue; }
            cum += b.n as u64;
            if lo.is_none() && cum >= r_lo { lo = Some(power_to_lufs(b.e / b.n as f64)); }
            if cum >= r_hi { hi = Some(power_to_lufs(b.e / b.n as f64)); break; }
        }
        Some((hi? - lo?).max(0.0))
    }
}

// =====================================================================================
// LoudnessMeter
// =====================================================================================

/// Lock-free running / stand-by and reset control for a [LoudnessMeter] (UI side).
pub struct LoudnessControl {
    running: AtomicBool,
    reset_seq: AtomicU32,
}

impl LoudnessControl {
    pub fn new() -> Arc<Self> { Arc::new(Self { running: AtomicBool::new(true), reset_seq: AtomicU32::new(0) }) }
    /// Switch the meter between running (`true`) and stand-by (`false`).
    pub fn set_running(&self, on: bool) { self.running.store(on, Ordering::Release) }
    pub fn is_running(&self) -> bool { self.running.load(Ordering::Acquire) }
    /// Reset I, LRA, maxima and true-peak max (applied at the next 10 ms sub-slice boundary).
    pub fn request_reset(&self) { self.reset_seq.fetch_add(1, Ordering::AcqRel); }
}

/// EBU Mode loudness meter (stereo, 48 kHz). See the module docs.
pub struct LoudnessMeter {
    core: KCore,
    tp: StereoTruePeak,
    meters: Option<Arc<MeterBank>>,
    control: Arc<LoudnessControl>,
    reset_seen: u32,
    running: bool,
    pending_reset: bool,
    /// Consecutive running sub-slices since reset / resume (gating grid).
    run_subs: u64,
    /// Running sub-slices since reset (LRA settling, rescan period).
    measured_subs: u64,
    pub_subs: usize,
    hist_i: Hist,
    hist_s: Hist,
    m: f64,
    s: f64,
    m_max: f64,
    s_max: f64,
    tp_max: f32,
    tp_skip: usize,
    integrated: f64,
    lra: f64,
}

impl LoudnessMeter {
    /// `meters` must be built from [LOUDNESS_METERS] (otherwise it is ignored). Allocates the
    /// histograms (~190 KB): call off the audio thread.
    pub fn new(meters: Option<Arc<MeterBank>>) -> Self {
        let me = Self {
            core: KCore::new(),
            tp: StereoTruePeak::new(),
            meters: meters.filter(|b| bank_ok(b)),
            control: LoudnessControl::new(),
            reset_seen: 0,
            running: true,
            pending_reset: false,
            run_subs: 0,
            measured_subs: 0,
            pub_subs: 0,
            hist_i: Hist::new(),
            hist_s: Hist::new(),
            m: f64::NEG_INFINITY,
            s: f64::NEG_INFINITY,
            m_max: f64::NEG_INFINITY,
            s_max: f64::NEG_INFINITY,
            tp_max: 0.0,
            tp_skip: 0,
            integrated: f64::NEG_INFINITY,
            lra: f64::NEG_INFINITY,
        };
        me.publish_all();
        me
    }

    /// The UI-side control (running / stand-by, reset).
    pub fn control(&self) -> &Arc<LoudnessControl> { &self.control }

    /// Reset I, LRA, max M/S and true-peak max (Tech 3341: works in running and stand-by). Applied
    /// now if on a 10 ms sub-slice boundary, else at the next one (keeps the gating grid aligned).
    pub fn reset(&mut self) {
        if self.core.n == 0 { self.do_reset(); } else { self.pending_reset = true; }
    }

    /// Running / stand-by (also updates the shared [LoudnessControl]).
    pub fn set_running(&mut self, on: bool) {
        self.control.set_running(on);
        self.apply_running(on);
    }
    pub fn is_running(&self) -> bool { self.running }

    fn apply_running(&mut self, on: bool) {
        if on != self.running {
            self.running = on;
            if on { self.run_subs = 0; }
            if let Some(mb) = &self.meters { mb.store(m::LED_RUNNING, if on { 1.0 } else { 0.0 }); }
        }
    }

    fn do_reset(&mut self) {
        self.pending_reset = false;
        self.hist_i.clear();
        self.hist_s.clear();
        self.run_subs = 0;
        self.measured_subs = 0;
        self.m_max = f64::NEG_INFINITY;
        self.s_max = f64::NEG_INFINITY;
        self.tp_max = 0.0;
        // The interpolator's next 12 estimates still involve pre-reset samples (FIR support):
        // skip them (0.25 ms after a reset is not true-peak metered).
        self.tp_skip = TP_TAPS_PER_PHASE;
        self.integrated = f64::NEG_INFINITY;
        self.lra = f64::NEG_INFINITY;
        self.publish_all();
    }

    fn poll_control(&mut self) {
        let seq = self.control.reset_seq.load(Ordering::Acquire);
        if seq != self.reset_seen {
            self.reset_seen = seq;
            self.reset();
        }
        let run = self.control.is_running();
        self.apply_running(run);
    }

    /// Meter one block (planar stereo, any length; unequal lengths use the shorter).
    /// Engine: call post-soft-clip on the Stream bus.
    pub fn process(&mut self, l: &[f32], r: &[f32]) {
        self.poll_control();
        let mut dirty = false;
        for (&a, &b) in l.iter().zip(r) {
            let t = self.tp.push(a, b);
            if self.tp_skip > 0 {
                self.tp_skip -= 1;
            } else if self.running && t > self.tp_max {
                self.tp_max = t;
                dirty = true;
            }
            if self.core.push(a, b) { self.on_sub(); }
        }
        if dirty {
            if let Some(mb) = &self.meters { mb.store(m::TP_MAX, to_dbtp(self.tp_max).max(LUFS_NONE)); }
        }
    }

    fn on_sub(&mut self) {
        if self.pending_reset {
            // This sub-slice straddles the reset point: not part of the new measurement.
            self.do_reset();
        } else if self.running {
            self.run_subs += 1;
            self.measured_subs += 1;
            let ml = power_to_lufs(self.core.m_pow);
            let sl = power_to_lufs(self.core.s_pow);
            let ms = MOMENTARY_SUBS as u64;
            let ss = SHORT_TERM_SUBS as u64;
            // Maxima only from windows that lie entirely inside the measurement (after the reset /
            // resume), so audio from before a reset can't set them.
            if self.run_subs >= ms && ml > self.m_max { self.m_max = ml; }
            if self.run_subs >= ss && sl > self.s_max { self.s_max = sl; }
            let hop = SUBS_PER_SLICE as u64;
            if self.run_subs >= ms && (self.run_subs - ms).is_multiple_of(hop) { self.hist_i.add(self.core.m_pow); }
            if self.run_subs >= ss && (self.run_subs - ss).is_multiple_of(hop) { self.hist_s.add(self.core.s_pow); }
            if self.measured_subs.is_multiple_of(SCAN_SUBS) { self.refresh(); }
        }
        self.pub_subs += 1;
        if self.pub_subs == SUBS_PER_SLICE {
            self.pub_subs = 0;
            self.m = power_to_lufs(self.core.m_pow);
            self.s = power_to_lufs(self.core.s_pow);
            if let Some(mb) = &self.meters {
                mb.store(m::LUFS_M, lufs_f32(self.m));
                mb.store(m::LUFS_S, lufs_f32(self.s));
                mb.store(m::LUFS_M_MAX, lufs_f32(self.m_max));
                mb.store(m::LUFS_S_MAX, lufs_f32(self.s_max));
                mb.store(m::LED_LRA_SETTLING, if self.lra_settling() { 1.0 } else { 0.0 });
            }
        }
    }

    /// Rescan the histograms now (done automatically once a second while running). RT-safe
    /// (two passes over 8000 bins, no allocation).
    pub fn refresh(&mut self) {
        self.integrated = self.hist_i.integrated().unwrap_or(f64::NEG_INFINITY);
        self.lra = self.hist_s.lra().unwrap_or(f64::NEG_INFINITY);
        if let Some(mb) = &self.meters {
            mb.store(m::LUFS_I, lufs_f32(self.integrated));
            mb.store(m::LU_LRA, lufs_f32(self.lra));
        }
    }

    fn publish_all(&self) {
        if let Some(mb) = &self.meters {
            mb.store(m::LUFS_M, lufs_f32(self.m));
            mb.store(m::LUFS_S, lufs_f32(self.s));
            mb.store(m::LUFS_I, lufs_f32(self.integrated));
            mb.store(m::LU_LRA, lufs_f32(self.lra));
            mb.store(m::TP_MAX, LUFS_NONE);
            mb.store(m::LUFS_M_MAX, lufs_f32(self.m_max));
            mb.store(m::LUFS_S_MAX, lufs_f32(self.s_max));
            mb.store(m::LED_LRA_SETTLING, 1.0);
            mb.store(m::LED_RUNNING, if self.running { 1.0 } else { 0.0 });
        }
    }

    /// Momentary loudness (LUFS), as last published (every 100 ms). [LUFS_NONE] if silent.
    pub fn momentary(&self) -> f32 { lufs_f32(self.m) }
    /// Short-term loudness (LUFS), as last published (every 100 ms).
    pub fn short_term(&self) -> f32 { lufs_f32(self.s) }
    /// Momentary loudness over the latest complete 10 ms sub-slice (not rate-limited to 10 Hz).
    pub fn momentary_now(&self) -> f32 { lufs_f32(power_to_lufs(self.core.m_pow)) }
    /// Short-term loudness over the latest complete 10 ms sub-slice.
    pub fn short_term_now(&self) -> f32 { lufs_f32(power_to_lufs(self.core.s_pow)) }
    /// Integrated loudness (LUFS) as of the last rescan (1 Hz or [Self::refresh]).
    pub fn integrated(&self) -> f32 { lufs_f32(self.integrated) }
    /// Loudness range (LU) as of the last rescan; [LUFS_NONE] if no short-term value passed the gates.
    pub fn loudness_range(&self) -> f32 { lufs_f32(self.lra) }
    /// Max momentary loudness since reset (10 ms resolution; windows fully after the reset).
    pub fn momentary_max(&self) -> f32 { lufs_f32(self.m_max) }
    /// Max short-term loudness since reset (10 ms resolution; windows fully after the reset).
    pub fn short_term_max(&self) -> f32 { lufs_f32(self.s_max) }
    /// Max true-peak since reset, dBTP ([LUFS_NONE] if none).
    pub fn true_peak_max_dbtp(&self) -> f32 { to_dbtp(self.tp_max).max(LUFS_NONE) }
    /// True while the LRA is younger than 60 s of measurement (Tech 3341 sec. 2.4).
    pub fn lra_settling(&self) -> bool { self.measured_subs < LRA_SETTLE_SUBS }
    /// Number of complete 400 ms gating blocks that passed the absolute gate since reset.
    pub fn gating_blocks(&self) -> u64 { self.hist_i.total_n }
}

/// Offline batch loudness metrics (bit-identical to [LoudnessMeter] + flushed [StereoTruePeak]).
#[derive(Clone, Copy, Debug)]
pub struct OfflineLoudness {
    pub integrated: f32,
    pub loudness_range: f32,
    pub momentary_max: f32,
    pub short_term_max: f32,
    /// Linear true-peak (max over both channels, flushed with 12 zeros).
    pub true_peak_lin: f32,
}

/// Streaming offline integrated loudness scanner (same lean path as [integrated_lufs_offline]:
/// no true-peak FIR, no LRA histogram, no 1 Hz rescans).
pub struct IntegratedScanner {
    core: KCore,
    hist_i: Hist,
    run_subs: u64,
}

impl IntegratedScanner {
    pub fn new() -> Self { Self { core: KCore::new(), hist_i: Hist::new(), run_subs: 0 } }
    pub fn push(&mut self, l: &[f32], r: &[f32]) {
        let ms = MOMENTARY_SUBS as u64;
        let hop = SUBS_PER_SLICE as u64;
        let run_subs = &mut self.run_subs;
        let hist_i = &mut self.hist_i;
        self.core.process_batch(l, r, false, false, |c| {
            *run_subs += 1;
            if *run_subs >= ms && (*run_subs - ms).is_multiple_of(hop) { hist_i.add(c.m_pow); }
        });
    }
    pub fn finish(self) -> f32 { lufs_f32(self.hist_i.integrated().unwrap_or(f64::NEG_INFINITY)) }
}

impl Default for IntegratedScanner {
    fn default() -> Self { Self::new() }
}

/// Integrated loudness (LUFS, [LUFS_NONE] if below the -70 LUFS gate) computed offline without
/// true-peak FIR, short-term LRA histogram, or periodic 1 Hz rescans. Bit-identical to
/// [LoudnessMeter::integrated].
pub fn integrated_lufs_offline(l: &[f32], r: &[f32], mono: bool) -> f32 {
    let mut core = KCore::new();
    let mut hist_i = Hist::new();
    let mut run_subs = 0u64;
    let ms = MOMENTARY_SUBS as u64;
    let hop = SUBS_PER_SLICE as u64;
    core.process_batch(l, r, mono, false, |c| {
        run_subs += 1;
        if run_subs >= ms && (run_subs - ms).is_multiple_of(hop) { hist_i.add(c.m_pow); }
    });
    lufs_f32(hist_i.integrated().unwrap_or(f64::NEG_INFINITY))
}

/// Full offline loudness and flushed true-peak measurement (no 1 Hz histogram rescans, single
/// true-peak pass with block-peak skipping, and single-channel fast path when `mono`).
pub fn measure_offline(l: &[f32], r: &[f32], mono: bool) -> OfflineLoudness {
    let mut core = KCore::new();
    let mut hist_i = Hist::new();
    let mut hist_s = Hist::new();
    let mut run_subs = 0u64;
    let (mut m_max, mut s_max) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    let (ms, ss, hop) = (MOMENTARY_SUBS as u64, SHORT_TERM_SUBS as u64, SUBS_PER_SLICE as u64);
    core.process_batch(l, r, mono, true, |c| {
        run_subs += 1;
        if run_subs >= ms {
            let ml = power_to_lufs(c.m_pow);
            if ml > m_max { m_max = ml; }
            if (run_subs - ms).is_multiple_of(hop) { hist_i.add(c.m_pow); }
        }
        if run_subs >= ss {
            let sl = power_to_lufs(c.s_pow);
            if sl > s_max { s_max = sl; }
            if (run_subs - ss).is_multiple_of(hop) { hist_s.add(c.s_pow); }
        }
    });
    let n = l.len().min(r.len());
    let zeros = [0.0f32; TP_TAPS_PER_PHASE];
    let tp = if mono {
        let mut t = TruePeakInterpolator::new();
        let m = t.block_max_above(&l[..n], 0.0);
        t.block_max_above(&zeros, m)
    } else {
        let mut t = StereoTruePeak::new();
        let m = t.block_max_above(&l[..n], &r[..n], 0.0);
        t.block_max_above(&zeros, &zeros, m)
    };
    OfflineLoudness {
        integrated: lufs_f32(hist_i.integrated().unwrap_or(f64::NEG_INFINITY)),
        loudness_range: lufs_f32(hist_s.lra().unwrap_or(f64::NEG_INFINITY)),
        momentary_max: lufs_f32(m_max),
        short_term_max: lufs_f32(s_max),
        true_peak_lin: tp,
    }
}

// =====================================================================================
// TruePeakLimiter
// =====================================================================================

/// Stereo-linked lookahead true-peak limiter. See the module docs.
pub struct TruePeakLimiter {
    det: StereoTruePeak,
    dq_val: [f32; LIM_HOLD_LEN],
    dq_idx: [u64; LIM_HOLD_LEN],
    dq_head: usize,
    dq_len: usize,
    t: u64,
    /// Release envelope (f64: an f32 one-pole stalls ~3e-5 below unity at slow releases).
    env: f64,
    rel_coef: f64,
    avg: [f32; LIM_AVG_LEN],
    avg_pos: usize,
    avg_sum: f64,
    avg_nonunity: u32,
    dl: [[f32; LIM_LATENCY]; 2],
    dl_pos: usize,
    ceiling_db: f32,
    ceil_det: f32,
    release_ms: f32,
    auto_release: bool,
    auto_gr_db: f32,
    block_min_gain: f32,
    last_gr_db: f32,
    /// AUTO-release period: frames since the average last advanced, and their lowest gain.
    period_frames: usize,
    period_min_gain: f32,
}

impl Default for TruePeakLimiter {
    fn default() -> Self { Self::new() }
}

impl TruePeakLimiter {
    pub fn new() -> Self {
        let mut s = Self {
            det: StereoTruePeak::new(),
            dq_val: [1.0; LIM_HOLD_LEN],
            dq_idx: [0; LIM_HOLD_LEN],
            dq_head: 0,
            dq_len: 0,
            t: 0,
            env: 1.0,
            rel_coef: 0.0,
            avg: [1.0; LIM_AVG_LEN],
            avg_pos: 0,
            avg_sum: LIM_AVG_LEN as f64,
            avg_nonunity: 0,
            dl: [[0.0; LIM_LATENCY]; 2],
            dl_pos: 0,
            ceiling_db: -1.0,
            ceil_det: 0.0,
            release_ms: 100.0,
            auto_release: true,
            auto_gr_db: 0.0,
            block_min_gain: 1.0,
            last_gr_db: 0.0,
            period_frames: 0,
            period_min_gain: 1.0,
        };
        s.set_ceiling_dbtp(-1.0);
        s.update_release();
        s
    }

    /// Audio delay in samples (constant while engaged).
    pub const fn latency(&self) -> usize { LIM_LATENCY }

    /// Clear all state (delay line to silence, gain to unity). Keeps the settings.
    pub fn reset(&mut self) {
        self.det.reset();
        self.dq_head = 0;
        self.dq_len = 0;
        self.t = 0;
        self.env = 1.0;
        self.avg = [1.0; LIM_AVG_LEN];
        self.avg_pos = 0;
        self.avg_sum = LIM_AVG_LEN as f64;
        self.avg_nonunity = 0;
        self.dl = [[0.0; LIM_LATENCY]; 2];
        self.dl_pos = 0;
        self.auto_gr_db = 0.0;
        self.block_min_gain = 1.0;
        self.last_gr_db = 0.0;
        self.period_frames = 0;
        self.period_min_gain = 1.0;
        self.update_release();
    }

    /// Ceiling in dBTP, clamped to -6..-1.
    pub fn set_ceiling_dbtp(&mut self, db: f32) {
        let db = if db.is_finite() { db.clamp(LIM_CEILING_MIN_DBTP, LIM_CEILING_MAX_DBTP) } else { LIM_CEILING_MAX_DBTP };
        self.ceiling_db = db;
        self.ceil_det = db_to_lin(db - LIM_MARGIN_DB);
    }
    pub fn ceiling_dbtp(&self) -> f32 { self.ceiling_db }

    /// Release time (20..500 ms) and AUTO mode.
    pub fn set_release(&mut self, ms: f32, auto: bool) {
        self.release_ms = if ms.is_finite() { ms.clamp(LIM_RELEASE_MIN_MS, LIM_RELEASE_MAX_MS) } else { 100.0 };
        self.auto_release = auto;
        self.update_release();
    }

    fn update_release(&mut self) {
        let tau = if self.auto_release {
            let k = (self.auto_gr_db / LIM_AUTO_GR_FULL_DB).clamp(0.0, 1.0);
            LIM_AUTO_FAST_S + (LIM_AUTO_SLOW_S - LIM_AUTO_FAST_S) * k
        } else {
            self.release_ms * 0.001
        };
        self.rel_coef = 1.0 - (-1.0 / (tau as f64 * FS as f64)).exp();
    }

    /// Max gain reduction (dB, positive) during the last processed block.
    pub fn last_gr_db(&self) -> f32 { self.last_gr_db }
    /// Current release time constant in ms (shows the AUTO value).
    pub fn release_time_ms(&self) -> f32 { (1000.0 / (-(1.0 - self.rel_coef).ln() * FS as f64)) as f32 }

    #[inline]
    fn begin_block(&mut self) { self.block_min_gain = 1.0; }

    fn end_block(&mut self, frames: usize) {
        let gr_of = |g: f32| if g < 1.0 { -20.0 * g.max(1.0e-6).log10() } else { 0.0 };
        self.last_gr_db = gr_of(self.block_min_gain);
        // The AUTO average advances per BLOCK_FRAMES frames, not per call (module docs): with
        // whole 480-frame calls this is exactly the per-block update.
        self.period_frames += frames;
        self.period_min_gain = self.period_min_gain.min(self.block_min_gain);
        if self.period_frames < BLOCK_FRAMES { return; }
        let (pf, gr) = (self.period_frames, gr_of(self.period_min_gain));
        self.period_frames = 0;
        self.period_min_gain = 1.0;
        if self.auto_release {
            let a = (pf as f32 / (LIM_AUTO_AVG_S * FS as f32)).min(1.0);
            self.auto_gr_db += (gr - self.auto_gr_db) * a;
            if self.auto_gr_db < 1.0e-6 { self.auto_gr_db = 0.0; }
            self.update_release();
        }
    }

    /// Sliding minimum over the last LIM_HOLD_LEN gains (monotonic deque on fixed arrays).
    #[inline]
    fn hold_min(&mut self, g: f32) -> f32 {
        const CAP: usize = LIM_HOLD_LEN;
        let t = self.t;
        self.t += 1;
        // expire: window = [t - CAP + 1, t]
        while self.dq_len > 0 && self.dq_idx[self.dq_head] + CAP as u64 <= t {
            self.dq_head = if self.dq_head + 1 == CAP { 0 } else { self.dq_head + 1 };
            self.dq_len -= 1;
        }
        // pop back while >= g
        while self.dq_len > 0 {
            let mut back = self.dq_head + self.dq_len - 1;
            if back >= CAP { back -= CAP; }
            if self.dq_val[back] >= g { self.dq_len -= 1; } else { break; }
        }
        let mut slot = self.dq_head + self.dq_len;
        if slot >= CAP { slot -= CAP; }
        self.dq_val[slot] = g;
        self.dq_idx[slot] = t;
        self.dq_len += 1;
        self.dq_val[self.dq_head]
    }

    /// One stereo sample in, one (delayed by [LIM_LATENCY]) out.
    #[inline]
    fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        let (l, r) = (sane(l), sane(r));
        let tp = self.det.push(l, r);
        let g = if tp > self.ceil_det { self.ceil_det / tp } else { 1.0 };
        let mn = self.hold_min(g) as f64;
        self.env = if mn <= self.env {
            mn
        } else {
            let e = self.env + (mn - self.env) * self.rel_coef;
            if mn - e <= LIM_SNAP { mn } else { e }
        };
        let env = self.env as f32;
        let old = self.avg[self.avg_pos];
        self.avg[self.avg_pos] = env;
        self.avg_pos += 1;
        if self.avg_pos == LIM_AVG_LEN { self.avg_pos = 0; }
        if old != 1.0 { self.avg_nonunity -= 1; }
        if env != 1.0 { self.avg_nonunity += 1; }
        let gain = if self.avg_nonunity == 0 {
            self.avg_sum = LIM_AVG_LEN as f64;
            1.0
        } else {
            self.avg_sum += env as f64 - old as f64;
            ((self.avg_sum / LIM_AVG_LEN as f64) as f32).min(1.0)
        };
        let dl = self.dl[0][self.dl_pos];
        let dr = self.dl[1][self.dl_pos];
        self.dl[0][self.dl_pos] = l;
        self.dl[1][self.dl_pos] = r;
        self.dl_pos += 1;
        if self.dl_pos == LIM_LATENCY { self.dl_pos = 0; }
        if gain == 1.0 {
            (dl, dr)
        } else {
            if gain < self.block_min_gain { self.block_min_gain = gain; }
            (dl * gain, dr * gain)
        }
    }

    /// Limit a block in place (output delayed by [Self::latency]).
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        self.begin_block();
        let n = l.len().min(r.len());
        if n > 0
            && self.env == 1.0
            && self.avg_nonunity == 0
            && (self.dq_len == 0 || self.dq_val[self.dq_head] == 1.0)
        {
            // Quiet-block fast path: when every sample in the 11-sample FIR history and this block
            // is finite and <= ceil_det / TP_MAX_GAIN, no true-peak estimate can exceed ceil_det,
            // so gain stays at 1.0 for the whole block (bit-exact to running tick() per sample).
            let lim = self.ceil_det / TP_MAX_GAIN;
            if self.det.l.hist_peak() <= lim
                && self.det.r.hist_peak() <= lim
                && l[..n].iter().all(|&v| v.abs() <= lim)
                && r[..n].iter().all(|&v| v.abs() <= lim)
            {
                self.det.l.skip_slice(&l[..n]);
                self.det.r.skip_slice(&r[..n]);
                self.t += n as u64;
                self.dq_head = 0;
                self.dq_len = 1;
                self.dq_val[0] = 1.0;
                self.dq_idx[0] = self.t - 1;
                self.avg_pos = (self.avg_pos + n) % LIM_AVG_LEN;
                let mut p = self.dl_pos;
                for i in 0..n {
                    let (x, y) = (l[i], r[i]);
                    l[i] = self.dl[0][p];
                    r[i] = self.dl[1][p];
                    self.dl[0][p] = x;
                    self.dl[1][p] = y;
                    p += 1;
                    if p == LIM_LATENCY { p = 0; }
                }
                self.dl_pos = p;
                self.end_block(n);
                return;
            }
        }
        for (a, b) in l[..n].iter_mut().zip(r[..n].iter_mut()) {
            let (x, y) = self.tick(*a, *b);
            *a = x;
            *b = y;
        }
        self.end_block(n);
    }
}

// =====================================================================================
// AutoRide
// =====================================================================================

/// Slow loudness rider (open loop on its own input measurement). See the module docs.
pub struct AutoRide {
    core: KCore,
    /// Per sub-slice (aligned with `core.ring`): did the momentary pass the activity gate?
    active: [bool; SHORT_TERM_SUBS],
    samples: u32,
    target: f32,
    max_boost: f32,
    max_cut: f32,
    speed: f32,
    gain_db: f32,
    /// Per-sample linear gain ramp (f64: an f32 accumulator drifts ~3e-4 over 4800 steps).
    cur: f64,
    target_lin: f64,
    step: f64,
    ramp_left: u32,
    chasing: bool,
    frozen: bool,
    gated_s: f64,
}

impl Default for AutoRide {
    fn default() -> Self { Self::new() }
}

impl AutoRide {
    pub fn new() -> Self {
        Self {
            core: KCore::new(),
            active: [false; SHORT_TERM_SUBS],
            samples: 0,
            target: -14.0,
            max_boost: 6.0,
            max_cut: -12.0,
            speed: 0.5,
            gain_db: 0.0,
            cur: 1.0,
            target_lin: 1.0,
            step: 0.0,
            ramp_left: 0,
            chasing: false,
            frozen: true,
            gated_s: f64::NEG_INFINITY,
        }
    }

    /// Target (LUFS), max boost (dB, >= 0), max cut (dB, <= 0), speed (dB/s, > 0).
    pub fn set_config(&mut self, target_lufs: f32, max_boost_db: f32, max_cut_db: f32, speed_db_s: f32) {
        let f = |v: f32, d: f32| if v.is_finite() { v } else { d };
        self.target = f(target_lufs, -14.0);
        self.max_boost = f(max_boost_db, 6.0).max(0.0);
        self.max_cut = f(max_cut_db, -12.0).min(0.0);
        self.speed = f(speed_db_s, 0.5).max(0.01);
        let g = self.gain_db.clamp(self.max_cut, self.max_boost);
        if g != self.gain_db {
            self.gain_db = g;
            self.start_ramp();
        }
    }

    /// Jump to 0 dB (no ramp; [LoudnessMaster] calls it while faded out).
    pub fn reset_gain(&mut self) {
        self.gain_db = 0.0;
        self.cur = 1.0;
        self.target_lin = 1.0;
        self.ramp_left = 0;
        self.chasing = false;
    }

    /// Current ride gain target in dB (the per-sample gain ramps toward it within 100 ms).
    pub fn gain_db(&self) -> f32 { self.gain_db }
    /// True when the last decision was frozen by the silence gates.
    pub fn is_frozen(&self) -> bool { self.frozen }
    /// The rider's own input short-term loudness (LUFS).
    pub fn input_short_term(&self) -> f32 { lufs_f32(power_to_lufs(self.core.s_pow)) }
    /// The rider's own input momentary loudness (LUFS).
    pub fn input_momentary(&self) -> f32 { lufs_f32(power_to_lufs(self.core.m_pow)) }
    /// The activity-gated short-term loudness the rider steers by (LUFS), as of the last 100 ms
    /// decision; [LUFS_NONE] while there is less than 1 s of active audio in the 3 s window.
    pub fn input_short_term_gated(&self) -> f32 { lufs_f32(self.gated_s) }

    fn start_ramp(&mut self) {
        self.target_lin = if self.gain_db == 0.0 { 1.0 } else { db_to_lin(self.gain_db) as f64 };
        if self.target_lin != self.cur {
            self.step = (self.target_lin - self.cur) / RIDE_TICK_SAMPLES as f64;
            self.ramp_left = RIDE_TICK_SAMPLES;
        }
    }

    /// Mean power of the active sub-slices of the last 3 s (None if < RIDE_MIN_ACTIVE_SUBS).
    fn gated_short_term(&self) -> Option<f64> {
        let (mut e, mut n) = (0.0f64, 0usize);
        for (p, a) in self.core.ring.iter().zip(self.active.iter()) {
            if *a {
                e += *p;
                n += 1;
            }
        }
        if n >= RIDE_MIN_ACTIVE_SUBS { Some(power_to_lufs(e / n as f64)) } else { None }
    }

    fn decide(&mut self) {
        self.gated_s = self.gated_short_term().unwrap_or(f64::NEG_INFINITY);
        let s = self.gated_s as f32;
        let mo = power_to_lufs(self.core.m_pow) as f32;
        let gate_s = (self.target - 20.0).max(-50.0);
        if !(s > gate_s && mo > self.target - 15.0) {
            self.frozen = true;
            return;
        }
        self.frozen = false;
        let err = self.target - (s + self.gain_db);
        if !self.chasing && err.abs() > RIDE_DEADBAND_LU { self.chasing = true; }
        if self.chasing {
            let max_step = self.speed * (RIDE_TICK_SAMPLES as f32 / FS as f32);
            let old = self.gain_db;
            let new = (old + err.clamp(-max_step, max_step)).clamp(self.max_cut, self.max_boost);
            self.gain_db = new;
            if (err - (new - old)).abs() <= RIDE_SETTLE_LU || new == old { self.chasing = false; }
            self.start_ramp();
        }
    }

    /// Measure one input sample and return the gain to apply to it. `active == false` measures
    /// only (no decisions; gain held).
    #[inline]
    fn tick(&mut self, l: f32, r: f32, active: bool) -> f32 {
        if self.core.push(l, r) {
            let last = if self.core.pos == 0 { SHORT_TERM_SUBS - 1 } else { self.core.pos - 1 };
            self.active[last] = power_to_lufs(self.core.m_pow) as f32 > self.target - 15.0;
            self.samples += SUB_FRAMES as u32;
            if self.samples >= RIDE_TICK_SAMPLES {
                self.samples = 0;
                if active { self.decide(); }
            }
        }
        if self.ramp_left > 0 {
            self.ramp_left -= 1;
            self.cur = if self.ramp_left == 0 { self.target_lin } else { self.cur + self.step };
        }
        self.cur as f32
    }

    /// Measure and apply the ride gain in place (stand-alone use).
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        let n = l.len().min(r.len());
        for (a, b) in l[..n].iter_mut().zip(r[..n].iter_mut()) {
            let g = self.tick(*a, *b, true);
            if g != 1.0 {
                *a = sane(*a) * g;
                *b = sane(*b) * g;
            }
        }
    }
}

// =====================================================================================
// LoudnessMaster
// =====================================================================================

/// Stream-bus loudness master: AutoRide -> TruePeakLimiter with click-free engage switching.
pub struct LoudnessMaster {
    params: Arc<ParamBank>,
    meters: Option<Arc<MeterBank>>,
    gen: u32,
    ride: AutoRide,
    lim: TruePeakLimiter,
    req_ride: bool,
    req_lim: bool,
    act_ride: bool,
    act_lim: bool,
    lim_running: bool,
    /// Fade position 0..=SWITCH_FADE_FRAMES (gain = pos / SWITCH_FADE_FRAMES).
    fade: u32,
    /// Samples to stay muted after a switch before fading in (see `process`).
    hold: u32,
    /// Offline renderer: AutoRide is never engaged, so skip keeping its K-weighting warm.
    skip_idle_ride: bool,
}

impl LoudnessMaster {
    /// `params` must be built from [LOUDNESS_PARAMS]; `meters` (optional) from [LOUDNESS_METERS]
    /// (may be the same bank the [LoudnessMeter] writes). Starts directly in the configured state
    /// (no fade), e.g. for a restored session. Call off the audio thread.
    pub fn new(params: Arc<ParamBank>, meters: Option<Arc<MeterBank>>) -> Self {
        let mut s = Self {
            params,
            meters: meters.filter(|b| bank_ok(b)),
            gen: 0,
            ride: AutoRide::new(),
            lim: TruePeakLimiter::new(),
            req_ride: false,
            req_lim: false,
            act_ride: false,
            act_lim: false,
            lim_running: false,
            fade: SWITCH_FADE_FRAMES,
            hold: 0,
            skip_idle_ride: false,
        };
        s.sync_params();
        s.act_ride = s.req_ride;
        s.act_lim = s.req_lim;
        s.lim_running = s.act_lim;
        s.publish();
        s
    }

    pub fn params(&self) -> &Arc<ParamBank> { &self.params }
    pub fn ride(&self) -> &AutoRide { &self.ride }
    pub fn limiter(&self) -> &TruePeakLimiter { &self.lim }
    /// Current processing latency in samples: [LIM_LATENCY] while the limiter is engaged, else 0.
    /// Changes only at the silent midpoint of an engage / disengage fade.
    pub fn latency(&self) -> usize { if self.act_lim { LIM_LATENCY } else { 0 } }
    /// True while an engage / disengage fade is in progress (or pending).
    pub fn is_switching(&self) -> bool {
        self.req_ride != self.act_ride || self.req_lim != self.act_lim || self.fade < SWITCH_FADE_FRAMES || self.hold > 0
    }
    /// Engaged state (after any fade completes): (ride, limiter).
    pub fn engaged(&self) -> (bool, bool) { (self.act_ride, self.act_lim) }

    fn sync_params(&mut self) {
        let g = self.params.generation();
        if g == self.gen { return; }
        self.gen = g;
        let pb = &self.params;
        self.lim.set_ceiling_dbtp(pb.get(p::LIM_CEILING));
        self.lim.set_release(pb.get(p::LIM_RELEASE), pb.get(p::LIM_AUTO_REL) >= 0.5);
        self.ride.set_config(pb.get(p::RIDE_TARGET), pb.get(p::RIDE_MAX_BOOST), pb.get(p::RIDE_MAX_CUT), pb.get(p::RIDE_SPEED));
        self.req_lim = pb.get(p::LIM_ON) >= 0.5;
        self.req_ride = pb.get(p::RIDE_ON) >= 0.5;
    }

    /// Offline mode: skip keeping [AutoRide]'s short-term K-weighting warm while AutoRide is off.
    pub(crate) fn set_offline(&mut self) { self.skip_idle_ride = true; }

    /// Process the Stream bus in place (planar stereo, any length; unequal lengths use the shorter).
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        self.sync_params();
        let n = l.len().min(r.len());
        let (l, r) = (&mut l[..n], &mut r[..n]);
        if !self.act_ride && !self.act_lim && !self.lim_running && !self.is_switching() {
            if self.skip_idle_ride { return; }
            // Fully bypassed: measure only (keeps the ride's S warm); the buffer is never written.
            for (&a, &b) in l.iter().zip(r.iter()) { self.ride.tick(a, b, false); }
            self.publish();
            return;
        }
        if self.skip_idle_ride && !self.act_ride && !self.req_ride && self.act_lim && self.lim_running && !self.is_switching() {
            // Steady limiter-only offline render: bypass AutoRide and per-sample switching checks.
            self.lim.process(l, r);
            self.publish();
            return;
        }
        self.lim.begin_block();
        for (a, b) in l.iter_mut().zip(r.iter_mut()) {
            if self.req_ride != self.act_ride || self.req_lim != self.act_lim {
                if self.req_lim && !self.lim_running {
                    // Warm the limiter during the fade-out (240 samples > 96 latency).
                    self.lim.reset();
                    self.lim_running = true;
                }
                if self.fade > 0 { self.fade -= 1; }
                if self.fade == 0 {
                    let ride_changed = self.req_ride != self.act_ride;
                    if ride_changed {
                        self.ride.reset_gain();
                        self.act_ride = self.req_ride;
                    }
                    self.act_lim = self.req_lim;
                    // The ride gain changes at the limiter INPUT; with the limiter in the output
                    // path the old gain is still in its delay line: stay muted until it has
                    // flushed, or the step would surface LIM_LATENCY samples into the fade-in.
                    self.hold = if ride_changed && self.act_lim { LIM_LATENCY as u32 } else { 0 };
                }
            } else if self.hold > 0 {
                self.hold -= 1;
            } else if self.fade < SWITCH_FADE_FRAMES {
                self.fade += 1;
            }
            let (mut x, mut y) = (*a, *b);
            let g = self.ride.tick(x, y, self.act_ride);
            if self.act_ride && g != 1.0 {
                x = sane(x) * g;
                y = sane(y) * g;
            }
            if self.lim_running {
                let (lx, ly) = self.lim.tick(x, y);
                if self.act_lim {
                    x = lx;
                    y = ly;
                }
            }
            if self.fade < SWITCH_FADE_FRAMES {
                let f = self.fade as f32 / SWITCH_FADE_FRAMES as f32;
                x = sane(x) * f;
                y = sane(y) * f;
            }
            *a = x;
            *b = y;
        }
        self.lim.end_block(n);
        if self.lim_running && !self.act_lim && !self.req_lim { self.lim_running = false; }
        self.publish();
    }

    fn publish(&self) {
        if let Some(mb) = &self.meters {
            mb.store(m::GR_LIM, if self.act_lim { self.lim.last_gr_db() } else { 0.0 });
            mb.store(m::DB_RIDE, if self.act_ride { self.ride.gain_db() } else { 0.0 });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loud_consts() {
        assert_eq!(LIM_LATENCY, 96);
        assert_eq!(SUB_FRAMES, 480);
        assert_eq!(SWITCH_FADE_FRAMES, 240);
        assert_eq!(LOUDNESS_PARAMS.len(), p::COUNT);
        let ids: Vec<&str> = LOUDNESS_PARAMS.iter().map(|s| s.id).collect();
        for (i, a) in ids.iter().enumerate() { assert!(!ids[i + 1..].contains(a), "dup id {a}"); }
    }

    /// Reference LRA: the Tech 3342 MATLAB function, verbatim semantics.
    fn matlab_lra(st: &[f64]) -> f64 {
        let abs: Vec<f64> = st.iter().copied().filter(|&v| v >= -70.0).collect();
        let n = abs.len() as f64;
        let pw: f64 = abs.iter().map(|v| 10f64.powf(v / 10.0)).sum::<f64>() / n;
        let integ = 10.0 * pw.log10();
        let mut rel: Vec<f64> = abs.into_iter().filter(|&v| v >= integ - 20.0).collect();
        rel.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let n = rel.len();
        let lo = rel[((n - 1) as f64 * 0.10 + 1.0).round() as usize - 1];
        let hi = rel[((n - 1) as f64 * 0.95 + 1.0).round() as usize - 1];
        hi - lo
    }

    #[test]
    fn loud_hist_lra_matches_matlab_reference() {
        let mut seed = 12345u64;
        let mut rnd = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        for trial in 0..5 {
            let mut h = Hist::new();
            let mut vals = Vec::new();
            for _ in 0..(500 + trial * 700) {
                let l = -60.0 + 50.0 * rnd() * rnd() + 5.0 * rnd();
                vals.push(l);
                h.add(10f64.powf((l - LUFS_OFFSET) / 10.0));
            }
            let a = h.lra().unwrap();
            let b = matlab_lra(&vals);
            assert!((a - b).abs() < 0.03, "trial {trial}: {a} vs {b}");
        }
    }

    /// Programme that limits hard, then lightly, then not at all, in a loop (AUTO release moves).
    fn lim_programme(n: usize) -> (Vec<f32>, Vec<f32>) {
        let l: Vec<f32> = (0..n).map(|i| (i as f32 * 0.013).sin() * if i % 9000 < 3000 { 1.4 } else { 0.4 }).collect();
        let r: Vec<f32> = (0..n).map(|i| (i as f32 * 0.021).sin() * if i % 7000 < 2000 { 1.2 } else { 0.3 }).collect();
        (l, r)
    }

    /// Live path unchanged: with whole BLOCK_FRAMES calls the AUTO average advances once per call
    /// with that call's max GR, exactly the pre-period formula (bit-compared every block).
    #[test]
    fn loud_auto_release_whole_blocks_is_the_per_block_formula() {
        let (mut l, mut r) = lim_programme(96_000);
        let mut lim = TruePeakLimiter::new();
        let mut model = 0.0f32;
        let mut moved = 0;
        for (bl, br) in l.chunks_mut(BLOCK_FRAMES).zip(r.chunks_mut(BLOCK_FRAMES)) {
            lim.process(bl, br);
            let gr = lim.last_gr_db();
            model += (gr - model) * (BLOCK_FRAMES as f32 / (LIM_AUTO_AVG_S * FS as f32)).min(1.0);
            if model < 1.0e-6 { model = 0.0; }
            assert_eq!(lim.auto_gr_db.to_bits(), model.to_bits());
            if model > 0.5 { moved += 1; }
        }
        assert!(moved > 10, "the programme must drive AUTO release");
    }

    /// Splitting 480-frame blocks into shorter calls (as the offline renderer does at a scheduled
    /// command) changes nothing: output bit-identical, AUTO release included.
    #[test]
    fn loud_auto_release_is_split_invariant() {
        let (l, r) = lim_programme(96_000);
        let run = |cuts: &[usize]| {
            let (mut l, mut r) = (l.clone(), r.clone());
            let mut lim = TruePeakLimiter::new();
            for (k, (bl, br)) in l.chunks_mut(BLOCK_FRAMES).zip(r.chunks_mut(BLOCK_FRAMES)).enumerate() {
                let c = cuts[k % cuts.len()].min(bl.len());
                let (l1, l2) = bl.split_at_mut(c);
                let (r1, r2) = br.split_at_mut(c);
                lim.process(l1, r1);
                lim.process(l2, r2);
            }
            (l, r)
        };
        let whole = run(&[0]);
        for cuts in [&[100usize, 1, 479, 240][..], &[37, 0, 480, 300, 7][..]] {
            let split = run(cuts);
            let bits = |v: &[f32]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
            assert_eq!(bits(&split.0), bits(&whole.0), "L, cuts {cuts:?}");
            assert_eq!(bits(&split.1), bits(&whole.1), "R, cuts {cuts:?}");
        }
    }

    #[test]
    fn loud_hold_min_matches_naive() {
        let mut lim = TruePeakLimiter::new();
        let mut seed = 7u64;
        let mut hist: Vec<f32> = Vec::new();
        for _ in 0..5000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let g = if (seed >> 60) < 3 { ((seed >> 20) % 1000) as f32 / 1000.0 } else { 1.0 };
            hist.push(g);
            let got = lim.hold_min(g);
            let lo = hist.len().saturating_sub(LIM_HOLD_LEN);
            let want = hist[lo..].iter().copied().fold(f32::INFINITY, f32::min);
            assert_eq!(got, want);
        }
    }

    #[test]
    fn loud_offline_and_quiet_limiter_match_reference_bit_for_bit() {
        let n = 4 * FS;
        let l: Vec<f32> = (0..n).map(|i| {
            let t = i as f32 / FS as f32;
            let amp = if i < FS { 0.05 } else if i < 2 * FS { 0.85 } else if i < 3 * FS { 0.08 } else { 0.4 };
            amp * (2.0 * std::f32::consts::PI * 330.0 * t).sin()
        }).collect();
        let r: Vec<f32> = (0..n).map(|i| {
            let t = i as f32 / FS as f32;
            let amp = if i < FS { 0.04 } else if i < 2 * FS { 0.75 } else if i < 3 * FS { 0.06 } else { 0.35 };
            amp * (2.0 * std::f32::consts::PI * 510.0 * t + 0.4).sin()
        }).collect();

        // Offline measurement matches LoudnessMeter + StereoTruePeak bit-for-bit (stereo and mono).
        for (mono, sr) in [(false, &r[..]), (true, &l[..])] {
            let mut m = LoudnessMeter::new(None);
            for (bl, br) in l.chunks(4800).zip(sr.chunks(4800)) { m.process(bl, br); }
            m.refresh();
            let mut tp = StereoTruePeak::new();
            let mut want_tp = 0.0f32;
            for (&a, &b) in l.iter().zip(sr) { want_tp = want_tp.max(tp.push(a, b)); }
            for _ in 0..TP_TAPS_PER_PHASE { want_tp = want_tp.max(tp.push(0.0, 0.0)); }

            let got = measure_offline(&l, sr, mono);
            assert_eq!(got.integrated.to_bits(), m.integrated().to_bits(), "mono={mono}");
            assert_eq!(got.loudness_range.to_bits(), m.loudness_range().to_bits(), "mono={mono}");
            assert_eq!(got.momentary_max.to_bits(), m.momentary_max().to_bits(), "mono={mono}");
            assert_eq!(got.short_term_max.to_bits(), m.short_term_max().to_bits(), "mono={mono}");
            assert_eq!(got.true_peak_lin.to_bits(), want_tp.to_bits(), "mono={mono}");
            assert_eq!(integrated_lufs_offline(&l, sr, mono).to_bits(), m.integrated().to_bits(), "mono={mono}");
        }

        // TruePeakLimiter::process quiet-block fast path matches per-sample tick() bit-for-bit.
        let (mut fl, mut fr) = (l.clone(), r.clone());
        let (mut nl, mut nr) = (l.clone(), r.clone());
        let (mut fast, mut naive) = (TruePeakLimiter::new(), TruePeakLimiter::new());
        for (bl, br) in fl.chunks_mut(BLOCK_FRAMES).zip(fr.chunks_mut(BLOCK_FRAMES)) {
            fast.process(bl, br);
        }
        for (bl, br) in nl.chunks_mut(BLOCK_FRAMES).zip(nr.chunks_mut(BLOCK_FRAMES)) {
            naive.begin_block();
            for (a, b) in bl.iter_mut().zip(br.iter_mut()) {
                (*a, *b) = naive.tick(*a, *b);
            }
            naive.end_block(bl.len());
        }
        assert!(fl.iter().zip(&nl).all(|(a, b)| a.to_bits() == b.to_bits()));
        assert!(fr.iter().zip(&nr).all(|(a, b)| a.to_bits() == b.to_bits()));
    }
}
