//! "Broadcast" strip: a software model of the dbx 286s mic processor, as a built-in insert.
//!
//! Topology (as in the hardware, NOT three processors in series):
//!
//! ```text
//! in -> TRIM -> [80 Hz HPF] -+-> VCA (one broadband gain) -> LF DETAIL -> HF DETAIL -> out
//!                            |      ^ gain dB = OUTPUT + drive make-up - comp GR - de-ess GR - exp atten
//!                            +-> compressor detector  (level + DRIVE vs fixed threshold)
//!                            +-> de-esser detector    (HP'd copy vs full band, level independent)
//!                            +-> expander detector    (full band, never sees DRIVE)
//! ```
//!
//! All detectors read the pre-VCA signal (feed-forward). Detection is stereo-linked
//! (max of L^2/R^2) and one gain is applied to both channels, so L==R in gives L==R out.
//!
//! Levels: detectors are "peak-referenced RMS": a sine of peak A reads 20*log10(A) dBFS.
//! Analog reference: 0 dBu == -18 dBFS (EBU R68).
//!
//! Realtime: `process` allocates nothing, takes no locks, does no I/O; coefficients are
//! recomputed only when [ParamBank::generation] changes (checked once per block); every gain
//! change is smoothed per sample; filter states are flushed against denormals once per block.
use std::sync::Arc;

use tapehand_core::{AudioEffect, SAMPLE_RATE};

use crate::dsp::{Bq, Coefs, IN_CLAMP};
use crate::params::{MeterBank, ParamBank, ParamSpec, Taper};

// =====================================================================================
// CALIBRATION
// The dbx 286s manual publishes topology, ranges and time-constant *descriptions*, but not
// the taper curves, knee shape, enhancer corners/Q or de-esser sensitivity mapping. Every
// value below that is not quoted from the manual is a BY-EAR APPROXIMATION, chosen so the
// defaults ("Broadcast" preset) behave like the community SM7B/SM58 settings on the
// hardware. Tune here; nothing else in the file hard-codes these numbers.
// =====================================================================================

/// 0 dBu expressed in dBFS (EBU R68). House convention, not from the manual.
pub const DBU_TO_DBFS: f32 = -18.0;

// ---- Compressor -------------------------------------------------------------------
/// Fixed compressor threshold (knee centre) in dBu, i.e. the effective threshold with
/// DRIVE barely above OFF. Manual: effective threshold range is -40..+20 dBu.
/// CALIBRATED (by test, not by ear): +2 dBu puts the default DRIVE 3 effective threshold at
/// -10 dBu (-28 dBFS), which gives ~4.4 dB average / ~6 dB peak GR on speech-like material
/// peaking at -18 dBFS (test broadcast_calibration_speech_gr). DEVIATION: our effective
/// threshold range is +2..-38 dBu, not +20..-40 dBu; the +20 dBu end only matters for very hot
/// inputs, and keeping it would need ~30 dB of make-up at the default to hit the target.
const COMP_T0_DBU: f32 = 2.0;
/// DRIVE taper: G(dial) = dial * 4 dB (linear). Matches the manual's "DRIVE at 12:00 can add
/// up to 20 dB of gain to low signal levels" (12:00 = dial 5 on an OFF,1..10 knob) and reaches
/// an effective threshold of -38 dBu at dial 10 (manual: -40). Default DRIVE 3 = +12 dB.
/// The drive gain stays in the output (it IS the make-up): signals well below threshold come
/// out G louder; the effective threshold is T0 - G.
const DRIVE_DB_PER_STEP: f32 = 4.0;
/// OverEasy knee: GR(e) = (1 - 1/RATIO_MAX) * W * softplus(e / W), e = dB over threshold.
/// Local ratio ~1.8:1 at threshold, ~5.9:1 at +20 dB (manual: ">4:1 for inputs 20 dB above
/// threshold"), asymptotically approaching 10:1 (we chose the asymptote, not a hard cap).
/// Knee width W is a by-ear guess.
const COMP_KNEE_W_DB: f32 = 8.0;
const COMP_RATIO_MAX: f32 = 10.0;
/// Manual: maximum compression 30 dB.
const COMP_MAX_GR_DB: f32 = 30.0;
/// RMS detector time constant (dbx-style RMS; the program-dependent ballistics follow it).
const COMP_DET_TAU_S: f32 = 0.005;
/// Program-dependent attack (manual: ">1 s for small level increases, ~10 ms for large").
/// tau(delta) = SLOW / (1 + (delta / KNEE)^2), clamped to >= FAST, where delta = dB the
/// detector level is above the level the current GR corresponds to (a level increase, e.g. a
/// syllable out of silence is a large one): 0.5 dB -> 1.13 s, 2 dB -> 0.6 s, 6 dB -> 0.12 s,
/// >= ~22 dB -> 10 ms.
const COMP_ATT_SLOW_S: f32 = 1.2;
const COMP_ATT_KNEE_DB: f32 = 2.0;
const COMP_ATT_FAST_S: f32 = 0.010;
/// Release is a RATE (linear in dB). Manual: 1..75 dB/s across DENSITY. Log taper chosen:
/// rate = MIN * (MAX/MIN)^(dial/10)  -> dial 4 = 5.6 dB/s (the default).
const DENSITY_RATE_MIN: f32 = 1.0;
const DENSITY_RATE_MAX: f32 = 75.0;

// ---- De-esser ----------------------------------------------------------------------
/// Detector: 12 dB/oct (2nd-order Butterworth) HP copy at FREQUENCY vs the full band, both
/// RMS with the SAME time constant, so the ratio is level independent ("percentage of the
/// average program level").
const DEESS_DET_TAU_S: f32 = 0.004;
/// Sensitivity mapping (approximation): reduction starts when HF/full-band exceeds
/// -2 dB * dial (dial 2.5 -> -5 dB, dial 10 -> -20 dB). Falls continuously to 0 dB (never
/// triggers) as the dial approaches OFF. Higher number = more de-essing, as on the hardware.
const DEESS_DB_PER_STEP: f32 = 2.0;
/// dB of wideband reduction per dB the HF ratio exceeds the threshold (approximation; gives
/// ~2.8 dB on a sibilant-like signal at the default 2.5, test broadcast_deesser_default_sibilant).
const DEESS_SLOPE: f32 = 0.6;
const DEESS_MAX_GR_DB: f32 = 20.0;
/// Full-band power floor (-60 dBFS): silence / the noise floor never triggers reduction.
const DEESS_FLOOR_POWER: f32 = 1.0e-6;
/// Manual: fast attack (~1 ms), release ~1 ms/dB (1000 dB/s).
const DEESS_ATT_TAU_S: f32 = 0.001;
const DEESS_REL_DB_S: f32 = 1000.0;

// ---- Expander / gate ---------------------------------------------------------------
/// EXP_THRESH param value at/below which the expander is OFF (dBu). Active range -60..+15 dBu.
const EXP_TH_OFF_DBU: f32 = -61.0;
const EXP_DET_TAU_S: f32 = 0.005;
/// Manual: attack ~2 ms at maximum attenuation (we use it as the opening time constant).
const EXP_OPEN_TAU_S: f32 = 0.002;
/// Manual: release ~10 ms/dB = 100 dB/s, "faster for transients". Approximation: the rate
/// scales by (1 + delta/TRANS_DB) where delta = dB of attenuation still to go, so a sudden
/// 20 dB drop closes at 200 dB/s.
const EXP_REL_DB_S: f32 = 100.0;
const EXP_TRANS_DB: f32 = 20.0;
/// Manual: ">50 dB" maximum depth.
const EXP_MAX_ATTEN_DB: f32 = 60.0;
/// led:exp_below lights above this much attenuation.
const EXP_LED_DB: f32 = 0.5;

// ---- Input HPF ---------------------------------------------------------------------
/// Manual: 80 Hz, 18 dB/oct (3rd-order Butterworth = 1st-order HP + 2nd-order HP Q=1).
const HPF_HZ: f64 = 80.0;

// ---- Enhancer: LF DETAIL (static) --------------------------------------------------
/// Bell boost at 80 Hz + bell cut at 250 Hz, boost:cut 2:1, scaled linearly in dB with the
/// dial (dial 10 = +8 / -4 dB). Q = 1 for both. Approximation of the hardware curve.
const LF_BOOST_HZ: f64 = 80.0;
const LF_BOOST_MAX_DB: f64 = 8.0;
const LF_CUT_HZ: f64 = 250.0;
const LF_CUT_MAX_DB: f64 = 4.0;
const LF_Q: f64 = 1.0;

// ---- Enhancer: HF DETAIL (program controlled) --------------------------------------
/// out = y + g_dyn * HP1(y): a 1st-order high-pass (5 kHz) added in parallel forms a shelf.
/// 1st order chosen over 2nd because x + g*HP2 dips below the corner (HP2 phase), while
/// HP1 does not. The program-dependent amount makes the effective corner slide.
const HF_CORNER_HZ: f64 = 5000.0;
/// Manual: up to ~15 dB of HF boost.
const HF_MAX_DB: f32 = 15.0;
/// Dullness = HF band (the same HP1 output) power vs full-band power, 50 ms RMS.
/// Ratio >= BRIGHT -> no boost; <= DULL -> full dial amount; linear in between. Typical
/// voice reads ~-20 dB here. Approximation.
const HF_DET_TAU_S: f32 = 0.050;
const HF_BRIGHT_DB: f32 = -12.0;
const HF_DULL_DB: f32 = -30.0;
/// Smoothing of the dynamic boost (dB domain), applied per block + per-sample ramp.
const HF_SMOOTH_TAU_S: f32 = 0.100;

// ---- Misc --------------------------------------------------------------------------
/// Smoothing for trim / OUTPUT / drive make-up / HPF crossfade / section turn-off.
const PARAM_SMOOTH_TAU_S: f32 = 0.020;
/// Output stage headroom (safety, approximation of analog headroom): linear up to +6 dBFS
/// (+24 dBu), soft-saturates above, never exceeds +12 dBFS.
const OUT_SOFT_KNEE: f32 = 2.0;
const OUT_CEIL: f32 = 3.98;

// =====================================================================================
// Public contract
// =====================================================================================

pub const BROADCAST_MAGIC: &[u8; 8] = b"SMXBCST1";

/// Parameter indices into [BROADCAST_PARAMS].
pub mod p {
    pub const IN_TRIM: usize = 0;
    pub const HPF: usize = 1;
    pub const DRIVE: usize = 2;
    pub const DENSITY: usize = 3;
    pub const DEESS_FREQ: usize = 4;
    pub const DEESS_THRESH: usize = 5;
    pub const LF_DETAIL: usize = 6;
    pub const HF_DETAIL: usize = 7;
    pub const EXP_THRESH: usize = 8;
    pub const EXP_RATIO: usize = 9;
    pub const OUTPUT: usize = 10;
    pub const COUNT: usize = 11;
}

/// Meter indices into [BROADCAST_METERS].
pub mod m {
    pub const PK_IN: usize = 0;
    pub const GR_COMP: usize = 1;
    pub const GR_DEESS: usize = 2;
    pub const GR_EXP: usize = 3;
    pub const LED_EXP_BELOW: usize = 4;
    pub const PK_OUT: usize = 5;
    pub const COUNT: usize = 6;
}

pub static BROADCAST_METERS: [&str; m::COUNT] = ["pk:in", "gr:comp", "gr:deess", "gr:exp", "led:exp_below", "pk:out"];

/// Make-up / drive gain in dB for a DRIVE dial value (0 = OFF -> 0 dB).
pub fn drive_gain_db(dial: f32) -> f32 { dial.max(0.0) * DRIVE_DB_PER_STEP }
/// Compressor release rate in dB/s for a DENSITY dial value.
pub fn density_rate_db_s(dial: f32) -> f32 {
    DENSITY_RATE_MIN * (DENSITY_RATE_MAX / DENSITY_RATE_MIN).powf(dial.clamp(0.0, 10.0) / 10.0)
}

fn fmt_db(v: f32) -> String { format!("{v:+.1} dB") }
fn fmt_hpf(v: f32) -> String { if v >= 0.5 { "80 Hz".into() } else { "OFF".into() } }
fn fmt_drive(v: f32) -> String {
    if v <= 0.0 { return "OFF".into(); }
    let g = drive_gain_db(v);
    let knee = COMP_T0_DBU - g;
    format!("{v:.1} (+{g:.0} dB, knee {knee:+.0} dBu / {:.0} dBFS)", knee + DBU_TO_DBFS)
}
fn fmt_density(v: f32) -> String { format!("{v:.1} ({:.1} dB/s)", density_rate_db_s(v)) }
fn fmt_freq(v: f32) -> String { if v >= 1000.0 { format!("{:.2} kHz", v / 1000.0) } else { format!("{v:.0} Hz") } }
fn fmt_deess(v: f32) -> String {
    if v <= 0.0 { "OFF".into() } else { format!("{v:.1} (HF > {:.0} dB re prog)", -DEESS_DB_PER_STEP * v) }
}
fn fmt_lf(v: f32) -> String {
    if v <= 0.0 { return "OFF".into(); }
    let k = v as f64 / 10.0;
    format!("{v:.1} (+{:.1} dB 80 Hz / -{:.1} dB 250 Hz)", LF_BOOST_MAX_DB * k, LF_CUT_MAX_DB * k)
}
fn fmt_hf(v: f32) -> String {
    if v <= 0.0 { "OFF".into() } else { format!("{v:.2} (up to +{:.1} dB)", HF_MAX_DB * v / 10.0) }
}
fn fmt_exp_th(v: f32) -> String {
    if v <= EXP_TH_OFF_DBU { "OFF".into() } else { format!("{v:.0} dBu ({:.0} dBFS)", v + DBU_TO_DBFS) }
}
fn fmt_ratio(v: f32) -> String { format!("{v:.1}:1") }

/// The defaults ARE the "Broadcast" best-practice preset.
pub static BROADCAST_PARAMS: [ParamSpec; p::COUNT] = [
    ParamSpec { id: "in_trim", name: "IN TRIM", min: -24.0, max: 24.0, default: 0.0, taper: Taper::Linear, off_at_min: false, format: fmt_db },
    ParamSpec { id: "hpf", name: "HPF 80 Hz", min: 0.0, max: 1.0, default: 0.0, taper: Taper::Toggle, off_at_min: true, format: fmt_hpf },
    ParamSpec { id: "drive", name: "DRIVE", min: 0.0, max: 10.0, default: 3.0, taper: Taper::Linear, off_at_min: true, format: fmt_drive },
    ParamSpec { id: "density", name: "DENSITY", min: 0.0, max: 10.0, default: 4.0, taper: Taper::Linear, off_at_min: false, format: fmt_density },
    ParamSpec { id: "deess_freq", name: "FREQUENCY", min: 800.0, max: 10000.0, default: 4000.0, taper: Taper::Log, off_at_min: false, format: fmt_freq },
    ParamSpec { id: "deess_thresh", name: "THRESHOLD", min: 0.0, max: 10.0, default: 2.5, taper: Taper::Linear, off_at_min: true, format: fmt_deess },
    ParamSpec { id: "lf_detail", name: "LF DETAIL", min: 0.0, max: 10.0, default: 2.5, taper: Taper::Linear, off_at_min: true, format: fmt_lf },
    ParamSpec { id: "hf_detail", name: "HF DETAIL", min: 0.0, max: 10.0, default: 2.75, taper: Taper::Linear, off_at_min: true, format: fmt_hf },
    ParamSpec { id: "exp_thresh", name: "THRESHOLD", min: EXP_TH_OFF_DBU, max: 15.0, default: -20.0, taper: Taper::Linear, off_at_min: true, format: fmt_exp_th },
    ParamSpec { id: "exp_ratio", name: "RATIO", min: 1.5, max: 10.0, default: 1.8, taper: Taper::Log, off_at_min: false, format: fmt_ratio },
    // OUTPUT defaults to -6 dB: the DRIVE make-up stays in the output (+12 dB at DRIVE 3 with
    // ~4-6 dB of GR on speech), so at 0 dB the preset would come out ~6-8 dB hotter than its
    // input. On the hardware users trim OUTPUT down the same way.
    ParamSpec { id: "output", name: "OUTPUT", min: -30.0, max: 10.0, default: -6.0, taper: Taper::Linear, off_at_min: false, format: fmt_db },
];

/// Panel grouping (hardware order).
pub static BROADCAST_SECTIONS: [(&str, &[usize]); 6] = [
    ("INPUT", &[p::IN_TRIM, p::HPF]),
    ("COMPRESSOR", &[p::DRIVE, p::DENSITY]),
    ("DE-ESSER", &[p::DEESS_FREQ, p::DEESS_THRESH]),
    ("ENHANCER", &[p::HF_DETAIL, p::LF_DETAIL]),
    ("EXPANDER/GATE", &[p::EXP_THRESH, p::EXP_RATIO]),
    ("OUTPUT", &[p::OUTPUT]),
];

// =====================================================================================
// DSP helpers
// =====================================================================================

const SR: f32 = SAMPLE_RATE as f32;
const DT: f32 = 1.0 / SR;
/// ln(10)/20: dB -> natural-log gain.
const DB_LN: f32 = std::f32::consts::LN_10 / 20.0;
/// 10/ln(10): natural log of power -> dB.
const LN_POW_DB: f32 = 10.0 / std::f32::consts::LN_10;

#[inline]
fn coef(tau_s: f32) -> f32 { 1.0 - (-DT / tau_s).exp() }

#[inline]
fn pow_db(p: f32) -> f32 { (p + 1.0e-20).ln() * LN_POW_DB }

#[inline]
fn smooth(s: &mut f32, target: f32, a: f32, snap: f32) {
    *s += (target - *s) * a;
    if (*s - target).abs() < snap { *s = target; }
}

#[inline]
fn softplus(z: f32) -> f32 { if z > 20.0 { z } else { z.exp().ln_1p() } }

/// Static OverEasy gain computer: GR in dB (positive) for e dB over the knee centre.
#[inline]
fn comp_curve(e: f32) -> f32 {
    ((1.0 - 1.0 / COMP_RATIO_MAX) * COMP_KNEE_W_DB * softplus(e / COMP_KNEE_W_DB)).min(COMP_MAX_GR_DB)
}

/// Inverse of [comp_curve] (ignoring the GR cap): dB over threshold that yields `gr`.
#[inline]
fn comp_curve_inv(gr: f32) -> f32 {
    let a = (1.0 - 1.0 / COMP_RATIO_MAX) * COMP_KNEE_W_DB;
    COMP_KNEE_W_DB * (gr / a).exp_m1().max(1.0e-30).ln()
}

#[inline]
fn safety_clip(x: f32) -> f32 {
    let a = x.abs();
    if a <= OUT_SOFT_KNEE { x } else {
        let r = OUT_CEIL - OUT_SOFT_KNEE;
        (OUT_SOFT_KNEE + r * ((a - OUT_SOFT_KNEE) / r).tanh()).copysign(x)
    }
}

#[inline]
fn flush32(v: &mut f32) { if !v.is_finite() || v.abs() < 1.0e-25 { *v = 0.0; } }

// =====================================================================================
// The strip
// =====================================================================================

pub struct BroadcastStrip {
    params: Arc<ParamBank>,
    meters: Arc<MeterBank>,
    last_gen: u32,

    // --- cached parameter-derived values (updated on generation change) ---
    trim_tgt: f32,
    hpf_on: bool,
    comp_on: bool,
    drive_db: f32,
    comp_t0_dbfs: f32,
    rel_db_per_sample: f32,
    deess_on: bool,
    deess_th_db: f32,
    /// Conservative linear ratio guard: below this, `deess_tgt` is strictly 0 (skips two `ln`s).
    deess_lin_guard: f32,
    lf_on: bool,
    hf_on: bool,
    hf_dial: f32,
    exp_on: bool,
    exp_th_dbfs: f32,
    /// Conservative linear power guard: above this, `exp_tgt` is strictly 0 (skips `ln`).
    exp_pow_guard: f32,
    exp_ratio_m1: f32,
    out_db_tgt: f32,

    // --- precomputed smoothing coefficients ---
    a_param: f32,
    a_comp_det: f32,
    a_deess_det: f32,
    a_deess_att: f32,
    a_exp_det: f32,
    a_exp_open: f32,
    a_hf_det: f32,

    // --- filter coefficients ---
    c_hpf1: Coefs,
    c_hpf2: Coefs,
    c_deess: Coefs,
    c_lf_boost: Coefs,
    c_lf_cut: Coefs,
    c_hf: Coefs,

    // --- state ---
    trim_s: f32,
    hpf_mix: f32,
    hpf_active: bool,
    lf_mix: f32,
    lf_active: bool,
    hpf1: [Bq; 2],
    hpf2: [Bq; 2],
    deess_hp: [Bq; 2],
    lf_boost: [Bq; 2],
    lf_cut: [Bq; 2],
    hf_hp: [Bq; 2],
    ms_comp: f32,
    gr_comp: f32,
    ms_s: f32,
    ms_f: f32,
    gr_deess: f32,
    ms_exp: f32,
    gr_exp: f32,
    out_db_s: f32,
    makeup_s: f32,
    hf_ms_hp: f32,
    hf_ms_full: f32,
    hf_db_s: f32,
    hf_g: f32,
    /// True while every filter pair has identical L and R state (only channel 0 runs on mono).
    mono_synced: bool,
}

impl BroadcastStrip {
    pub fn new(params: Arc<ParamBank>, meters: Arc<MeterBank>) -> Self {
        let mut s = Self {
            params,
            meters,
            last_gen: 0,
            trim_tgt: 1.0,
            hpf_on: false,
            comp_on: false,
            drive_db: 0.0,
            comp_t0_dbfs: COMP_T0_DBU + DBU_TO_DBFS,
            rel_db_per_sample: 0.0,
            deess_on: false,
            deess_th_db: 0.0,
            deess_lin_guard: 0.0,
            lf_on: false,
            hf_on: false,
            hf_dial: 0.0,
            exp_on: false,
            exp_th_dbfs: 0.0,
            exp_pow_guard: 0.0,
            exp_ratio_m1: 0.0,
            out_db_tgt: 0.0,
            a_param: coef(PARAM_SMOOTH_TAU_S),
            a_comp_det: coef(COMP_DET_TAU_S),
            a_deess_det: coef(DEESS_DET_TAU_S),
            a_deess_att: coef(DEESS_ATT_TAU_S),
            a_exp_det: coef(EXP_DET_TAU_S),
            a_exp_open: coef(EXP_OPEN_TAU_S),
            a_hf_det: coef(HF_DET_TAU_S),
            c_hpf1: Coefs::hp1(HPF_HZ),
            c_hpf2: Coefs::hp2(HPF_HZ, 1.0),
            c_deess: Coefs::default(),
            c_lf_boost: Coefs::default(),
            c_lf_cut: Coefs::default(),
            c_hf: Coefs::hp1(HF_CORNER_HZ),
            trim_s: 1.0,
            hpf_mix: 0.0,
            hpf_active: false,
            lf_mix: 0.0,
            lf_active: false,
            hpf1: [Bq::default(); 2],
            hpf2: [Bq::default(); 2],
            deess_hp: [Bq::default(); 2],
            lf_boost: [Bq::default(); 2],
            lf_cut: [Bq::default(); 2],
            hf_hp: [Bq::default(); 2],
            ms_comp: 0.0,
            gr_comp: 0.0,
            ms_s: 0.0,
            ms_f: 0.0,
            gr_deess: 0.0,
            ms_exp: 0.0,
            gr_exp: 0.0,
            out_db_s: 0.0,
            makeup_s: 0.0,
            hf_ms_hp: 0.0,
            hf_ms_full: 0.0,
            hf_db_s: 0.0,
            hf_g: 0.0,
            mono_synced: true,
        };
        s.update_params(true);
        // Start at the targets (no fade from unity on first use).
        s.trim_s = s.trim_tgt;
        s.out_db_s = s.out_db_tgt;
        s.makeup_s = if s.comp_on { s.drive_db } else { 0.0 };
        s.hpf_mix = if s.hpf_on { 1.0 } else { 0.0 };
        s.hpf_active = s.hpf_on;
        s.lf_mix = if s.lf_on { 1.0 } else { 0.0 };
        s.lf_active = s.lf_on;
        s
    }

    fn update_params(&mut self, force: bool) {
        let g = self.params.generation();
        if !force && g == self.last_gen { return; }
        self.last_gen = g;
        let mut vals = [0.0f32; p::COUNT];
        for (i, x) in vals.iter_mut().enumerate() { *x = self.params.get(i); }
        let sp = &BROADCAST_PARAMS;
        let v = |i: usize| vals[i];

        self.trim_tgt = (v(p::IN_TRIM) * DB_LN).exp();
        self.hpf_on = v(p::HPF) >= 0.5;

        let drive = v(p::DRIVE);
        let comp_on = !sp[p::DRIVE].is_off(drive);
        if !comp_on && self.comp_on { self.ms_comp = 0.0; }
        self.comp_on = comp_on;
        self.drive_db = drive_gain_db(drive);
        self.rel_db_per_sample = density_rate_db_s(v(p::DENSITY)) * DT;

        let freq = v(p::DEESS_FREQ) as f64;
        self.c_deess = Coefs::hp2(freq, std::f64::consts::FRAC_1_SQRT_2);
        let dth = v(p::DEESS_THRESH);
        let deess_on = !sp[p::DEESS_THRESH].is_off(dth);
        if !deess_on && self.deess_on {
            self.ms_s = 0.0;
            self.ms_f = 0.0;
            self.deess_hp = [Bq::default(); 2];
        }
        self.deess_on = deess_on;
        self.deess_th_db = -DEESS_DB_PER_STEP * dth;
        self.deess_lin_guard = (self.deess_th_db / LN_POW_DB).exp() * 0.999;

        // LF DETAIL: on OFF the last curve is kept and crossfaded out (no 8 dB step).
        let lf = v(p::LF_DETAIL);
        let lf_on = !sp[p::LF_DETAIL].is_off(lf);
        if lf_on && !self.lf_active {
            self.lf_boost = [Bq::default(); 2];
            self.lf_cut = [Bq::default(); 2];
        }
        self.lf_on = lf_on;
        if lf_on {
            let k = lf as f64 / 10.0;
            self.c_lf_boost = Coefs::peak(LF_BOOST_HZ, LF_Q, LF_BOOST_MAX_DB * k);
            self.c_lf_cut = Coefs::peak(LF_CUT_HZ, LF_Q, -LF_CUT_MAX_DB * k);
        }

        let hf = v(p::HF_DETAIL);
        self.hf_on = !sp[p::HF_DETAIL].is_off(hf);
        self.hf_dial = hf;

        let et = v(p::EXP_THRESH);
        let exp_on = !sp[p::EXP_THRESH].is_off(et);
        if !exp_on && self.exp_on { self.ms_exp = 0.0; }
        self.exp_on = exp_on;
        self.exp_th_dbfs = et + DBU_TO_DBFS;
        self.exp_pow_guard = (self.exp_th_dbfs / LN_POW_DB).exp() * 1.001;
        self.exp_ratio_m1 = v(p::EXP_RATIO) - 1.0;

        self.out_db_tgt = v(p::OUTPUT);
    }

    /// Per-block HF DETAIL target (dB), from the dullness detector state.
    fn hf_target_db(&self) -> f32 {
        if !self.hf_on { return 0.0; }
        let r = pow_db(self.hf_ms_hp + 1.0e-12) - pow_db(self.hf_ms_full + 1.0e-12);
        let dull = ((HF_BRIGHT_DB - r) / (HF_BRIGHT_DB - HF_DULL_DB)).clamp(0.0, 1.0);
        HF_MAX_DB * (self.hf_dial / 10.0) * dull
    }

    fn flush_states(&mut self) {
        for b in self.hpf1.iter_mut().chain(self.hpf2.iter_mut()).chain(self.deess_hp.iter_mut())
            .chain(self.lf_boost.iter_mut()).chain(self.lf_cut.iter_mut()).chain(self.hf_hp.iter_mut())
        {
            b.flush();
        }
        for v in [&mut self.ms_comp, &mut self.ms_s, &mut self.ms_f, &mut self.ms_exp, &mut self.hf_ms_hp, &mut self.hf_ms_full] {
            flush32(v);
        }
        for v in [&mut self.gr_comp, &mut self.gr_deess, &mut self.gr_exp, &mut self.hf_db_s, &mut self.hf_g] {
            if !v.is_finite() { *v = 0.0; }
        }
    }
}

impl AudioEffect for BroadcastStrip {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len().min(right.len());
        if n == 0 { return; }
        self.update_params(false);

        // HF DETAIL: block-rate target, smoothed in dB, linear per-sample ramp of the gain.
        let hf_tgt = self.hf_target_db();
        let a_blk = 1.0 - (-(n as f32) * DT / HF_SMOOTH_TAU_S).exp();
        self.hf_db_s += (hf_tgt - self.hf_db_s) * a_blk;
        if self.hf_db_s.abs() < 1.0e-4 && hf_tgt == 0.0 { self.hf_db_s = 0.0; }
        let hf_g0 = self.hf_g;
        let hf_g1 = if self.hf_db_s == 0.0 { 0.0 } else { (self.hf_db_s * DB_LN).exp() - 1.0 };
        let hf_step = (hf_g1 - hf_g0) / n as f32;
        let hf_run = self.hf_on || hf_g0 != 0.0 || hf_g1 != 0.0;
        if !hf_run {
            self.hf_hp = [Bq::default(); 2];
            self.hf_ms_hp = 0.0;
            self.hf_ms_full = 0.0;
        }

        // HPF: run while on or while crossfading out; reset once fully off.
        if self.hpf_on { self.hpf_active = true; }
        let hpf_tgt = if self.hpf_on { 1.0 } else { 0.0 };
        let makeup_tgt = if self.comp_on { self.drive_db } else { 0.0 };
        if self.lf_on { self.lf_active = true; }
        let lf_tgt = if self.lf_on { 1.0 } else { 0.0 };

        let mut pk_in = 0.0f32;
        let mut pk_out = 0.0f32;

        let settled = self.trim_s == self.trim_tgt
            && self.out_db_s == self.out_db_tgt
            && self.makeup_s == makeup_tgt
            && (!self.hpf_active || self.hpf_mix == hpf_tgt)
            && (!self.lf_active || self.lf_mix == lf_tgt);

        let is_mono = self.mono_synced
            && left[..n].iter().zip(&right[..n]).all(|(a, b)| a.to_bits() == b.to_bits());
        if !is_mono && self.mono_synced {
            // Sync channel 1 filter states from channel 0 before leaving the mono fast path.
            self.hpf1[1] = self.hpf1[0];
            self.hpf2[1] = self.hpf2[0];
            self.deess_hp[1] = self.deess_hp[0];
            self.lf_boost[1] = self.lf_boost[0];
            self.lf_cut[1] = self.lf_cut[0];
            self.hf_hp[1] = self.hf_hp[0];
            self.mono_synced = false;
        }

        if is_mono {
            for i in 0..n {
                let mut l = left[i];
                l = if l.is_finite() { l.clamp(-IN_CLAMP, IN_CLAMP) } else { 0.0 };

                if !settled { smooth(&mut self.trim_s, self.trim_tgt, self.a_param, 1.0e-7); }
                l *= self.trim_s;
                pk_in = pk_in.max(l.abs());

                if self.hpf_active {
                    let hl = self.hpf2[0].run(&self.c_hpf2, self.hpf1[0].run(&self.c_hpf1, l as f64)) as f32;
                    if !settled { smooth(&mut self.hpf_mix, hpf_tgt, self.a_param, 1.0e-6); }
                    l += (hl - l) * self.hpf_mix;
                }

                let pw = l * l;

                if self.comp_on {
                    self.ms_comp += (2.0 * pw - self.ms_comp) * self.a_comp_det;
                    let e = pow_db(self.ms_comp) + self.drive_db - self.comp_t0_dbfs;
                    let tgt = comp_curve(e);
                    if tgt > self.gr_comp {
                        let d = e - comp_curve_inv(self.gr_comp);
                        let x = d / COMP_ATT_KNEE_DB;
                        let tau = (COMP_ATT_SLOW_S / (1.0 + x * x)).max(COMP_ATT_FAST_S);
                        self.gr_comp += (tgt - self.gr_comp) * (DT / tau);
                    } else {
                        self.gr_comp = (self.gr_comp - self.rel_db_per_sample).max(tgt);
                    }
                } else if self.gr_comp != 0.0 {
                    smooth(&mut self.gr_comp, 0.0, self.a_param, 1.0e-4);
                }

                let deess_tgt = if self.deess_on {
                    let sl = self.deess_hp[0].run(&self.c_deess, l as f64) as f32;
                    self.ms_s += (sl * sl - self.ms_s) * self.a_deess_det;
                    self.ms_f += (pw - self.ms_f) * self.a_deess_det;
                    if (self.ms_s + 1.0e-20) <= (self.ms_f + DEESS_FLOOR_POWER + 1.0e-20) * self.deess_lin_guard {
                        0.0
                    } else {
                        let ratio_db = pow_db(self.ms_s) - pow_db(self.ms_f + DEESS_FLOOR_POWER);
                        ((ratio_db - self.deess_th_db) * DEESS_SLOPE).clamp(0.0, DEESS_MAX_GR_DB)
                    }
                } else { 0.0 };
                if deess_tgt > self.gr_deess {
                    self.gr_deess += (deess_tgt - self.gr_deess) * self.a_deess_att;
                } else if self.gr_deess != 0.0 {
                    self.gr_deess = (self.gr_deess - DEESS_REL_DB_S * DT).max(deess_tgt);
                }

                let exp_tgt = if self.exp_on {
                    self.ms_exp += (2.0 * pw - self.ms_exp) * self.a_exp_det;
                    if self.ms_exp >= self.exp_pow_guard {
                        0.0
                    } else {
                        ((self.exp_th_dbfs - pow_db(self.ms_exp)) * self.exp_ratio_m1).clamp(0.0, EXP_MAX_ATTEN_DB)
                    }
                } else { 0.0 };
                if exp_tgt > self.gr_exp {
                    let d = exp_tgt - self.gr_exp;
                    let rate = EXP_REL_DB_S * (1.0 + d / EXP_TRANS_DB) * DT;
                    self.gr_exp = (self.gr_exp + rate).min(exp_tgt);
                } else if self.gr_exp != 0.0 {
                    smooth(&mut self.gr_exp, exp_tgt, self.a_exp_open, 1.0e-5);
                }

                if !settled {
                    smooth(&mut self.out_db_s, self.out_db_tgt, self.a_param, 1.0e-5);
                    smooth(&mut self.makeup_s, makeup_tgt, self.a_param, 1.0e-5);
                }
                let gain_db = self.out_db_s + self.makeup_s - self.gr_comp - self.gr_deess - self.gr_exp;
                if gain_db != 0.0 {
                    l *= (gain_db * DB_LN).exp();
                }

                if self.lf_active {
                    let wl = self.lf_cut[0].run(&self.c_lf_cut, self.lf_boost[0].run(&self.c_lf_boost, l as f64)) as f32;
                    if !settled { smooth(&mut self.lf_mix, lf_tgt, self.a_param, 1.0e-6); }
                    l += (wl - l) * self.lf_mix;
                }

                if hf_run {
                    let hl = self.hf_hp[0].run(&self.c_hf, l as f64) as f32;
                    self.hf_ms_hp += (hl * hl - self.hf_ms_hp) * self.a_hf_det;
                    self.hf_ms_full += (l * l - self.hf_ms_full) * self.a_hf_det;
                    let gi = hf_g0 + hf_step * (i + 1) as f32;
                    l += gi * hl;
                }

                l = safety_clip(l);
                pk_out = pk_out.max(l.abs());
                left[i] = l;
            }
            right[..n].copy_from_slice(&left[..n]);
        } else {
            for i in 0..n {
                let mut l = left[i];
                let mut r = right[i];
                l = if l.is_finite() { l.clamp(-IN_CLAMP, IN_CLAMP) } else { 0.0 };
                r = if r.is_finite() { r.clamp(-IN_CLAMP, IN_CLAMP) } else { 0.0 };

                // ---- trim ----
                if !settled { smooth(&mut self.trim_s, self.trim_tgt, self.a_param, 1.0e-7); }
                l *= self.trim_s;
                r *= self.trim_s;
                pk_in = pk_in.max(l.abs()).max(r.abs());

                // ---- HPF (crossfaded toggle) ----
                if self.hpf_active {
                    let hl = self.hpf2[0].run(&self.c_hpf2, self.hpf1[0].run(&self.c_hpf1, l as f64)) as f32;
                    let hr = self.hpf2[1].run(&self.c_hpf2, self.hpf1[1].run(&self.c_hpf1, r as f64)) as f32;
                    if !settled { smooth(&mut self.hpf_mix, hpf_tgt, self.a_param, 1.0e-6); }
                    l += (hl - l) * self.hpf_mix;
                    r += (hr - r) * self.hpf_mix;
                }

                // ---- detectors (pre-VCA, stereo linked) ----
                let pw = (l * l).max(r * r);

                // Compressor: level + DRIVE into a fixed threshold.
                if self.comp_on {
                    self.ms_comp += (2.0 * pw - self.ms_comp) * self.a_comp_det;
                    let e = pow_db(self.ms_comp) + self.drive_db - self.comp_t0_dbfs;
                    let tgt = comp_curve(e);
                    if tgt > self.gr_comp {
                        // Program dependence keys on the LEVEL increase: how far the detector level
                        // is above the level the current GR corresponds to (inverse knee curve).
                        let d = e - comp_curve_inv(self.gr_comp);
                        let x = d / COMP_ATT_KNEE_DB;
                        let tau = (COMP_ATT_SLOW_S / (1.0 + x * x)).max(COMP_ATT_FAST_S);
                        self.gr_comp += (tgt - self.gr_comp) * (DT / tau);
                    } else {
                        self.gr_comp = (self.gr_comp - self.rel_db_per_sample).max(tgt);
                    }
                } else if self.gr_comp != 0.0 {
                    smooth(&mut self.gr_comp, 0.0, self.a_param, 1.0e-4);
                }

                // De-esser: HP'd copy vs full band (level independent), wideband reduction.
                let deess_tgt = if self.deess_on {
                    let sl = self.deess_hp[0].run(&self.c_deess, l as f64) as f32;
                    let sr = self.deess_hp[1].run(&self.c_deess, r as f64) as f32;
                    self.ms_s += ((sl * sl).max(sr * sr) - self.ms_s) * self.a_deess_det;
                    self.ms_f += (pw - self.ms_f) * self.a_deess_det;
                    if (self.ms_s + 1.0e-20) <= (self.ms_f + DEESS_FLOOR_POWER + 1.0e-20) * self.deess_lin_guard {
                        0.0
                    } else {
                        let ratio_db = pow_db(self.ms_s) - pow_db(self.ms_f + DEESS_FLOOR_POWER);
                        ((ratio_db - self.deess_th_db) * DEESS_SLOPE).clamp(0.0, DEESS_MAX_GR_DB)
                    }
                } else { 0.0 };
                if deess_tgt > self.gr_deess {
                    self.gr_deess += (deess_tgt - self.gr_deess) * self.a_deess_att;
                } else if self.gr_deess != 0.0 {
                    self.gr_deess = (self.gr_deess - DEESS_REL_DB_S * DT).max(deess_tgt);
                }

                // Expander (full band, pre-drive).
                let exp_tgt = if self.exp_on {
                    self.ms_exp += (2.0 * pw - self.ms_exp) * self.a_exp_det;
                    if self.ms_exp >= self.exp_pow_guard {
                        0.0
                    } else {
                        ((self.exp_th_dbfs - pow_db(self.ms_exp)) * self.exp_ratio_m1).clamp(0.0, EXP_MAX_ATTEN_DB)
                    }
                } else { 0.0 };
                if exp_tgt > self.gr_exp {
                    let d = exp_tgt - self.gr_exp;
                    let rate = EXP_REL_DB_S * (1.0 + d / EXP_TRANS_DB) * DT;
                    self.gr_exp = (self.gr_exp + rate).min(exp_tgt);
                } else if self.gr_exp != 0.0 {
                    smooth(&mut self.gr_exp, exp_tgt, self.a_exp_open, 1.0e-5);
                }

                // ---- the one VCA ----
                if !settled {
                    smooth(&mut self.out_db_s, self.out_db_tgt, self.a_param, 1.0e-5);
                    smooth(&mut self.makeup_s, makeup_tgt, self.a_param, 1.0e-5);
                }
                let gain_db = self.out_db_s + self.makeup_s - self.gr_comp - self.gr_deess - self.gr_exp;
                if gain_db != 0.0 {
                    let g = (gain_db * DB_LN).exp();
                    l *= g;
                    r *= g;
                }

                // ---- LF DETAIL (static bells, crossfaded on/off) ----
                if self.lf_active {
                    let wl = self.lf_cut[0].run(&self.c_lf_cut, self.lf_boost[0].run(&self.c_lf_boost, l as f64)) as f32;
                    let wr = self.lf_cut[1].run(&self.c_lf_cut, self.lf_boost[1].run(&self.c_lf_boost, r as f64)) as f32;
                    if !settled { smooth(&mut self.lf_mix, lf_tgt, self.a_param, 1.0e-6); }
                    l += (wl - l) * self.lf_mix;
                    r += (wr - r) * self.lf_mix;
                }

                // ---- HF DETAIL (program-controlled shelf: y + g * HP1(y)) ----
                if hf_run {
                    let hl = self.hf_hp[0].run(&self.c_hf, l as f64) as f32;
                    let hr = self.hf_hp[1].run(&self.c_hf, r as f64) as f32;
                    self.hf_ms_hp += ((hl * hl).max(hr * hr) - self.hf_ms_hp) * self.a_hf_det;
                    self.hf_ms_full += ((l * l).max(r * r) - self.hf_ms_full) * self.a_hf_det;
                    let gi = hf_g0 + hf_step * (i + 1) as f32;
                    l += gi * hl;
                    r += gi * hr;
                }

                l = safety_clip(l);
                r = safety_clip(r);
                pk_out = pk_out.max(l.abs()).max(r.abs());
                left[i] = l;
                right[i] = r;
            }
        }

        self.hf_g = hf_g1;
        if self.hpf_active && !self.hpf_on && self.hpf_mix == 0.0 {
            self.hpf_active = false;
            self.hpf1 = [Bq::default(); 2];
            self.hpf2 = [Bq::default(); 2];
        }
        if self.lf_active && !self.lf_on && self.lf_mix == 0.0 {
            self.lf_active = false;
            self.lf_boost = [Bq::default(); 2];
            self.lf_cut = [Bq::default(); 2];
        }
        self.flush_states();

        let mt = &self.meters;
        mt.max(m::PK_IN, pk_in);
        mt.max(m::PK_OUT, pk_out);
        mt.store(m::GR_COMP, self.gr_comp);
        mt.store(m::GR_DEESS, self.gr_deess);
        mt.store(m::GR_EXP, self.gr_exp);
        mt.store(m::LED_EXP_BELOW, if self.exp_on && self.gr_exp > EXP_LED_DB { 1.0 } else { 0.0 });
    }
}

// =====================================================================================
// Tests
// =====================================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::SR64;
    use std::f64::consts::PI;

    const BLOCK: usize = 480;
    const SRU: usize = SAMPLE_RATE as usize;

    fn make() -> (BroadcastStrip, Arc<ParamBank>, Arc<MeterBank>) {
        let pb = ParamBank::new(&BROADCAST_PARAMS);
        let mb = MeterBank::new(&BROADCAST_METERS);
        (BroadcastStrip::new(pb.clone(), mb.clone()), pb, mb)
    }

    fn all_off(pb: &ParamBank) {
        pb.set(p::IN_TRIM, 0.0);
        pb.set(p::HPF, 0.0);
        pb.set(p::DRIVE, 0.0);
        pb.set(p::DEESS_THRESH, 0.0);
        pb.set(p::LF_DETAIL, 0.0);
        pb.set(p::HF_DETAIL, 0.0);
        pb.set(p::EXP_THRESH, BROADCAST_PARAMS[p::EXP_THRESH].min);
        pb.set(p::OUTPUT, 0.0);
    }

    struct Lcg(u64);
    impl Lcg {
        fn unit(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 40) as f32) / ((1u64 << 24) as f32)
        }
        fn bi(&mut self) -> f32 { self.unit() * 2.0 - 1.0 }
    }

    fn db(x: f32) -> f32 { 20.0 * x.max(1e-12).log10() }
    fn amp(dbfs: f32) -> f32 { 10f32.powf(dbfs / 20.0) }

    fn sine(f: f32, a: f32, secs: f32) -> Vec<f32> {
        let n = (secs * SR) as usize;
        (0..n).map(|i| a * (2.0 * std::f64::consts::PI * f as f64 * i as f64 / SR64).sin() as f32).collect()
    }

    /// Runs mono material (L=R) through fx in BLOCK chunks; calls `per_block` after each block.
    fn run_mono(fx: &mut BroadcastStrip, x: &[f32], mut per_block: impl FnMut()) -> Vec<f32> {
        let mut out = Vec::with_capacity(x.len());
        for c in x.chunks(BLOCK) {
            let mut l = c.to_vec();
            let mut r = c.to_vec();
            fx.process(&mut l, &mut r);
            out.extend_from_slice(&l);
            per_block();
        }
        out
    }

    fn rms(x: &[f32]) -> f32 { (x.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / x.len() as f64).sqrt() as f32 }

    /// Single-bin DFT amplitude of `f` over `x` (use whole-second windows with integer f).
    fn tone_amp(x: &[f32], f: f32) -> f32 {
        let w = 2.0 * std::f64::consts::PI * f as f64 / SR64;
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (i, &s) in x.iter().enumerate() {
            let ph = w * i as f64;
            re += s as f64 * ph.cos();
            im -= s as f64 * ph.sin();
        }
        (2.0 * (re * re + im * im).sqrt() / x.len() as f64) as f32
    }

    fn tail(x: &[f32], secs: f32) -> &[f32] { &x[x.len() - (secs * SR) as usize..] }

    /// Speech-like test material: sawtooth-ish voiced syllables (varying pitch and level)
    /// with gaps, normalised so the sample peak is `peak_dbfs`.
    fn speech_like(secs: f32, peak_dbfs: f32, seed: u64) -> Vec<f32> {
        let n = (secs * SR) as usize;
        let mut v = vec![0.0f32; n];
        let mut rng = Lcg(seed);
        let mut t = 0usize;
        let mut ph = 0.0f64;
        while t < n {
            let syl = ((0.12 + 0.18 * rng.unit()) * SR) as usize;
            let gap = ((0.03 + 0.12 * rng.unit()) * SR) as usize;
            let a = 0.35 + 0.65 * rng.unit();
            let f0 = 100.0 + 60.0 * rng.unit() as f64;
            for k in 0..syl {
                if t + k >= n { break; }
                let env = (std::f32::consts::PI * k as f32 / syl as f32).sin().powi(2);
                ph += f0 / SR64;
                let mut s = 0.0f64;
                for h in 1..=14 { s += (2.0 * PI * h as f64 * ph).sin() / h as f64; }
                v[t + k] = a * env * (s as f32 + 0.05 * rng.bi());
            }
            t += syl + gap;
        }
        let pk = v.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        let g = amp(peak_dbfs) / pk;
        v.iter_mut().for_each(|x| *x *= g);
        v
    }

    #[test]
    fn broadcast_default_output_trims_drive_makeup() {
        assert_eq!(BROADCAST_PARAMS[p::OUTPUT].default, -6.0);
        // tests that need unity gain set OUTPUT explicitly (all_off)
        let (_fx, pb, _mb) = make();
        assert_eq!(pb.get(p::OUTPUT), -6.0);
        all_off(&pb);
        assert_eq!(pb.get(p::OUTPUT), 0.0);
    }

    #[test]
    fn broadcast_contract_shape() {
        let mut seen = [0usize; p::COUNT];
        for (_, idx) in BROADCAST_SECTIONS.iter() { for &i in idx.iter() { seen[i] += 1; } }
        assert!(seen.iter().all(|&c| c == 1), "each param in exactly one section: {seen:?}");
        let names: Vec<&str> = BROADCAST_SECTIONS.iter().map(|s| s.0).collect();
        assert_eq!(names, ["INPUT", "COMPRESSOR", "DE-ESSER", "ENHANCER", "EXPANDER/GATE", "OUTPUT"]);
        for (i, a) in BROADCAST_PARAMS.iter().enumerate() {
            for b in BROADCAST_PARAMS.iter().skip(i + 1) { assert_ne!(a.id, b.id); }
            assert!(a.default >= a.min && a.default <= a.max, "{}", a.id);
            for v in [a.min, a.default, a.max] { assert!(!(a.format)(v).is_empty()); }
        }
        for want in ["pk:in", "gr:comp", "gr:deess", "gr:exp", "led:exp_below", "pk:out"] {
            assert!(BROADCAST_METERS.contains(&want), "{want}");
        }
        assert_eq!((BROADCAST_PARAMS[p::EXP_THRESH].format)(-20.0), "-20 dBu (-38 dBFS)");
        assert!((density_rate_db_s(4.0) - 5.6).abs() < 0.1);
    }

    // 1.
    #[test]
    fn broadcast_silence_and_hot_noise_are_safe() {
        let (mut fx, _pb, _mb) = make();
        let out = run_mono(&mut fx, &vec![0.0; 3 * SRU], || {});
        assert!(out.iter().all(|v| *v == 0.0), "silence in -> silence out");

        for extreme in [false, true] {
            let (mut fx, pb, _mb) = make();
            if extreme {
                pb.set(p::IN_TRIM, 24.0);
                pb.set(p::OUTPUT, 10.0);
                pb.set(p::HPF, 1.0);
                pb.set(p::DRIVE, 10.0);
                pb.set(p::DENSITY, 10.0);
                pb.set(p::LF_DETAIL, 10.0);
                pb.set(p::HF_DETAIL, 10.0);
                pb.set(p::DEESS_THRESH, 10.0);
                pb.set(p::EXP_THRESH, 15.0);
                pb.set(p::EXP_RATIO, 10.0);
            }
            let mut rng = Lcg(7);
            let x: Vec<f32> = (0..3 * SRU).map(|_| 4.0 * rng.bi()).collect();
            let out = run_mono(&mut fx, &x, || {});
            assert!(out.iter().all(|v| v.is_finite() && v.abs() <= 4.0), "extreme={extreme}");
        }

        // Non-finite input must not poison the state.
        let (mut fx, _pb, _mb) = make();
        let mut l = vec![f32::NAN; BLOCK];
        let mut r = vec![f32::INFINITY; BLOCK];
        fx.process(&mut l, &mut r);
        assert!(l.iter().chain(&r).all(|v| v.is_finite()));
        let out = run_mono(&mut fx, &sine(1000.0, 0.1, 1.0), || {});
        assert!(out.iter().all(|v| v.is_finite()));
        assert!(rms(tail(&out, 0.5)) > 0.01);
    }

    fn settle_gr(drive: f32, level_dbfs: f32) -> (f32, f32) {
        let (mut fx, pb, mb) = make();
        all_off(&pb);
        pb.set(p::DRIVE, drive);
        let x = sine(1000.0, amp(level_dbfs), 8.0);
        let out = run_mono(&mut fx, &x, || {});
        let gain_db = db(rms(tail(&out, 1.0))) - db(rms(tail(&x, 1.0)));
        (mb.load(m::GR_COMP), gain_db)
    }

    // 2.
    #[test]
    fn broadcast_static_compressor_curve() {
        let drive = 6.0;
        let g = drive_gain_db(drive);
        let t_eff = COMP_T0_DBU + DBU_TO_DBFS - g; // -40 dBFS
        let mut prev = -1.0f32;
        for k in 0..=8 {
            let lvl = t_eff - 40.0 + 5.0 * k as f32;
            let (gr, gain) = settle_gr(drive, lvl);
            assert!(gr > prev, "GR monotonic: {lvl} dBFS -> {gr} (prev {prev})");
            assert!((gain - (g - gr)).abs() < 0.3, "meter matches output: gain {gain}, g-gr {}", g - gr);
            if k == 0 { assert!(gr < 0.2, "~0 GR well below threshold, got {gr}"); }
            prev = gr;
        }
        let (gr20, out20) = settle_gr(drive, t_eff + 20.0);
        let (gr30, out30) = settle_gr(drive, t_eff + 30.0);
        let ratio = 10.0 / (out30 + 10.0 - out20);
        eprintln!("static curve: GR(T+20) {gr20:.2} dB, GR(T+30) {gr30:.2} dB, ratio {ratio:.2}:1");
        assert!(gr30 < COMP_MAX_GR_DB);
        assert!(ratio > 4.0, "ratio above T+20 = {ratio}:1 (gr {gr20} -> {gr30})");
    }

    // 3.
    #[test]
    fn broadcast_drive_makeup() {
        for drive in [3.0f32, 5.0] {
            let (gr, gain) = settle_gr(drive, -80.0);
            let g = drive_gain_db(drive);
            assert!(gr < 0.1);
            assert!((gain - g).abs() < 0.5, "drive {drive}: gain {gain} dB vs G {g} dB");
        }
    }

    // 4.
    #[test]
    fn broadcast_expander_keyed_pre_drive() {
        let run = |lvl: f32, drive: f32| {
            let (mut fx, pb, mb) = make();
            all_off(&pb);
            pb.set(p::EXP_THRESH, -20.0); // -38 dBFS
            pb.set(p::DRIVE, drive);
            let x = sine(1000.0, amp(lvl), 3.0);
            let out = run_mono(&mut fx, &x, || {});
            (mb.load(m::GR_EXP), mb.load(m::LED_EXP_BELOW), db(rms(tail(&out, 0.5))) - db(rms(tail(&x, 0.5))))
        };
        let (gr_lo, led_lo, gain_lo) = run(-55.0, 0.0);
        assert!(gr_lo > 6.0 && led_lo == 1.0, "below threshold attenuated: {gr_lo} dB");
        assert!((gain_lo + gr_lo).abs() < 0.3, "output drop {gain_lo} matches meter {gr_lo}");
        let (gr_hi, led_hi, gain_hi) = run(-20.0, 0.0);
        assert!(gr_hi < 0.1 && led_hi == 0.0 && gain_hi.abs() < 0.1, "above threshold untouched: {gr_hi}");
        let (gr_drv, _, _) = run(-55.0, 8.0);
        assert!((gr_drv - gr_lo).abs() < 0.05, "DRIVE must not change expander: {gr_lo} vs {gr_drv}");
    }

    // 5.
    #[test]
    fn broadcast_deesser() {
        let setup = || {
            let (fx, pb, mb) = make();
            all_off(&pb);
            pb.set(p::DEESS_FREQ, 4000.0);
            pb.set(p::DEESS_THRESH, 10.0);
            (fx, pb, mb)
        };
        // 7 kHz burst -> reduction.
        let (mut fx, _pb, mb) = setup();
        let x = sine(7000.0, amp(-20.0), 1.0);
        run_mono(&mut fx, &x, || {});
        let gr7k = mb.load(m::GR_DEESS);
        assert!(gr7k > 1.0, "7k: {gr7k}");
        // 200 Hz at the same level -> ~0 (measured after onset).
        let (mut fx, _pb, mb) = setup();
        let x = sine(200.0, amp(-20.0), 1.0);
        let mut late = 0.0f32;
        let mut blk = 0;
        run_mono(&mut fx, &x, || { blk += 1; if blk > 20 { late = late.max(mb.load(m::GR_DEESS)); } });
        assert!(late < 0.2, "200 Hz de-ess GR {late}");
        // Wideband: 200 Hz content drops while a 7 kHz burst is present.
        let (mut fx, _pb, _mb) = setup();
        let lo = sine(200.0, amp(-20.0), 4.0);
        let hi = sine(7000.0, amp(-20.0), 4.0);
        let x: Vec<f32> = lo.iter().zip(&hi).enumerate().map(|(i, (a, b))| a + if i >= 2 * SRU { *b } else { 0.0 }).collect();
        let out = run_mono(&mut fx, &x, || {});
        let before = tone_amp(&out[SRU..2 * SRU], 200.0);
        let during = tone_amp(&out[3 * SRU..4 * SRU], 200.0);
        eprintln!("de-esser: 7k GR {gr7k:.2} dB; 200 Hz before {:.2} dB, during burst {:.2} dB", db(before), db(during));
        assert!(db(before) - db(during) > 1.0, "200 Hz before {} dB, during burst {} dB", db(before), db(during));
    }

    // 5b. Default preset on a sibilant-like signal (HP'd noise over a weaker voiced component):
    // ~1-3 dB of de-ess reduction.
    #[test]
    fn broadcast_deesser_default_sibilant() {
        let (mut fx, pb, mb) = make();
        all_off(&pb);
        pb.set(p::DEESS_THRESH, BROADCAST_PARAMS[p::DEESS_THRESH].default);
        let c = Coefs::hp2(5000.0, std::f64::consts::FRAC_1_SQRT_2);
        let mut bq = Bq::default();
        let mut rng = Lcg(99);
        let voiced = sine(150.0, amp(-34.0), 2.0);
        let x: Vec<f32> = voiced.iter().map(|v| v + amp(-18.0) * bq.run(&c, rng.bi() as f64) as f32).collect();
        let mut grs = Vec::new();
        let mut blk = 0;
        run_mono(&mut fx, &x, || { blk += 1; if blk > 20 { grs.push(mb.load(m::GR_DEESS)); } });
        let avg = grs.iter().sum::<f32>() / grs.len() as f32;
        eprintln!("de-esser default on sibilant: avg GR {avg:.2} dB");
        assert!((1.0..=3.5).contains(&avg), "default de-ess GR {avg}");
    }

    // 6.
    #[test]
    fn broadcast_all_off_is_identity() {
        let (mut fx, pb, _mb) = make();
        all_off(&pb);
        let x = speech_like(3.0, -6.0, 3);
        let out = run_mono(&mut fx, &x, || {});
        let skip = SRU / 2;
        let err = out[skip..].iter().zip(&x[skip..]).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(err < 1e-5, "max err {err}");
    }

    // 7.
    #[test]
    fn broadcast_hpf() {
        let resp = |f: f32| {
            let (mut fx, pb, _mb) = make();
            all_off(&pb);
            pb.set(p::HPF, 1.0);
            let x = sine(f, 0.25, 3.0);
            let out = run_mono(&mut fx, &x, || {});
            db(tone_amp(tail(&out, 1.0), f)) - db(tone_amp(tail(&x, 1.0), f))
        };
        let r30 = resp(30.0);
        let r1k = resp(1000.0);
        eprintln!("hpf: 30 Hz {r30:.2} dB, 1 kHz {r1k:.3} dB");
        assert!(r30 <= -12.0, "30 Hz {r30} dB");
        assert!(r1k.abs() < 0.5, "1 kHz {r1k} dB");
    }

    // 8.
    #[test]
    fn broadcast_lf_and_hf_detail() {
        let lf = |f: f32| {
            let (mut fx, pb, _mb) = make();
            all_off(&pb);
            pb.set(p::LF_DETAIL, 10.0);
            let x = sine(f, 0.1, 2.0);
            let out = run_mono(&mut fx, &x, || {});
            db(tone_amp(tail(&out, 1.0), f)) - db(tone_amp(tail(&x, 1.0), f))
        };
        let (g80, g250) = (lf(80.0), lf(250.0));

        let hf = |lo_db: f32, hi_db: f32| {
            let (mut fx, pb, _mb) = make();
            all_off(&pb);
            pb.set(p::HF_DETAIL, 10.0);
            let a = sine(300.0, amp(lo_db), 3.0);
            let b = sine(8000.0, amp(hi_db), 3.0);
            let x: Vec<f32> = a.iter().zip(&b).map(|(a, b)| a + b).collect();
            let out = run_mono(&mut fx, &x, || {});
            db(tone_amp(tail(&out, 1.0), 8000.0)) - db(tone_amp(tail(&x, 1.0), 8000.0))
        };
        let dull = hf(-20.0, -50.0);
        let bright = hf(-50.0, -20.0);
        eprintln!("enhancer: LF10 80 Hz {g80:+.2} dB, 250 Hz {g250:+.2} dB; HF10 8 kHz dull {dull:+.2} dB, bright {bright:+.2} dB");
        assert!(g80 > 5.0, "80 Hz {g80}");
        assert!(g250 < -2.0, "250 Hz {g250}");
        assert!(dull > 3.0, "dull material: 8 kHz +{dull} dB");
        assert!(bright < dull - 3.0, "bright material boosted less: {bright} vs {dull}");
    }

    // 9.
    #[test]
    fn broadcast_param_state_roundtrip() {
        let pb = ParamBank::new(&BROADCAST_PARAMS);
        let vals = [3.5, 1.0, 6.5, 7.0, 6000.0, 4.0, 1.0, 9.0, -35.0, 3.0, -4.5];
        for (i, v) in vals.iter().enumerate() { pb.set(i, *v); }
        let bytes = pb.to_bytes(BROADCAST_MAGIC);
        let pb2 = ParamBank::new(&BROADCAST_PARAMS);
        assert!(pb2.load_bytes(BROADCAST_MAGIC, &bytes));
        for (i, v) in vals.iter().enumerate() { assert_eq!(pb2.get(i), *v, "{}", BROADCAST_PARAMS[i].id); }
        let pb3 = ParamBank::new(&BROADCAST_PARAMS);
        assert!(!pb3.load_bytes(b"SMXOTHER", &bytes));
        assert_eq!(pb3.get(p::DRIVE), BROADCAST_PARAMS[p::DRIVE].default);
    }

    // 10.
    #[test]
    fn broadcast_mono_stays_mono() {
        let (mut fx, pb, _mb) = make();
        pb.set(p::HPF, 1.0);
        let x = speech_like(3.0, -18.0, 11);
        for c in x.chunks(BLOCK) {
            let mut l = c.to_vec();
            let mut r = c.to_vec();
            fx.process(&mut l, &mut r);
            assert_eq!(l, r);
        }
    }

    // 12. No clicks on parameter changes; arbitrary chunk sizes (1..1024).
    #[test]
    fn broadcast_param_changes_are_smooth() {
        let (mut fx, pb, _mb) = make();
        pb.set(p::EXP_THRESH, BROADCAST_PARAMS[p::EXP_THRESH].min);
        let x = sine(90.0, amp(-20.0), 12.0);
        let sizes = [480usize, 1, 37, 1024, 480, 7, 333];
        let events: [(f32, usize, f32); 12] = [
            (1.0, p::LF_DETAIL, 10.0), (2.0, p::LF_DETAIL, 0.0), (3.0, p::HPF, 1.0), (4.0, p::HPF, 0.0),
            (5.0, p::DRIVE, 8.0), (6.0, p::DRIVE, 0.0), (7.0, p::OUTPUT, -12.0), (7.5, p::OUTPUT, 6.0),
            (8.0, p::HF_DETAIL, 10.0), (9.0, p::HF_DETAIL, 0.0), (10.0, p::IN_TRIM, 12.0), (11.0, p::IN_TRIM, -6.0),
        ];
        let mut out = Vec::with_capacity(x.len());
        let (mut pos, mut k, mut ev) = (0usize, 0usize, 0usize);
        while pos < x.len() {
            while ev < events.len() && pos as f32 >= events[ev].0 * SR {
                pb.set(events[ev].1, events[ev].2);
                ev += 1;
            }
            let n = sizes[k % sizes.len()].min(x.len() - pos);
            k += 1;
            let mut l = x[pos..pos + n].to_vec();
            let mut r = l.clone();
            fx.process(&mut l, &mut r);
            assert!(l.iter().all(|v| v.is_finite()));
            out.extend_from_slice(&l);
            pos += n;
        }
        // Second difference vs the local (20 ms) peak: a 90 Hz sine gives ~1.4e-4; a step would
        // give a large fraction of the amplitude.
        let w = (0.02 * SR) as usize;
        let pks: Vec<f32> = out.chunks(w).map(|c| c.iter().fold(1e-6f32, |m, v| m.max(v.abs()))).collect();
        let mut worst = 0.0f32;
        for i in 2..out.len() {
            let b = i / w;
            let pk = pks[b.saturating_sub(1)].max(pks[b]).max(pks[(b + 1).min(pks.len() - 1)]);
            let d2 = (out[i] - 2.0 * out[i - 1] + out[i - 2]).abs() / pk;
            worst = worst.max(d2);
        }
        eprintln!("param-change smoothness: worst |d2|/peak = {worst:.5}");
        assert!(worst < 0.01, "click detected: {worst}");
    }

    // 11. Calibration target: speech peaking at -18 dBFS (0 dBu) through the default preset
    // gives ~3-6 dB of compressor GR.
    #[test]
    fn broadcast_calibration_speech_gr() {
        for seed in [5u64, 17, 42] {
            let (mut fx, _pb, mb) = make();
            let x = speech_like(12.0, -18.0, seed);
            let mut grs = Vec::new();
            let mut blk = 0usize;
            run_mono(&mut fx, &x, || { blk += 1; if blk > 400 { grs.push(mb.load(m::GR_COMP)); } });
            let avg = grs.iter().sum::<f32>() / grs.len() as f32;
            let max = grs.iter().fold(0.0f32, |m, v| m.max(*v));
            eprintln!("calibration (seed {seed}): avg comp GR {avg:.2} dB, max {max:.2} dB");
            assert!((3.0..=6.0).contains(&avg), "seed {seed}: avg GR {avg}");
        }
    }
}
