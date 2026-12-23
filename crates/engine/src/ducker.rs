//! Mid-side voice-band DUCKER (engine-level, keyed by the summed mic submix).
//!
//! Carves room for the voice in "the bed" (everything that is not a mic): only the MID (L+R)
//! component of the bed is reduced, and only in the voice band [BAND_LO, BAND_HI]. SIDE, lows and
//! air pass untouched, so the bed keeps its width and energy. Key channels are never ducked (the
//! routing layer hands us the key read-only).
//!
//! # Signal flow
//! ```text
//!   key L/R -> (L+R)/2 -> HP 120 Hz -> LP 5 kHz -> mean-square (8 ms) -> level dBFS (sine-cal)
//!           -> soft curve THRESHOLD..THRESHOLD+RANGE -> target reduction (0..DEPTH dB)
//!           -> attack (one-pole, dB) / HOLD / RELEASE (linear dB ramp) -> r (dB, per sample)
//!   bed L/R -> M=(L+R)/2, S=(L-R)/2
//!           -> M' = HighShelf(BAND_LO, -r dB) -> HighShelf(BAND_HI, +r dB)
//!           -> L = M'+S, R = M'-S
//! ```
//!
//! # Why a shelf pair and not `M - (1-g)*BP(M)` with a static band-pass
//! The brief proposed the subtractive form with a static band-pass. Measured (digital, 48 kHz,
//! band 150 Hz..5 kHz; worst in-band error over 500 Hz-2 kHz vs DEPTH / worst change below 50 Hz
//! and above 12 kHz / worst overshoot past DEPTH):
//!
//! | design                                   | DEPTH 9 dB          | DEPTH 24 dB          |
//! |------------------------------------------|---------------------|----------------------|
//! | RBJ constant-peak BPF (one wide bell)    | 2.3 / 0.4 / 0       | 14 / 0.4 / 0         |
//! | HP2(lo) -> LP2(hi) cascade (+1 dB humps)  | 3.2 / 0.5 / 0       | 17 / 0.8 / 0         |
//! | complementary 1 - BW4LP(lo) - BW4HP(hi)  | 0.2 / 0.8 / **-12** | 1.6 / 0.2 / 0        |
//! | complementary, LR4 crossovers            | 0.15 / 1.0 / **-22**| 1.4 / 0.3 / 0        |
//! | **shelf pair, Q 0.707 (this module)**    | **0.22 / 0.13 / 0** | **1.28 / 0.76 / 0**  |
//!
//! The static forms either cannot reach DEPTH across the band (min-phase phase error makes
//! `1-(1-g)BP` shallow away from the centre) or overshoot into deep notches at the crossover
//! (|1-LP| > 1 there). The dynamic-EQ shelf pair is monotonic, within spec at every depth, and
//! keeps the other required properties: zero latency, min-phase, and exactly transparent at unity
//! (at A = 1 the SVF output mix is m0=1, m1=m2=0, i.e. `out == in`).
//!
//! The shelves are Andrew Simper's trapezoidal SVF (designed for audio-rate modulation; same
//! response as the RBJ cookbook shelf with Q = 0.707). The half-depth points sit at BAND_LO and
//! BAND_HI. Note: coefficients that depend only on parameters (`tan(pi f/fs)`, Q, timing) are
//! recomputed only when `ParamBank::generation()` changes; the gain-dependent shelf mix (A, sqrt A,
//! a1..a3, m0..m2) is re-derived PER SAMPLE from the smoothed reduction (four exp, two divides),
//! and only on samples where the reduction actually changed. That is what makes the duck
//! zipper-free; it is not a per-block coefficient switch.
//!
//! # Calibration / semantics
//! - Key level = RMS of the band-limited key mid `(L+R)/2` (a centred mono mic at X dBFS reads X),
//!   sine-calibrated (+3.01 dB, AES17): a sine with peak -12 dBFS reads -12 dBFS. 0 dBu = -18 dBFS.
//! - THRESHOLD..THRESHOLD+RANGE maps to 0..DEPTH dB through a smoothstep (soft at both ends).
//! - ATTACK = one-pole time constant (in dB). HOLD = time the reduction is held after the key
//!   falls. RELEASE = time to recover from full DEPTH to unity (linear-in-dB ramp at
//!   max(DEPTH, 3 dB)/RELEASE), so it reaches unity exactly and hands off to the bit-exact
//!   bypass without a step.
//! - ENABLED off ramps any residual duck out in ~30 ms (24 dB per 30 ms) and then bypasses.
//! - Bypass: whenever the reduction is exactly 0 for a whole block (key silent/below threshold
//!   and the envelope back at unity, or disabled), the bed is not touched at all (bit-identical).
//!   The shelf states keep running on the mid in bypass (unity coefficients) so re-engaging
//!   starts from a coherent state.
//! - Meters: `gr:mid` = current reduction dB (positive), `pk:key` = linear peak of the raw key,
//!   `led:active` = 1.0 while the reduction is >= 0.5 dB.
//!
//! Realtime: no allocation, locks or I/O in `process`; slices of any length are handled in
//! chunks of [MAX_CHUNK] frames; mismatched slice lengths use the shortest; denormals are flushed
//! and non-finite state is reset once per block, so one NaN cannot latch the ducker.
use std::sync::Arc;

use crate::params::{MeterBank, ParamBank, ParamSpec, Taper};

/// Persistence magic for [ParamBank::to_bytes] / [ParamBank::load_bytes].
pub const DUCKER_MAGIC: &[u8; 8] = b"SMXDUCK1";

const FS: f64 = 48_000.0;
/// Internal chunk size; longer slices are processed in several chunks.
pub const MAX_CHUNK: usize = 1024;
/// Shelf Q (Butterworth-like slope; measured best, see module docs).
const SHELF_Q: f64 = std::f64::consts::FRAC_1_SQRT_2;
/// Key detector band-limit: keeps rumble / plosives and hiss from triggering the duck.
const KEY_HP_HZ: f64 = 120.0;
const KEY_LP_HZ: f64 = 5_000.0;
/// Key mean-square integration time constant.
const KEY_RMS_MS: f64 = 8.0;
/// Release slope used while ENABLED is off: 24 dB per 30 ms.
const DISABLE_RAMP_DB_PER_S: f64 = 24.0 / 0.030;
/// Minimum dB span used for the release slope (so DEPTH = 0 can still release a residual duck).
const MIN_RELEASE_SPAN_DB: f32 = 3.0;
/// LED threshold for `led:active`.
const LED_ON_DB: f32 = 0.5;

/// Parameter indices into [DUCKER_PARAMS].
pub mod p {
    pub const ENABLED: usize = 0;
    pub const DEPTH: usize = 1;
    pub const THRESHOLD: usize = 2;
    pub const RANGE: usize = 3;
    pub const BAND_LO: usize = 4;
    pub const BAND_HI: usize = 5;
    pub const ATTACK: usize = 6;
    pub const HOLD: usize = 7;
    pub const RELEASE: usize = 8;
    pub const COUNT: usize = 9;
}

fn fmt_on_off(v: f32) -> String { if v >= 0.5 { "ON".into() } else { "OFF".into() } }
fn fmt_depth(v: f32) -> String { if v < 0.05 { "0.0 dB".into() } else { format!("-{v:.1} dB") } }
fn fmt_dbfs(v: f32) -> String { format!("{v:.1} dBFS ({:+.1} dBu)", v + 18.0) }
fn fmt_db(v: f32) -> String { format!("{v:.1} dB") }
fn fmt_hz(v: f32) -> String { if v >= 1000.0 { format!("{:.2} kHz", v / 1000.0) } else { format!("{v:.0} Hz") } }
fn fmt_ms(v: f32) -> String { format!("{v:.0} ms") }

/// Ducker parameters (index with [p]).
pub static DUCKER_PARAMS: [ParamSpec; p::COUNT] = [
    ParamSpec { id: "enabled", name: "DUCK", min: 0.0, max: 1.0, default: 1.0, taper: Taper::Toggle, off_at_min: false, format: fmt_on_off },
    ParamSpec { id: "depth", name: "DEPTH", min: 0.0, max: 24.0, default: 9.0, taper: Taper::Linear, off_at_min: false, format: fmt_depth },
    ParamSpec { id: "threshold", name: "THRESHOLD", min: -60.0, max: 0.0, default: -40.0, taper: Taper::Linear, off_at_min: false, format: fmt_dbfs },
    ParamSpec { id: "range", name: "RANGE", min: 1.0, max: 30.0, default: 12.0, taper: Taper::Linear, off_at_min: false, format: fmt_db },
    ParamSpec { id: "band_lo", name: "LOW", min: 80.0, max: 500.0, default: 150.0, taper: Taper::Log, off_at_min: false, format: fmt_hz },
    ParamSpec { id: "band_hi", name: "HIGH", min: 2000.0, max: 10000.0, default: 5000.0, taper: Taper::Log, off_at_min: false, format: fmt_hz },
    ParamSpec { id: "attack", name: "ATTACK", min: 1.0, max: 100.0, default: 10.0, taper: Taper::Log, off_at_min: false, format: fmt_ms },
    ParamSpec { id: "hold", name: "HOLD", min: 0.0, max: 1000.0, default: 150.0, taper: Taper::Linear, off_at_min: false, format: fmt_ms },
    ParamSpec { id: "release", name: "RELEASE", min: 50.0, max: 2000.0, default: 400.0, taper: Taper::Log, off_at_min: false, format: fmt_ms },
];

/// Meter indices into [DUCKER_METERS].
pub mod m {
    pub const GR_MID: usize = 0;
    pub const PK_KEY: usize = 1;
    pub const LED_ACTIVE: usize = 2;
}

/// Meter names (UI renders by prefix: gr:/pk:/led:).
pub static DUCKER_METERS: [&str; 3] = ["gr:mid", "pk:key", "led:active"];

/// Panel grouping.
pub static DUCKER_SECTIONS: [(&str, &[usize]); 4] = [
    ("DUCK", &[p::ENABLED, p::DEPTH]),
    ("KEY", &[p::THRESHOLD, p::RANGE]),
    ("BAND", &[p::BAND_LO, p::BAND_HI]),
    ("TIMING", &[p::ATTACK, p::HOLD, p::RELEASE]),
];

#[inline]
fn flush(v: &mut f64) {
    if !v.is_finite() || v.abs() < 1e-20 { *v = 0.0; }
}

/// Transposed direct form II biquad (f64), used for the key band-limit.
#[derive(Clone, Copy, Default)]
struct Biquad { b0: f64, b1: f64, b2: f64, a1: f64, a2: f64, z1: f64, z2: f64 }

impl Biquad {
    fn rbj(f: f64, q: f64, high: bool) -> Self {
        let w = 2.0 * std::f64::consts::PI * f / FS;
        let (s, c) = w.sin_cos();
        let al = s / (2.0 * q);
        let a0 = 1.0 + al;
        let (b0, b1) = if high { ((1.0 + c) / 2.0, -(1.0 + c)) } else { ((1.0 - c) / 2.0, 1.0 - c) };
        Self { b0: b0 / a0, b1: b1 / a0, b2: b0 / a0, a1: -2.0 * c / a0, a2: (1.0 - al) / a0, z1: 0.0, z2: 0.0 }
    }
    #[inline]
    fn tick(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
    fn sanitize(&mut self) { flush(&mut self.z1); flush(&mut self.z2); }
    fn clear(&mut self) { self.z1 = 0.0; self.z2 = 0.0; }
    #[inline]
    fn is_zero(&self) -> bool { self.z1 == 0.0 && self.z2 == 0.0 }
}

/// Mix/feedback coefficients of a Simper SVF high shelf for one gain value.
#[derive(Clone, Copy)]
struct ShelfCoef { a1: f64, a2: f64, a3: f64, m0: f64, m1: f64, m2: f64 }

impl ShelfCoef {
    /// High shelf. `t` = tan(pi f/fs), `k` = 1/Q, `a` = 10^(gain_dB/40), `sqrt_a` = sqrt(a).
    #[inline]
    fn high_shelf(t: f64, k: f64, a: f64, sqrt_a: f64) -> Self {
        let g = t * sqrt_a;
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        let a3 = g * a2;
        Self { a1, a2, a3, m0: a * a, m1: k * (1.0 - a) * a, m2: 1.0 - a * a }
    }
}

/// Simper trapezoidal SVF state (f64).
#[derive(Clone, Copy, Default)]
struct Svf { ic1: f64, ic2: f64 }

impl Svf {
    #[inline]
    fn tick(&mut self, v0: f64, c: &ShelfCoef) -> f64 {
        let v3 = v0 - self.ic2;
        let v1 = c.a1 * self.ic1 + c.a2 * v3;
        let v2 = self.ic2 + c.a2 * self.ic1 + c.a3 * v3;
        self.ic1 = 2.0 * v1 - self.ic1;
        self.ic2 = 2.0 * v2 - self.ic2;
        c.m0 * v0 + c.m1 * v1 + c.m2 * v2
    }
    fn sanitize(&mut self) {
        if !self.ic1.is_finite() || !self.ic2.is_finite() { *self = Self::default(); }
        flush(&mut self.ic1);
        flush(&mut self.ic2);
    }
}

/// Per-sample ramp length of a bus's duck amount (0 = this bus is not ducked, 1 = full
/// reduction) when its duck toggle changes: 20 ms, like the engine's routing fades.
pub const DUCK_AMT_FADE_FRAMES: usize = 960;

/// Pass 1 of the ducker: key band-limit, level detector and ballistics -> per-sample reduction
/// (dB) in `r_buf`. Runs ONCE per block whatever the number of ducked buses. Owns the parameter
/// bank, the meters and every parameter-derived coefficient (also the shelf coefficients'
/// inputs, so all buses' [DuckShelves] share one source and one generation check).
pub struct DuckDetector {
    params: Arc<ParamBank>,
    meters: Arc<MeterBank>,
    generation: u32,
    // --- derived from params (recomputed on generation change only) ---
    enabled: bool,
    depth_db: f32,
    threshold_db: f32,
    /// Conservative linear ms below which `level` is strictly below `threshold_db` (skips log10).
    thr_ms: f64,
    range_db: f32,
    t_lo: f64,
    t_hi: f64,
    k: f64,
    att_coef: f32,
    hold_samples: u32,
    rel_step_db: f32,
    disable_step_db: f32,
    rms_coef: f64,
    unity_lo: ShelfCoef,
    unity_hi: ShelfCoef,
    // --- state ---
    key_hp: Biquad,
    key_lp: Biquad,
    ms: f64,
    reduction_db: f32,
    hold_left: u32,
    /// Reduction at the start of the last detected chunk (the shelves' "was active" flag).
    r_start: f32,
    /// Frames of the last detected chunk.
    len: usize,
    /// True when `r_start == 0.0` and every entry of `r_buf[..len]` is `0.0`.
    all_zero: bool,
    /// Per-sample reduction (dB) for the current chunk.
    pub(crate) r_buf: [f32; MAX_CHUNK],
}

/// Pass 2 of the ducker for ONE bus: the mid-side shelf pair state. Apply with the shared
/// [DuckDetector]'s reduction times this bus's duck amount.
#[derive(Clone, Copy, Default)]
pub struct DuckShelves {
    shelf_lo: Svf,
    shelf_hi: Svf,
}

/// Mid-side voice-band ducker for one bed (detector + one shelf pair). See the module docs.
/// Derefs to its [DuckDetector] (meters, reduction, per-sample `r_buf`).
pub struct MsDucker {
    det: DuckDetector,
    shelves: DuckShelves,
}

// Compile-time check: the ducker can move to the engine thread.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<MsDucker>();
    assert_send::<DuckDetector>();
};

impl DuckDetector {
    /// `params` must be a bank built from [DUCKER_PARAMS]; `meters` from [DUCKER_METERS].
    pub fn new(params: Arc<ParamBank>, meters: Arc<MeterBank>) -> Self {
        let unity = ShelfCoef::high_shelf(0.0, 0.0, 1.0, 1.0);
        let mut d = Self {
            params,
            meters,
            generation: 0,
            enabled: true,
            depth_db: 0.0,
            threshold_db: 0.0,
            thr_ms: 0.0,
            range_db: 1.0,
            t_lo: 0.0,
            t_hi: 0.0,
            k: 1.0 / SHELF_Q,
            att_coef: 1.0,
            hold_samples: 0,
            rel_step_db: 1.0,
            disable_step_db: (DISABLE_RAMP_DB_PER_S / FS) as f32,
            rms_coef: 1.0 - (-1.0 / (KEY_RMS_MS * 1e-3 * FS)).exp(),
            unity_lo: unity,
            unity_hi: unity,
            key_hp: Biquad::rbj(KEY_HP_HZ, SHELF_Q, true),
            key_lp: Biquad::rbj(KEY_LP_HZ, SHELF_Q, false),
            ms: 0.0,
            reduction_db: 0.0,
            hold_left: 0,
            r_start: 0.0,
            len: 0,
            all_zero: true,
            r_buf: [0.0; MAX_CHUNK],
        };
        d.update_params();
        d
    }

    /// Clears the detector's signal state (envelope back at unity, key filters silent).
    pub fn reset(&mut self) {
        self.key_hp.clear();
        self.key_lp.clear();
        self.ms = 0.0;
        self.reduction_db = 0.0;
        self.hold_left = 0;
        self.r_start = 0.0;
        self.len = 0;
        self.all_zero = true;
    }

    /// True when the detector is completely at rest and its parameters haven't changed, so a
    /// silent key block would leave every state field and `r_buf` at zero.
    #[inline]
    pub(crate) fn is_idle(&self) -> bool {
        self.ms == 0.0
            && self.reduction_db == 0.0
            && self.hold_left == 0
            && self.key_hp.is_zero()
            && self.key_lp.is_zero()
            && self.params.generation() == self.generation
    }

    /// Fast path for a silent key block while [Self::is_idle]: leaves `r_buf[..n]` zeroed without
    /// running the key filters or per-sample `log10`.
    pub(crate) fn skip_silent_block(&mut self, n: usize, live_meters: bool) {
        let n = n.min(MAX_CHUNK);
        self.r_start = 0.0;
        self.len = n;
        if !self.all_zero {
            self.r_buf[..n].fill(0.0);
            self.all_zero = true;
        }
        if live_meters {
            self.meters.store(m::GR_MID, 0.0);
            self.meters.max(m::PK_KEY, 0.0);
            self.meters.store(m::LED_ACTIVE, 0.0);
        }
    }

    /// Current mid voice-band reduction in dB (positive). Same value as the `gr:mid` meter.
    pub fn reduction_db(&self) -> f32 { self.reduction_db }
    /// The parameter bank.
    pub fn params(&self) -> &Arc<ParamBank> { &self.params }
    /// The meter bank.
    pub fn meters(&self) -> &Arc<MeterBank> { &self.meters }

    fn update_params(&mut self) {
        let pb = &self.params;
        self.generation = pb.generation();
        let get = |i: usize| -> f32 {
            let s = &DUCKER_PARAMS[i];
            let v = pb.get(i);
            if v.is_finite() { v.clamp(s.min, s.max) } else { s.default }
        };
        self.enabled = get(p::ENABLED) >= 0.5;
        self.depth_db = get(p::DEPTH);
        self.threshold_db = get(p::THRESHOLD);
        // 0.01 dB margin absorbs f64->f32 rounding so ms < thr_ms guarantees level < threshold_db.
        self.thr_ms = 0.5 * (10f64.powf((self.threshold_db as f64 - 0.01) / 10.0) - 1e-30).max(0.0);
        self.range_db = get(p::RANGE).max(0.1);
        let lo = get(p::BAND_LO) as f64;
        let hi = (get(p::BAND_HI) as f64).max(lo * 2.0).min(0.45 * FS);
        let pi = std::f64::consts::PI;
        self.t_lo = (pi * lo / FS).tan();
        self.t_hi = (pi * hi / FS).tan();
        self.k = 1.0 / SHELF_Q;
        let att_samples = get(p::ATTACK) as f64 * 1e-3 * FS;
        self.att_coef = (1.0 - (-1.0 / att_samples.max(1.0)).exp()) as f32;
        self.hold_samples = (get(p::HOLD) as f64 * 1e-3 * FS).round() as u32;
        let rel_samples = (get(p::RELEASE) as f64 * 1e-3 * FS).max(1.0);
        self.rel_step_db = (self.depth_db.max(MIN_RELEASE_SPAN_DB) as f64 / rel_samples) as f32;
        self.unity_lo = ShelfCoef::high_shelf(self.t_lo, self.k, 1.0, 1.0);
        self.unity_hi = ShelfCoef::high_shelf(self.t_hi, self.k, 1.0, 1.0);
    }

    /// Start of a block: picks up parameter changes (only when the bank's generation moved).
    pub fn begin_block(&mut self) {
        if self.params.generation() != self.generation {
            self.update_params();
        }
    }

    /// Pass 1 on one chunk of at most [MAX_CHUNK] frames (a longer key is cut to MAX_CHUNK):
    /// fills `r_buf`. Returns the key's linear peak for the chunk.
    pub fn detect_chunk(&mut self, key_l: &[f32], key_r: &[f32]) -> f32 {
        let n = key_l.len().min(key_r.len()).min(MAX_CHUNK);
        let mut peak = 0.0f32;
        self.r_start = self.reduction_db;
        self.len = n;
        let (thr, thr_ms, range, depth) = (self.threshold_db, self.thr_ms, self.range_db, self.depth_db);
        let enabled = self.enabled;
        let step = if enabled { self.rel_step_db } else { self.disable_step_db };
        let mut r = self.reduction_db;
        let mut any_r = r != 0.0;
        for i in 0..n {
            let (kl, kr) = (key_l[i], key_r[i]);
            peak = peak.max(kl.abs()).max(kr.abs()); // f32::max ignores NaN
            let x = 0.5 * (kl as f64 + kr as f64);
            let y = self.key_lp.tick(self.key_hp.tick(x));
            let mut ms = self.ms + (y * y - self.ms) * self.rms_coef;
            if !(ms < 1e30) || ms < 1e-30 { ms = 0.0; } // NaN/inf/denormal guard
            self.ms = ms;
            let target = if enabled {
                if ms < thr_ms {
                    0.0
                } else {
                    // +3.01 dB: sine-calibrated RMS (a full-scale sine reads 0 dBFS).
                    let level = (10.0 * (2.0 * ms + 1e-30).log10()) as f32;
                    let u = ((level - thr) / range).clamp(0.0, 1.0);
                    depth * u * u * (3.0 - 2.0 * u)
                }
            } else {
                self.hold_left = 0;
                0.0
            };
            if target >= r && enabled {
                r += (target - r) * self.att_coef;
                self.hold_left = self.hold_samples;
            } else if self.hold_left > 0 {
                self.hold_left -= 1;
            } else {
                // Linear-in-dB release; lands exactly on the target (exactly 0 => unity gain).
                r = (r - step).max(target).max(0.0);
            }
            self.r_buf[i] = r;
            any_r |= r != 0.0;
        }
        self.reduction_db = r;
        self.all_zero = !any_r;
        peak
    }

    /// End of a block: denormal flush + non-finite recovery of the detector state, then meters
    /// (`peak` = the key's peak over the block).
    pub fn end_block(&mut self, peak: f32) {
        self.key_hp.sanitize();
        self.key_lp.sanitize();
        flush(&mut self.ms);
        if !self.reduction_db.is_finite() { self.reduction_db = 0.0; self.hold_left = 0; }
        let r = self.reduction_db;
        self.meters.store(m::GR_MID, r);
        self.meters.max(m::PK_KEY, peak);
        self.meters.store(m::LED_ACTIVE, if r >= LED_ON_DB { 1.0 } else { 0.0 });
    }

    /// The engine's per-block call: begin, one chunk (an engine block is at most [MAX_CHUNK]
    /// frames), end. Afterwards every ducked bus applies its [DuckShelves] to its bed.
    pub fn detect_block(&mut self, key_l: &[f32], key_r: &[f32]) {
        self.begin_block();
        let peak = self.detect_chunk(key_l, key_r);
        self.end_block(peak);
    }
}

impl DuckShelves {
    pub fn new() -> Self { Self::default() }

    /// Clears the shelf states.
    pub fn reset(&mut self) { *self = Self::default(); }

    /// Pass 2 on one chunk: duck `bed` (in place) by the detector's last chunk reduction times
    /// this bus's duck amount. `amt` (0..1) ramps per sample toward `amt_target` over
    /// [DUCK_AMT_FADE_FRAMES] and lands exactly. At a steady `amt == 1.0` this is exactly the
    /// single-bus ducker; whenever the effective reduction is 0 for the whole chunk (a steady
    /// `amt == 0.0`, or the detector idle) the bed is untouched (bit-identical) and the shelf
    /// states stay warm.
    pub fn apply_chunk(&mut self, det: &DuckDetector, bed_l: &mut [f32], bed_r: &mut [f32], amt: &mut f32, amt_target: f32) {
        self.apply_chunk_inner(det, bed_l, bed_r, amt, amt_target, true);
    }

    /// Like [Self::apply_chunk], skipping the bypass shelf warm-up when `warm_up` is false (used
    /// by offline renders whose project has no mic/key tracks and can never engage the ducker).
    pub(crate) fn apply_chunk_inner(&mut self, det: &DuckDetector, bed_l: &mut [f32], bed_r: &mut [f32], amt: &mut f32, amt_target: f32, warm_up: bool) {
        let n = bed_l.len().min(bed_r.len()).min(det.len);
        let r_buf = &det.r_buf[..n];
        let a0 = *amt;
        if det.all_zero {
            if a0 != amt_target {
                let mut a = a0;
                for _ in 0..n { a = amt_step(a, amt_target); }
                *amt = a;
            }
            if warm_up {
                for i in 0..n {
                    let mid = 0.5 * (bed_l[i] as f64 + bed_r[i] as f64);
                    let v = self.shelf_lo.tick(mid, &det.unity_lo);
                    self.shelf_hi.tick(v, &det.unity_hi);
                }
            }
            return;
        }
        // Effective per-sample reduction. Steady full amount borrows `r_buf` without copying 4 KB.
        let mut eff_buf = [0.0f32; MAX_CHUNK];
        let (eff, active): (&[f32], bool) = if a0 == amt_target && a0 == 1.0 {
            let active = det.r_start != 0.0 || r_buf.iter().any(|&r| r != 0.0);
            (r_buf, active)
        } else if a0 == amt_target {
            let mut active = det.r_start * a0 != 0.0;
            for (e, &r) in eff_buf[..n].iter_mut().zip(r_buf) {
                *e = r * a0;
                active |= *e != 0.0;
            }
            (&eff_buf[..n], active)
        } else {
            let mut active = det.r_start * a0 != 0.0;
            let mut a = a0;
            for (e, &r) in eff_buf[..n].iter_mut().zip(r_buf) {
                a = amt_step(a, amt_target);
                *e = r * a;
                active |= *e != 0.0;
            }
            *amt = a;
            (&eff_buf[..n], active)
        };

        if !active {
            if warm_up {
                // Bypass: the bed is untouched (bit-identical). Keep the shelf states warm on the mid
                // with the unity coefficients so a later engage starts from a coherent state.
                for i in 0..n {
                    let mid = 0.5 * (bed_l[i] as f64 + bed_r[i] as f64);
                    let v = self.shelf_lo.tick(mid, &det.unity_lo);
                    self.shelf_hi.tick(v, &det.unity_hi);
                }
            }
            return;
        }
        const LN10_40: f64 = std::f64::consts::LN_10 / 40.0;
        const LN10_80: f64 = std::f64::consts::LN_10 / 80.0;
        let mut last_r = f32::NAN;
        let mut c_lo = det.unity_lo;
        let mut c_hi = det.unity_hi;
        for i in 0..n {
            let ri = eff[i];
            if ri != last_r {
                last_r = ri;
                let rd = ri as f64;
                // Cut shelf at BAND_LO by r dB, boost shelf at BAND_HI by r dB (net: band cut).
                let a = (-rd * LN10_40).exp(); // 10^(-r/40)
                let sa = (-rd * LN10_80).exp(); // sqrt(a)
                c_lo = ShelfCoef::high_shelf(det.t_lo, det.k, a, sa);
                c_hi = ShelfCoef::high_shelf(det.t_hi, det.k, (rd * LN10_40).exp(), (rd * LN10_80).exp());
            }
            let (l, rr) = (bed_l[i] as f64, bed_r[i] as f64);
            let mid = 0.5 * (l + rr);
            let side = 0.5 * (l - rr);
            let mid = self.shelf_hi.tick(self.shelf_lo.tick(mid, &c_lo), &c_hi);
            bed_l[i] = (mid + side) as f32;
            bed_r[i] = (mid - side) as f32;
        }
    }

    /// Once per block: denormal flush + non-finite recovery of the shelf states.
    pub fn sanitize(&mut self) {
        self.shelf_lo.sanitize();
        self.shelf_hi.sanitize();
    }
}

/// One step of the duck-amount ramp (lands exactly on 0.0 / 1.0).
#[inline]
fn amt_step(a: f32, target: f32) -> f32 {
    const STEP: f32 = 1.0 / DUCK_AMT_FADE_FRAMES as f32;
    let a = if target > a { a + STEP } else { a - STEP };
    if (target - a).abs() <= 0.5 * STEP { target } else { a }
}

impl std::ops::Deref for MsDucker {
    type Target = DuckDetector;
    fn deref(&self) -> &DuckDetector { &self.det }
}

impl MsDucker {
    /// `params` must be a bank built from [DUCKER_PARAMS]; `meters` from [DUCKER_METERS].
    pub fn new(params: Arc<ParamBank>, meters: Arc<MeterBank>) -> Self {
        Self { det: DuckDetector::new(params, meters), shelves: DuckShelves::new() }
    }

    /// Split into the shared detector and this bed's shelf pair (the engine runs one detector
    /// and one [DuckShelves] per bus).
    pub fn into_parts(self) -> (DuckDetector, DuckShelves) { (self.det, self.shelves) }

    /// Clears all signal state (envelope back at unity, filters silent). Params are kept.
    pub fn reset(&mut self) {
        self.det.reset();
        self.shelves.reset();
    }

    /// Current mid voice-band reduction in dB (positive). Same value as the `gr:mid` meter.
    pub fn reduction_db(&self) -> f32 { self.det.reduction_db }

    /// In-place on the bed. `key_l`/`key_r` is the summed mic submix (read-only). All slices are
    /// expected to have the same length (<= 1024 typical); the shortest length is used and longer
    /// blocks are processed in [MAX_CHUNK]-frame chunks.
    pub fn process(&mut self, bed_l: &mut [f32], bed_r: &mut [f32], key_l: &[f32], key_r: &[f32]) {
        let n = bed_l.len().min(bed_r.len()).min(key_l.len()).min(key_r.len());
        self.det.begin_block();
        let mut peak = 0.0f32;
        let mut start = 0;
        let mut amt = 1.0f32;
        while start < n {
            let end = (start + MAX_CHUNK).min(n);
            peak = peak.max(self.det.detect_chunk(&key_l[start..end], &key_r[start..end]));
            self.shelves.apply_chunk(&self.det, &mut bed_l[start..end], &mut bed_r[start..end], &mut amt, 1.0);
            start = end;
        }
        // Once per block: denormal flush + non-finite recovery, then meters.
        self.shelves.sanitize();
        self.det.end_block(peak);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: usize = 480;
    const SR: usize = 48_000;

    fn rig() -> (MsDucker, Arc<ParamBank>, Arc<MeterBank>) {
        let pb = ParamBank::new(&DUCKER_PARAMS);
        let mb = MeterBank::new(&DUCKER_METERS);
        (MsDucker::new(pb.clone(), mb.clone()), pb, mb)
    }

    fn sine(f: f64, amp: f64, n: usize) -> Vec<f32> {
        (0..n).map(|i| (amp * (2.0 * std::f64::consts::PI * f * i as f64 / SR as f64).sin()) as f32).collect()
    }

    /// Speech-band key: 300 Hz + 1 kHz, each at -18 dBFS peak (sum peaks near -12 dBFS).
    fn speech_key(n: usize) -> Vec<f32> {
        let a = 10f64.powf(-18.0 / 20.0);
        sine(300.0, a, n).iter().zip(sine(1000.0, a, n)).map(|(x, y)| x + y).collect()
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17;
            ((self.0 >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
        }
    }

    /// Runs the whole signal through in 480-frame blocks; calls `each` after every block with
    /// (block index, ducker).
    fn run(d: &mut MsDucker, l: &mut [f32], r: &mut [f32], kl: &[f32], kr: &[f32], mut each: impl FnMut(usize, &MsDucker)) {
        let n = l.len();
        let mut b = 0;
        while b * BLOCK < n {
            let s = b * BLOCK;
            let e = (s + BLOCK).min(n);
            d.process(&mut l[s..e], &mut r[s..e], &kl[s..e], &kr[s..e]);
            each(b, d);
            b += 1;
        }
    }

    /// Amplitude of the f component (sin/cos correlation; window should hold whole cycles).
    fn amp(x: &[f32], f: f64) -> f64 {
        let (mut s, mut c) = (0.0, 0.0);
        for (i, v) in x.iter().enumerate() {
            let ph = 2.0 * std::f64::consts::PI * f * i as f64 / SR as f64;
            s += *v as f64 * ph.sin();
            c += *v as f64 * ph.cos();
        }
        2.0 / x.len() as f64 * (s * s + c * c).sqrt()
    }

    fn db(x: f64) -> f64 { 20.0 * x.log10() }

    /// Mid bed (L=R) sine at f with a loud key; returns the settled gain change in dB.
    fn mid_change_db(depth: f32, f: f64) -> f64 {
        let (mut d, pb, _) = rig();
        pb.set(p::DEPTH, depth);
        let n = SR * 3 / 2;
        let bed = sine(f, 0.25, n);
        let (mut l, mut r) = (bed.clone(), bed.clone());
        let key = speech_key(n);
        run(&mut d, &mut l, &mut r, &key, &key, |_, _| {});
        let w = n - SR / 2..n; // last 0.5 s: whole cycles for every test frequency
        let g_l = db(amp(&l[w.clone()], f) / amp(&bed[w.clone()], f));
        let g_r = db(amp(&r[w.clone()], f) / amp(&bed[w.clone()], f));
        assert!((g_l - g_r).abs() < 1e-3, "L/R differ for a mid bed: {g_l} vs {g_r}");
        g_l
    }

    #[test]
    fn ducker_key_silent_is_bit_exact() {
        for enabled in [1.0, 0.0] {
            let (mut d, pb, mb) = rig();
            pb.set(p::ENABLED, enabled);
            let n = SR * 3;
            let mut rng = Rng(0x1234_5678_9abc_def1);
            let in_l: Vec<f32> = (0..n).map(|i| 0.5 * rng.next() + 0.3 * ((i as f32) * 0.05).sin()).collect();
            let in_r: Vec<f32> = (0..n).map(|_| 0.5 * rng.next()).collect();
            let (mut l, mut r) = (in_l.clone(), in_r.clone());
            let key = vec![0.0f32; n];
            run(&mut d, &mut l, &mut r, &key, &key, |_, _| {});
            assert!(l.iter().zip(&in_l).all(|(a, b)| a.to_bits() == b.to_bits()), "L not bit-exact (enabled={enabled})");
            assert!(r.iter().zip(&in_r).all(|(a, b)| a.to_bits() == b.to_bits()), "R not bit-exact (enabled={enabled})");
            assert_eq!(mb.load(m::GR_MID), 0.0);
            assert_eq!(mb.load(m::LED_ACTIVE), 0.0);
        }
        // ENABLED off with a LOUD key from sample 0: still bit-exact, no reduction.
        let (mut d, pb, mb) = rig();
        pb.set(p::ENABLED, 0.0);
        let n = SR * 2;
        let bed = sine(1000.0, 0.5, n);
        let (mut l, mut r) = (bed.clone(), bed.clone());
        let key = speech_key(n);
        run(&mut d, &mut l, &mut r, &key, &key, |_, d| assert_eq!(d.reduction_db(), 0.0));
        assert!(l.iter().chain(&r).zip(bed.iter().chain(&bed)).all(|(a, b)| a.to_bits() == b.to_bits()));
        assert_eq!(mb.load(m::GR_MID), 0.0);
        assert!(mb.take(m::PK_KEY) > 0.1);
    }

    #[test]
    fn ducker_side_untouched() {
        let (mut d, _, mb) = rig();
        let n = SR * 2;
        let s = sine(1000.0, 0.5, n);
        let (mut l, mut r): (Vec<f32>, Vec<f32>) = (s.clone(), s.iter().map(|v| -v).collect());
        let key = speech_key(n);
        run(&mut d, &mut l, &mut r, &key, &key, |_, _| {});
        assert!(mb.load(m::GR_MID) > 8.0, "key should be ducking: {}", mb.load(m::GR_MID));
        let err = l.iter().zip(&s).map(|(a, b)| (a - b).abs()).chain(r.iter().zip(&s).map(|(a, b)| (a + b).abs())).fold(0.0f32, f32::max);
        assert!(err < 1e-5, "side changed by {err}");
    }

    #[test]
    fn ducker_mid_band_depth_default() {
        let depth = DUCKER_PARAMS[p::DEPTH].default;
        let mut report = Vec::new();
        for f in [500.0, 1000.0, 2000.0] {
            let g = mid_change_db(depth, f);
            report.push((f, g));
            assert!((g + depth as f64).abs() <= 1.5, "{f} Hz: {g:.2} dB, want -{depth} +-1.5");
        }
        for f in [30.0, 50.0, 12000.0, 15000.0] {
            let g = mid_change_db(depth, f);
            report.push((f, g));
            assert!(g.abs() < 1.0, "{f} Hz changed {g:.2} dB");
        }
        eprintln!("depth {depth}: {report:?}");
    }

    #[test]
    fn ducker_mid_band_depth_max() {
        let mut report = Vec::new();
        for f in [500.0, 1000.0, 2000.0, 30.0, 50.0, 12000.0, 15000.0] {
            let g = mid_change_db(24.0, f);
            report.push((f, g));
            if (500.0..=2000.0).contains(&f) { assert!((g + 24.0).abs() <= 1.5, "{f} Hz: {g:.2} dB"); } else { assert!(g.abs() < 1.0, "{f} Hz: {g:.2} dB"); }
        }
        eprintln!("depth 24: {report:?}");
    }

    #[test]
    fn ducker_release_and_hold() {
        let (mut d, pb, mb) = rig();
        let (hold, rel, depth) = (pb.get(p::HOLD), pb.get(p::RELEASE), pb.get(p::DEPTH));
        let n = SR * 3;
        let stop = SR; // key stops after 1 s
        let bed = sine(1000.0, 0.25, n);
        let (mut l, mut r) = (bed.clone(), bed.clone());
        let mut key = speech_key(n);
        key[stop..].iter_mut().for_each(|v| *v = 0.0);
        let mut gr = Vec::new();
        run(&mut d, &mut l, &mut r, &key, &key, |_, _| gr.push(mb.load(m::GR_MID)));
        let t = |b: usize| ((b + 1) * BLOCK) as f32 / SR as f32 - 1.0; // block end time rel. to key stop
        for (b, g) in gr.iter().enumerate() {
            let tb = t(b);
            // No early release: still at full depth through (most of) HOLD.
            if tb > 0.0 && tb <= hold * 1e-3 {
                assert!(*g >= depth - 0.5, "released early: {g} dB at {tb:.3}s after stop");
            }
            // Back at unity after HOLD + RELEASE + 100 ms margin.
            if tb >= (hold + rel) * 1e-3 + 0.1 {
                assert_eq!(*g, 0.0, "not released at {tb:.3}s after stop");
            }
        }
        let s = stop + ((hold + rel) * 1e-3 * SR as f32) as usize + SR / 10;
        let w = s..s + SR / 5;
        let g = db(amp(&l[w.clone()], 1000.0) / amp(&bed[w.clone()], 1000.0));
        assert!(g.abs() < 0.5, "bed at {g:.2} dB after release");
        // And the tail is bit-exact again (bypass engaged).
        let tail = SR * 5 / 2..n;
        assert!(l[tail.clone()].iter().zip(&bed[tail]).all(|(a, b)| a.to_bits() == b.to_bits()));
    }

    #[test]
    fn ducker_below_threshold_no_duck() {
        let (mut d, pb, mb) = rig();
        let thr = pb.get(p::THRESHOLD) as f64;
        let n = SR * 2;
        let bed = sine(1000.0, 0.25, n);
        let (mut l, mut r) = (bed.clone(), bed.clone());
        let key = sine(1000.0, 10f64.powf((thr - 6.0) / 20.0), n); // 6 dB under threshold
        let mut max_gr = 0.0f32;
        run(&mut d, &mut l, &mut r, &key, &key, |_, d| max_gr = max_gr.max(d.reduction_db()));
        assert_eq!(max_gr, 0.0);
        assert!(l.iter().zip(&bed).all(|(a, b)| a.to_bits() == b.to_bits()));
        assert!(mb.take(m::PK_KEY) > 0.0);
        // Sanity: the same key 20 dB louder (14 dB over threshold) does duck.
        let key = sine(1000.0, 10f64.powf((thr + 14.0) / 20.0), n);
        run(&mut d, &mut l, &mut r, &key, &key, |_, _| {});
        assert!(mb.load(m::GR_MID) > 8.0);
    }

    #[test]
    fn ducker_hot_random_input_stays_finite() {
        let (mut d, pb, _) = rig();
        let mut rng = Rng(42);
        let n = SR * 5;
        let a = 4.0; // +12 dBFS
        let mut l: Vec<f32> = (0..n).map(|_| a * rng.next()).collect();
        let mut r: Vec<f32> = (0..n).map(|_| a * rng.next()).collect();
        let kl: Vec<f32> = (0..n).map(|i| if (i / 7000) % 2 == 0 { a * rng.next() } else { 0.0 }).collect();
        let kr: Vec<f32> = kl.iter().map(|v| -0.5 * v).collect();
        let mut b = 0;
        while b * BLOCK < n {
            // Wiggle params now and then, including the extremes.
            if b % 37 == 0 {
                for i in 0..p::COUNT { pb.set(i, DUCKER_PARAMS[i].from_norm(rng.next() * 0.5 + 0.5)); }
                pb.set(p::ENABLED, 1.0);
            }
            let s = b * BLOCK;
            d.process(&mut l[s..s + BLOCK], &mut r[s..s + BLOCK], &kl[s..s + BLOCK], &kr[s..s + BLOCK]);
            b += 1;
        }
        assert!(l.iter().chain(&r).all(|v| v.is_finite()));
        // Odd input: NaN/inf in key and bed, mismatched / oversized slices: no panic, recovers.
        let mut bl = vec![f32::NAN; 2000];
        let mut br = vec![f32::INFINITY; 2000];
        let k = vec![f32::NAN; 1500];
        d.process(&mut bl, &mut br, &k, &k[..1400]);
        d.process(&mut [], &mut [], &[], &[]);
        let bed = sine(1000.0, 0.25, SR);
        let (mut l, mut r) = (bed.clone(), bed.clone());
        let key = speech_key(SR);
        run(&mut d, &mut l, &mut r, &key, &key, |_, _| {});
        assert!(l.iter().chain(&r).all(|v| v.is_finite()));
        assert!(d.reduction_db().is_finite());
    }

    /// Duck a steady 1 kHz mid sine on and off twice (second engage after a full release) and
    /// once more by toggling ENABLED off mid-duck: the per-sample gain step and the output's
    /// second difference must stay small (no clicks).
    #[test]
    fn ducker_no_clicks() {
        let (mut d, pb, _) = rig();
        let n = SR * 6;
        let amp_bed = 0.5f64;
        let bed = sine(1000.0, amp_bed, n);
        let (mut l, mut r) = (bed.clone(), bed.clone());
        let full = speech_key(n);
        let on = |i: usize| (SR / 2..SR * 3 / 2).contains(&i) || (SR * 5 / 2..SR * 7 / 2).contains(&i) || (SR * 9 / 2..SR * 6).contains(&i);
        let key: Vec<f32> = (0..n).map(|i| if on(i) { full[i] } else { 0.0 }).collect();
        let mut max_dg = 0.0f64;
        let mut prev_g = 1.0f64;
        let mut ducked_max = 0.0f32;
        let mut b = 0;
        while b * BLOCK < n {
            let s = b * BLOCK;
            if s == SR * 5 { pb.set(p::ENABLED, 0.0); } // disable while ducking
            d.process(&mut l[s..s + BLOCK], &mut r[s..s + BLOCK], &key[s..s + BLOCK], &key[s..s + BLOCK]);
            for &rdb in &d.r_buf[..BLOCK] {
                ducked_max = ducked_max.max(rdb);
                let g = 10f64.powf(-rdb as f64 / 20.0);
                max_dg = max_dg.max((g - prev_g).abs());
                prev_g = g;
            }
            b += 1;
        }
        assert!(ducked_max > 8.5, "never ducked: {ducked_max}");
        assert!(max_dg < 3e-3, "gain step per sample {max_dg}");
        // Output second difference vs the clean sine's: a gain/state step would spike it.
        let d2 = |x: &[f32]| (2..x.len()).map(|i| (x[i] as f64 - 2.0 * x[i - 1] as f64 + x[i - 2] as f64).abs()).fold(0.0, f64::max);
        let (dx, dy) = (d2(&bed), d2(&l));
        assert!(dy <= dx * 1.05 + 1e-3, "click: output 2nd diff {dy} vs input {dx}");
        // Ends bit-exact (disabled, ramped out).
        let tail = n - SR / 2..n;
        assert!(l[tail.clone()].iter().zip(&bed[tail]).all(|(a, b)| a.to_bits() == b.to_bits()));
        eprintln!("max dg {max_dg:.2e}, d2 in {dx:.4} out {dy:.4}");
    }

    #[test]
    fn ducker_param_state_roundtrip() {
        let (_, pb, _) = rig();
        pb.set(p::DEPTH, 15.5);
        pb.set(p::BAND_LO, 220.0);
        pb.set(p::RELEASE, 900.0);
        pb.set(p::ENABLED, 0.0);
        let bytes = pb.to_bytes(DUCKER_MAGIC);
        let other = ParamBank::new(&DUCKER_PARAMS);
        assert!(other.load_bytes(DUCKER_MAGIC, &bytes));
        for i in 0..p::COUNT { assert_eq!(other.get(i), pb.get(i), "{}", DUCKER_PARAMS[i].id); }
        assert!(!other.load_bytes(b"SMXBRDC1", &bytes));
        // Spec sanity: unique ids, defaults in range, readouts non-empty, sections cover all params.
        let mut seen = std::collections::HashSet::new();
        for s in DUCKER_PARAMS.iter() {
            assert!(seen.insert(s.id));
            assert!(s.default >= s.min && s.default <= s.max);
            assert!(!(s.format)(s.default).is_empty());
        }
        let mut covered: Vec<usize> = DUCKER_SECTIONS.iter().flat_map(|(_, ix)| ix.iter().copied()).collect();
        covered.sort();
        assert_eq!(covered, (0..p::COUNT).collect::<Vec<_>>());
        assert_eq!((DUCKER_PARAMS[p::THRESHOLD].format)(-40.0), "-40.0 dBFS (-22.0 dBu)");
        assert_eq!((DUCKER_PARAMS[p::BAND_HI].format)(5000.0), "5.00 kHz");
    }
}
