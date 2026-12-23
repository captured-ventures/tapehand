//! Frozen copy of the pre-bus engine mix path ("v1"), used ONLY by tests as a
//! bit-identity reference while the bus refactor lands: [LegacyDucker] is v1's `MsDucker`
//! and [LegacyEngine::process] is v1's `EngineState::process` minus the input stage (the
//! reference runs input-less channels driven by a generator insert). DO NOT EDIT the DSP in this
//! file: it is the contract the STREAM bus is tested against (see the `property` tests below).
#![allow(dead_code)]

use std::sync::Arc;

use crate::ducker::{m as dm, p as dp, DUCKER_PARAMS};
use crate::params::{MeterBank, ParamBank};
use crate::ChannelId;
use tapehand_core::{AudioEffect, BLOCK_FRAMES, CHANNELS, SAMPLE_RATE};

// =============================================================================================
// v1's crates/engine/src/ducker.rs (MsDucker renamed LegacyDucker), verbatim.

const FS: f64 = 48_000.0;
/// Internal chunk size; longer slices are processed in several chunks.
const MAX_CHUNK: usize = 1024;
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

/// Mid-side voice-band ducker. See the module docs.
pub struct LegacyDucker {
    params: Arc<ParamBank>,
    meters: Arc<MeterBank>,
    generation: u32,
    // --- derived from params (recomputed on generation change only) ---
    enabled: bool,
    depth_db: f32,
    threshold_db: f32,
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
    shelf_lo: Svf,
    shelf_hi: Svf,
    /// Per-sample reduction (dB) for the current chunk.
    r_buf: [f32; MAX_CHUNK],
}

// Compile-time check: the ducker can move to the engine thread.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<LegacyDucker>();
};

impl LegacyDucker {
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
            shelf_lo: Svf::default(),
            shelf_hi: Svf::default(),
            r_buf: [0.0; MAX_CHUNK],
        };
        d.update_params();
        d
    }

    /// Clears all signal state (envelope back at unity, filters silent). Params are kept.
    pub fn reset(&mut self) {
        self.key_hp.clear();
        self.key_lp.clear();
        self.ms = 0.0;
        self.reduction_db = 0.0;
        self.hold_left = 0;
        self.shelf_lo = Svf::default();
        self.shelf_hi = Svf::default();
    }

    /// Current mid voice-band reduction in dB (positive). Same value as the `gr:mid` meter.
    pub fn reduction_db(&self) -> f32 { self.reduction_db }

    fn update_params(&mut self) {
        let pb = &self.params;
        self.generation = pb.generation();
        let get = |i: usize| -> f32 {
            let s = &DUCKER_PARAMS[i];
            let v = pb.get(i);
            if v.is_finite() { v.clamp(s.min, s.max) } else { s.default }
        };
        self.enabled = get(dp::ENABLED) >= 0.5;
        self.depth_db = get(dp::DEPTH);
        self.threshold_db = get(dp::THRESHOLD);
        self.range_db = get(dp::RANGE).max(0.1);
        let lo = get(dp::BAND_LO) as f64;
        let hi = (get(dp::BAND_HI) as f64).max(lo * 2.0).min(0.45 * FS);
        let pi = std::f64::consts::PI;
        self.t_lo = (pi * lo / FS).tan();
        self.t_hi = (pi * hi / FS).tan();
        self.k = 1.0 / SHELF_Q;
        let att_samples = get(dp::ATTACK) as f64 * 1e-3 * FS;
        self.att_coef = (1.0 - (-1.0 / att_samples.max(1.0)).exp()) as f32;
        self.hold_samples = (get(dp::HOLD) as f64 * 1e-3 * FS).round() as u32;
        let rel_samples = (get(dp::RELEASE) as f64 * 1e-3 * FS).max(1.0);
        self.rel_step_db = (self.depth_db.max(MIN_RELEASE_SPAN_DB) as f64 / rel_samples) as f32;
        self.unity_lo = ShelfCoef::high_shelf(self.t_lo, self.k, 1.0, 1.0);
        self.unity_hi = ShelfCoef::high_shelf(self.t_hi, self.k, 1.0, 1.0);
    }

    /// In-place on the bed. `key_l`/`key_r` is the summed mic submix (read-only). All slices are
    /// expected to have the same length (<= 1024 typical); the shortest length is used and longer
    /// blocks are processed in [MAX_CHUNK]-frame chunks.
    pub fn process(&mut self, bed_l: &mut [f32], bed_r: &mut [f32], key_l: &[f32], key_r: &[f32]) {
        let n = bed_l.len().min(bed_r.len()).min(key_l.len()).min(key_r.len());
        if self.params.generation() != self.generation {
            self.update_params();
        }
        let mut peak = 0.0f32;
        let mut start = 0;
        while start < n {
            let end = (start + MAX_CHUNK).min(n);
            peak = peak.max(self.process_chunk(&mut bed_l[start..end], &mut bed_r[start..end], &key_l[start..end], &key_r[start..end]));
            start = end;
        }
        // Once per block: denormal flush + non-finite recovery.
        self.key_hp.sanitize();
        self.key_lp.sanitize();
        flush(&mut self.ms);
        self.shelf_lo.sanitize();
        self.shelf_hi.sanitize();
        if !self.reduction_db.is_finite() { self.reduction_db = 0.0; self.hold_left = 0; }

        let r = self.reduction_db;
        self.meters.store(dm::GR_MID, r);
        self.meters.max(dm::PK_KEY, peak);
        self.meters.store(dm::LED_ACTIVE, if r >= LED_ON_DB { 1.0 } else { 0.0 });
    }

    /// Returns the key's linear peak for the chunk.
    fn process_chunk(&mut self, bed_l: &mut [f32], bed_r: &mut [f32], key_l: &[f32], key_r: &[f32]) -> f32 {
        let n = bed_l.len();
        // ---- pass 1: key detector + ballistics -> per-sample reduction ----
        let mut peak = 0.0f32;
        let mut active = self.reduction_db != 0.0;
        let (thr, range, depth) = (self.threshold_db, self.range_db, self.depth_db);
        let enabled = self.enabled;
        let step = if enabled { self.rel_step_db } else { self.disable_step_db };
        let mut r = self.reduction_db;
        for i in 0..n {
            let (kl, kr) = (key_l[i], key_r[i]);
            peak = peak.max(kl.abs()).max(kr.abs()); // f32::max ignores NaN
            let x = 0.5 * (kl as f64 + kr as f64);
            let y = self.key_lp.tick(self.key_hp.tick(x));
            let mut ms = self.ms + (y * y - self.ms) * self.rms_coef;
            if !(ms < 1e30) || ms < 1e-30 { ms = 0.0; } // NaN/inf/denormal guard
            self.ms = ms;
            let target = if enabled {
                // +3.01 dB: sine-calibrated RMS (a full-scale sine reads 0 dBFS).
                let level = (10.0 * (2.0 * ms + 1e-30).log10()) as f32;
                let u = ((level - thr) / range).clamp(0.0, 1.0);
                depth * u * u * (3.0 - 2.0 * u)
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
            active |= r != 0.0;
        }
        self.reduction_db = r;

        // ---- pass 2: the bed ----
        if !active {
            // Bypass: the bed is untouched (bit-identical). Keep the shelf states warm on the mid
            // with the unity coefficients so a later engage starts from a coherent state.
            for i in 0..n {
                let mid = 0.5 * (bed_l[i] as f64 + bed_r[i] as f64);
                let v = self.shelf_lo.tick(mid, &self.unity_lo);
                self.shelf_hi.tick(v, &self.unity_hi);
            }
            return peak;
        }
        const LN10_40: f64 = std::f64::consts::LN_10 / 40.0;
        const LN10_80: f64 = std::f64::consts::LN_10 / 80.0;
        let mut last_r = f32::NAN;
        let mut c_lo = self.unity_lo;
        let mut c_hi = self.unity_hi;
        for i in 0..n {
            let ri = self.r_buf[i];
            if ri != last_r {
                last_r = ri;
                let rd = ri as f64;
                // Cut shelf at BAND_LO by r dB, boost shelf at BAND_HI by r dB (net: band cut).
                let a = (-rd * LN10_40).exp(); // 10^(-r/40)
                let sa = (-rd * LN10_80).exp(); // sqrt(a)
                c_lo = ShelfCoef::high_shelf(self.t_lo, self.k, a, sa);
                c_hi = ShelfCoef::high_shelf(self.t_hi, self.k, (rd * LN10_40).exp(), (rd * LN10_80).exp());
            }
            let (l, rr) = (bed_l[i] as f64, bed_r[i] as f64);
            let mid = 0.5 * (l + rr);
            let side = 0.5 * (l - rr);
            let mid = self.shelf_hi.tick(self.shelf_lo.tick(mid, &c_lo), &c_hi);
            bed_l[i] = (mid + side) as f32;
            bed_r[i] = (mid - side) as f32;
        }
        peak
    }
}


// =============================================================================================
// Frozen engine mix path (EngineState::process of v1, input stage removed: the reference
// runs input-less channels whose signal comes from an insert). Helpers copied verbatim so later
// edits in lib.rs cannot drift the reference.

pub(crate) struct LegacyChannel {
    pub id: ChannelId,
    pub inserts: Vec<(Box<dyn AudioEffect>, bool)>,
    pub gain: f32,
    pub pan: f32,
    pub mute: bool,
    pub solo: bool,
    pub mic: bool,
    pub duck: bool,
    bed_frac: f32,
    key_frac: f32,
    cur_g: [f32; 2],
    ms: [f32; 2],
    left: Vec<f32>,
    right: Vec<f32>,
}

impl LegacyChannel {
    pub fn new(id: ChannelId) -> Self {
        Self {
            id,
            inserts: Vec::new(),
            gain: 1.0,
            pan: 0.0,
            mute: false,
            solo: false,
            mic: false,
            duck: true,
            bed_frac: 1.0,
            key_frac: 0.0,
            cur_g: [0.0; 2],
            ms: [0.0; 2],
            left: vec![0.0; BLOCK_FRAMES],
            right: vec![0.0; BLOCK_FRAMES],
        }
    }
    #[inline]
    fn bed_target(&self) -> f32 { if !self.mic && self.duck { 1.0 } else { 0.0 } }
    #[inline]
    fn key_target(&self) -> f32 { if self.mic { 1.0 } else { 0.0 } }
    fn snap_route(&mut self) {
        self.bed_frac = self.bed_target();
        self.key_frac = self.key_target();
    }
    fn route_changed(&mut self) {
        if self.cur_g == [0.0, 0.0] { self.snap_route(); }
    }
}

/// The subset of v1's Command that touches the mix path.
pub(crate) enum LegacyCmd {
    Add(LegacyChannel),
    Gain(ChannelId, f32),
    Pan(ChannelId, f32),
    Mute(ChannelId, bool),
    Solo(ChannelId, bool),
    Mic(ChannelId, bool),
    Duck(ChannelId, bool),
    MasterGain(f32),
    MasterMute(bool),
}

pub(crate) struct LegacyEngine {
    pub channels: Vec<LegacyChannel>,
    master_gain: f32,
    master_mute: bool,
    master_cur: f32,
    master_ms: [f32; 2],
    pub mix_l: Vec<f32>,
    pub mix_r: Vec<f32>,
    key_l: Vec<f32>,
    key_r: Vec<f32>,
    direct_l: Vec<f32>,
    direct_r: Vec<f32>,
    ducker: LegacyDucker,
    pub interleaved: Vec<f32>,
    rms_alpha: f32,
    pub master_peak: [f32; 2],
    pub master_peak_pre: [f32; 2],
    pub clipped: u64,
}

impl LegacyEngine {
    pub fn new(params: Arc<ParamBank>, meters: Arc<MeterBank>) -> Self {
        Self {
            channels: Vec::new(),
            master_gain: 1.0,
            master_mute: false,
            master_cur: 1.0,
            master_ms: [0.0; 2],
            mix_l: vec![0.0; BLOCK_FRAMES],
            mix_r: vec![0.0; BLOCK_FRAMES],
            key_l: vec![0.0; BLOCK_FRAMES],
            key_r: vec![0.0; BLOCK_FRAMES],
            direct_l: vec![0.0; BLOCK_FRAMES],
            direct_r: vec![0.0; BLOCK_FRAMES],
            ducker: LegacyDucker::new(params, meters),
            interleaved: vec![0.0; BLOCK_FRAMES * CHANNELS],
            rms_alpha: 1.0 - (-(BLOCK_FRAMES as f32 / SAMPLE_RATE as f32) / RMS_TAU_S).exp(),
            master_peak: [0.0; 2],
            master_peak_pre: [0.0; 2],
            clipped: 0,
        }
    }

    fn ch_mut(&mut self, id: ChannelId) -> Option<&mut LegacyChannel> { self.channels.iter_mut().find(|c| c.id == id) }

    pub fn apply(&mut self, cmd: LegacyCmd) {
        match cmd {
            LegacyCmd::Add(mut ch) => { ch.snap_route(); self.channels.push(ch); }
            LegacyCmd::Gain(id, g) => { if let Some(c) = self.ch_mut(id) { c.gain = g.max(0.0); } }
            LegacyCmd::Pan(id, p) => { if let Some(c) = self.ch_mut(id) { c.pan = p.clamp(-1.0, 1.0); } }
            LegacyCmd::Mute(id, m) => { if let Some(c) = self.ch_mut(id) { c.mute = m; } }
            LegacyCmd::Solo(id, s) => { if let Some(c) = self.ch_mut(id) { c.solo = s; } }
            LegacyCmd::Mic(id, m) => { if let Some(c) = self.ch_mut(id) { c.mic = m; c.route_changed(); } }
            LegacyCmd::Duck(id, d) => { if let Some(c) = self.ch_mut(id) { c.duck = d; c.route_changed(); } }
            LegacyCmd::MasterGain(g) => { self.master_gain = g.max(0.0); }
            LegacyCmd::MasterMute(m) => { self.master_mute = m; }
        }
    }

    /// One block. Leaves the post-clip master in mix_l / mix_r and interleaved.
    pub fn process(&mut self) {
        let n = BLOCK_FRAMES;
        let any_solo = self.channels.iter().any(|c| c.solo);
        self.mix_l.fill(0.0);
        self.mix_r.fill(0.0);
        self.key_l.fill(0.0);
        self.key_r.fill(0.0);
        self.direct_l.fill(0.0);
        self.direct_r.fill(0.0);
        let any_direct = self.channels.iter().any(|c| c.bed_frac != 1.0 || c.bed_target() != 1.0);
        let alpha = self.rms_alpha;

        for ch in self.channels.iter_mut() {
            // input-less channel: the input stage leaves silence
            ch.left.fill(0.0);
            ch.right.fill(0.0);

            // ---- inserts (planar, in place)
            for (fx, bypass) in ch.inserts.iter_mut() {
                if !*bypass {
                    fx.process(&mut ch.left[..n], &mut ch.right[..n]);
                }
            }

            // ---- fader / pan / mute / solo, ramped across the block (no zipper)
            let audible = !ch.mute && (!any_solo || ch.solo);
            let (pl, pr) = pan_gains(ch.pan);
            let tgt = if audible { [ch.gain * pl, ch.gain * pr] } else { [0.0, 0.0] };
            apply_ramp(&mut ch.left, ch.cur_g[0], tgt[0]);
            apply_ramp(&mut ch.right, ch.cur_g[1], tgt[1]);
            ch.cur_g = tgt;

            ch.ms[0] += alpha * (mean_sq(&ch.left) - ch.ms[0]);
            ch.ms[1] += alpha * (mean_sq(&ch.right) - ch.ms[1]);
            let bed_t = ch.bed_target();
            if ch.bed_frac == bed_t {
                if bed_t == 1.0 {
                    add_into(&mut self.mix_l, &mut self.mix_r, &ch.left, &ch.right);
                } else {
                    add_into(&mut self.direct_l, &mut self.direct_r, &ch.left, &ch.right);
                }
            } else {
                ch.bed_frac = crossfade_into(
                    &mut self.mix_l, &mut self.mix_r, &mut self.direct_l, &mut self.direct_r,
                    &ch.left, &ch.right, ch.bed_frac, bed_t,
                );
            }
            let key_t = ch.key_target();
            if ch.key_frac == key_t {
                if key_t == 1.0 { add_into(&mut self.key_l, &mut self.key_r, &ch.left, &ch.right); }
            } else {
                ch.key_frac = fade_into(&mut self.key_l, &mut self.key_r, &ch.left, &ch.right, ch.key_frac, key_t);
            }
        }

        self.ducker.process(&mut self.mix_l, &mut self.mix_r, &self.key_l, &self.key_r);
        if any_direct {
            add_into(&mut self.mix_l, &mut self.mix_r, &self.direct_l, &self.direct_r);
        }

        // ---- master
        let mt = if self.master_mute { 0.0 } else { self.master_gain };
        apply_ramp(&mut self.mix_l, self.master_cur, mt);
        apply_ramp(&mut self.mix_r, self.master_cur, mt);
        self.master_cur = mt;
        self.master_peak_pre = [peak(&self.mix_l), peak(&self.mix_r)];
        let mut clipped = 0u64;
        for i in 0..n {
            let (l, cl) = soft_clip(self.mix_l[i]);
            let (r, cr) = soft_clip(self.mix_r[i]);
            clipped += cl as u64 + cr as u64;
            self.mix_l[i] = l;
            self.mix_r[i] = r;
            self.interleaved[i * 2] = l;
            self.interleaved[i * 2 + 1] = r;
        }
        self.clipped += clipped;
        self.master_peak = [peak(&self.mix_l), peak(&self.mix_r)];
        self.master_ms[0] += alpha * (mean_sq(&self.mix_l) - self.master_ms[0]);
        self.master_ms[1] += alpha * (mean_sq(&self.mix_r) - self.master_ms[1]);
    }
}

const RMS_TAU_S: f32 = 0.3;
const SOFT_CLIP_KNEE: f32 = 0.9;
const ROUTE_FADE_FRAMES: usize = 960;

#[inline]
fn add_into(dl: &mut [f32], dr: &mut [f32], l: &[f32], r: &[f32]) {
    for (d, s) in dl.iter_mut().zip(l) { *d += *s; }
    for (d, s) in dr.iter_mut().zip(r) { *d += *s; }
}

#[inline]
fn route_step(f: f32, target: f32) -> f32 {
    const STEP: f32 = 1.0 / ROUTE_FADE_FRAMES as f32;
    let f = if target > f { f + STEP } else { f - STEP };
    if (target - f).abs() <= 0.5 * STEP { target } else { f }
}

fn crossfade_into(
    al: &mut [f32], ar: &mut [f32], bl: &mut [f32], br: &mut [f32],
    l: &[f32], r: &[f32], mut f: f32, target: f32,
) -> f32 {
    let n = l.len().min(r.len()).min(al.len()).min(ar.len()).min(bl.len()).min(br.len());
    for i in 0..n {
        f = route_step(f, target);
        let g = 1.0 - f;
        al[i] += l[i] * f;
        ar[i] += r[i] * f;
        bl[i] += l[i] * g;
        br[i] += r[i] * g;
    }
    f
}

fn fade_into(dl: &mut [f32], dr: &mut [f32], l: &[f32], r: &[f32], mut f: f32, target: f32) -> f32 {
    let n = l.len().min(r.len()).min(dl.len()).min(dr.len());
    for i in 0..n {
        f = route_step(f, target);
        dl[i] += l[i] * f;
        dr[i] += r[i] * f;
    }
    f
}

#[inline]
fn peak(x: &[f32]) -> f32 { x.iter().fold(0.0f32, |m, v| m.max(v.abs())) }
#[inline]
fn mean_sq(x: &[f32]) -> f32 { x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32 }

#[inline]
fn apply_ramp(x: &mut [f32], from: f32, to: f32) {
    if from == to {
        if to != 1.0 { for v in x.iter_mut() { *v *= to; } }
        return;
    }
    let step = (to - from) / x.len() as f32;
    let mut g = from;
    for v in x.iter_mut() {
        g += step;
        *v *= g;
    }
}

pub(crate) fn pan_gains(pan: f32) -> (f32, f32) {
    let th = (pan.clamp(-1.0, 1.0) + 1.0) * std::f32::consts::FRAC_PI_4;
    let s2 = std::f32::consts::SQRT_2;
    ((s2 * th.cos()).min(1.0), (s2 * th.sin()).min(1.0))
}

#[inline]
fn soft_clip(x: f32) -> (f32, bool) {
    let a = x.abs();
    if a <= SOFT_CLIP_KNEE || !a.is_finite() {
        return (if a.is_finite() { x } else { 0.0 }, false);
    }
    let room = 1.0 - SOFT_CLIP_KNEE;
    let y = SOFT_CLIP_KNEE + room * ((a - SOFT_CLIP_KNEE) / room).tanh();
    (y.copysign(x), true)
}

// =============================================================================================
#[cfg(test)]
mod property {
    //! The STREAM output of the live engine must stay bit-identical to the frozen v1 mix
    //! path for any mix of channel / ducker / master operations (SoloMode::InPlace).
    use super::*;
    use crate::{Channel, ChannelShared, Command, EngineShared, EngineState};
    use crate::ducker::{MsDucker, DUCKER_METERS};

    /// xorshift64*
    pub(crate) struct Rng(pub u64);
    impl Rng {
        pub fn next_u64(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        /// Uniform in [0, 1).
        pub fn f(&mut self) -> f32 { (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32 }
        pub fn below(&mut self, n: usize) -> usize { (self.next_u64() % n as u64) as usize }
        pub fn chance(&mut self, p: f32) -> bool { self.f() < p }
    }

    /// Two-tone generator (L and R differ, so the mid/side paths both carry signal); overwrites
    /// whatever the channel had.
    pub(crate) struct Gen2 { fl: f64, fr: f64, al: f32, ar: f32, n: u64 }
    impl AudioEffect for Gen2 {
        fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
            let w = 2.0 * std::f64::consts::PI / SAMPLE_RATE as f64;
            for (x, y) in l.iter_mut().zip(r.iter_mut()) {
                let t = self.n as f64 * w;
                *x = (self.al as f64 * (self.fl * t).sin()) as f32;
                *y = (self.ar as f64 * (self.fr * t).sin() + 0.3 * self.al as f64 * (self.fl * t).sin()) as f32;
                self.n += 1;
            }
        }
    }

    fn gen(rng: &mut Rng) -> (f64, f64, f32, f32) {
        let fl = 80.0 + 4000.0 * rng.f() as f64;
        let fr = 80.0 + 4000.0 * rng.f() as f64;
        // mostly moderate, sometimes hot (exercises the soft clip)
        let hot = if rng.chance(0.2) { 1.5 } else { 0.4 };
        (fl, fr, hot * rng.f(), hot * rng.f())
    }

    /// Hook for extra (non-Stream) operations the new engine gets at each block: they must not
    /// change the Stream output.
    pub(crate) type Extra = fn(&mut Rng, &mut EngineState, &[ChannelId], usize);

/// How much of the interesting state space a run touched (asserted non-zero over the suite).
    #[derive(Default, Debug, Clone, Copy)]
    pub(crate) struct Coverage {
        pub ducking_blocks: u32,
        pub releases_to_zero: u32,
        pub route_fade_blocks: u32,
        pub solo_blocks: u32,
        pub clipped_samples: u64,
        pub master_ramps: u32,
        pub disabled_blocks: u32,
    }
    impl Coverage {
        pub fn add(&mut self, o: Coverage) {
            self.ducking_blocks += o.ducking_blocks;
            self.releases_to_zero += o.releases_to_zero;
            self.route_fade_blocks += o.route_fade_blocks;
            self.solo_blocks += o.solo_blocks;
            self.clipped_samples += o.clipped_samples;
            self.master_ramps += o.master_ramps;
            self.disabled_blocks += o.disabled_blocks;
        }
        pub fn assert_all(&self) {
            let c = self;
            assert!(c.ducking_blocks > 0 && c.releases_to_zero > 0 && c.route_fade_blocks > 0 && c.solo_blocks > 0
                && c.clipped_samples > 0 && c.master_ramps > 0 && c.disabled_blocks > 0, "coverage hole: {c:?}");
        }
    }

    /// `cue`: the live engine runs in SoloMode::Cue and gets the SOLO operations alone (the
    /// reference gets none): a cue must never change STREAM.
    pub(crate) fn run_case(seed: u64, blocks: usize, extra: Option<Extra>, cue: bool) -> Coverage {
        let mut cov = Coverage::default();
        let mut rng = Rng(seed);
        let lp = ParamBank::new(&crate::ducker::DUCKER_PARAMS);
        let np = ParamBank::new(&crate::ducker::DUCKER_PARAMS);
        let (lm, nm) = (MeterBank::new(&DUCKER_METERS), MeterBank::new(&DUCKER_METERS));
        let mut legacy = LegacyEngine::new(lp.clone(), lm.clone());
        let mut st = EngineState::new(MsDucker::new(np.clone(), nm.clone()));
        let shared = EngineShared::default();
        if cue { assert!(st.apply(Command::SetSoloMode(crate::SoloMode::Cue)).is_none()); }
        let n_ch = 1 + rng.below(8);
        let mut ids = Vec::new();
        for i in 0..n_ch {
            let id = ChannelId(i as u32 + 1);
            ids.push(id);
            let (fl, fr, al, ar) = gen(&mut rng);
            let mut lc = LegacyChannel::new(id);
            lc.inserts.push((Box::new(Gen2 { fl, fr, al, ar, n: 0 }), false));
            let mut nc = Channel::new(id, Arc::new(ChannelShared::default()));
            // some strips are built with flags already set (session restore path)
            if rng.chance(0.3) { lc.mic = true; nc.mic = true; }
            if rng.chance(0.2) { lc.duck = false; nc.duck = false; }
            legacy.apply(LegacyCmd::Add(lc));
            assert!(st.apply(Command::AddChannel(Box::new(nc))).is_none());
            assert!(st.apply(Command::InsertEffect(id, 0, Box::new(Gen2 { fl, fr, al, ar, n: 0 }))).is_none());
        }
        for b in 0..blocks {
            // a few random operations at random blocks
            let ops = if rng.chance(0.15) { 1 + rng.below(3) } else { 0 };
            for _ in 0..ops {
                let id = ids[rng.below(ids.len())];
                match rng.below(10) {
                    0 | 1 => { let g = 4.0 * rng.f() * rng.f(); legacy.apply(LegacyCmd::Gain(id, g)); st.apply(Command::SetGain(id, g)); }
                    2 => { let p = 2.0 * rng.f() - 1.0; legacy.apply(LegacyCmd::Pan(id, p)); st.apply(Command::SetPan(id, p)); }
                    3 => { let m = rng.chance(0.3); legacy.apply(LegacyCmd::Mute(id, m)); st.apply(Command::SetMute(id, m)); }
                    4 => { let s = rng.chance(0.25); if !cue { legacy.apply(LegacyCmd::Solo(id, s)); } st.apply(Command::SetSolo(id, s)); }
                    5 => { let m = rng.chance(0.4); legacy.apply(LegacyCmd::Mic(id, m)); st.apply(Command::SetMic(id, m)); }
                    6 => { let d = rng.chance(0.7); legacy.apply(LegacyCmd::Duck(id, d)); st.apply(Command::SetDuck(id, d)); }
                    7 => { let g = 2.0 * rng.f(); legacy.apply(LegacyCmd::MasterGain(g)); st.apply(Command::MasterGain(g)); }
                    8 => { let m = rng.chance(0.2); legacy.apply(LegacyCmd::MasterMute(m)); st.apply(Command::MasterMute(m)); }
                    _ => {
                        let i = rng.below(crate::ducker::p::COUNT);
                        let v = if i == crate::ducker::p::ENABLED { if rng.chance(0.8) { 1.0 } else { 0.0 } } else { crate::ducker::DUCKER_PARAMS[i].from_norm(rng.f()) };
                        lp.set(i, v);
                        np.set(i, v);
                    }
                }
            }
            if let Some(x) = extra { x(&mut rng, &mut st, &ids, b); }
            let prev_r = legacy.ducker.reduction_db();
            let prev_master = legacy.master_cur;
            if st.channels.iter().any(|c| c.solo) { cov.solo_blocks += 1; }
            if legacy.channels.iter().any(|c| (c.bed_frac != 0.0 && c.bed_frac != 1.0) || (c.key_frac != 0.0 && c.key_frac != 1.0)
                || c.bed_frac != c.bed_target() || c.key_frac != c.key_target()) { cov.route_fade_blocks += 1; }
            if lp.get(crate::ducker::p::ENABLED) < 0.5 { cov.disabled_blocks += 1; }
            legacy.process();
            let r = legacy.ducker.reduction_db();
            if r != 0.0 { cov.ducking_blocks += 1; }
            if prev_r != 0.0 && r == 0.0 { cov.releases_to_zero += 1; }
            if legacy.master_cur != prev_master { cov.master_ramps += 1; }
            st.process(&shared);
            for i in 0..BLOCK_FRAMES {
                assert_eq!(st.mix_l[i].to_bits(), legacy.mix_l[i].to_bits(), "seed {seed:#x} block {b} L[{i}]: {} vs {}", st.mix_l[i], legacy.mix_l[i]);
                assert_eq!(st.mix_r[i].to_bits(), legacy.mix_r[i].to_bits(), "seed {seed:#x} block {b} R[{i}]: {} vs {}", st.mix_r[i], legacy.mix_r[i]);
            }
            assert!(st.interleaved.iter().zip(&legacy.interleaved).all(|(a, b)| a.to_bits() == b.to_bits()), "seed {seed:#x} block {b}: interleaved");
            assert_eq!(shared.clipped_samples.load(std::sync::atomic::Ordering::Relaxed), legacy.clipped, "seed {seed:#x} block {b}: clip count");
            for k in [dm::GR_MID, dm::LED_ACTIVE] {
                assert_eq!(nm.load(k).to_bits(), lm.load(k).to_bits(), "seed {seed:#x} block {b}: ducker meter {k}");
            }
        }
        cov.clipped_samples = legacy.clipped;
        cov
    }

    /// 8 seeds x 1500 blocks (15 s each) of random channel / ducker / master operations.
    #[test]
    fn legacy_stream_bit_identical_random_ops() {
        let mut cov = Coverage::default();
        for k in 0..8u64 {
            cov.add(run_case(0x9E37_79B9_7F4A_7C15 ^ (k * 0x1000_0001), 1500, None, false));
        }
        eprintln!("coverage: {cov:?}");
        cov.assert_all();
    }

    /// Random operations on the non-Stream buses (sends, taps, bus on/off / gain / mute / duck,
    /// listen, send and bus glides): none of them may change STREAM.
    fn bus_ops(rng: &mut Rng, st: &mut EngineState, ids: &[ChannelId], _block: usize) {
        use crate::{BusId, GlideParam, Listen, SendTap, MAX_BUSES};
        if !rng.chance(0.2) { return; }
        let bus = BusId(1 + rng.below(MAX_BUSES - 1) as u8);
        let ch = ids[rng.below(ids.len())];
        let tap = [SendTap::Input, SendTap::PreFader, SendTap::PostFader][rng.below(3)];
        let cmd = match rng.below(9) {
            0 => Command::SetBusActive(bus, rng.chance(0.8)),
            1 | 2 => Command::SetSend { ch, bus, gain: 2.0 * rng.f(), mute: rng.chance(0.2), tap },
            3 => Command::SetBusGain(bus, 2.0 * rng.f()),
            4 => Command::SetBusMute(bus, rng.chance(0.3)),
            5 => Command::SetBusDucked(bus, rng.chance(0.5)),
            6 => Command::SetListen(bus, if rng.chance(0.5) { Listen::Own } else { Listen::Bus(BusId(rng.below(bus.index() + 1) as u8)) }),
            7 => Command::Glide { ch, bus, param: GlideParam::Gain, target: 2.0 * rng.f(), frames: rng.below(3000) as u32 },
            _ => Command::BusGlide { bus, target: 2.0 * rng.f(), frames: rng.below(3000) as u32 },
        };
        assert!(st.apply(cmd).is_none());
    }

    /// The same, with every other bus running and changing underneath.
    #[test]
    fn legacy_stream_bit_identical_with_bus_ops() {
        let mut cov = Coverage::default();
        for k in 0..6u64 {
            cov.add(run_case(0x2545_F491_4F6C_DD1D ^ (k * 0x3000_0007), 1500, Some(bus_ops), false));
        }
        eprintln!("coverage: {cov:?}");
        cov.assert_all();
    }

    /// Cue mode: SOLO only feeds the MONITOR cue; STREAM equals the reference that never saw a
    /// solo, bit for bit.
    #[test]
    fn legacy_stream_bit_identical_in_cue_mode() {
        let mut cov = Coverage::default();
        for k in 0..6u64 {
            cov.add(run_case(0x1234_5678_9ABC_DEF1 ^ (k * 0x5000_000B), 1500, Some(bus_ops), true));
        }
        eprintln!("coverage: {cov:?}");
        cov.assert_all();
    }
}
