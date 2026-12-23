//! "Voice Clean": built-in voice noise removal (RNNoise, via the pure-Rust \`nnnoiseless\` port).
//!
//! The numbers in this file come from benchmarks and listening tests that aren't in this repo.
//!
//! Signal flow (all of it runs per internal 480-sample frame; [AudioEffect::process] is a thin FIFO
//! adapter around [VoiceClean::run_frame]):
//!
//! \`\`\`text
//! in -> sanitize (non-finite -> 0, clamp +-4.0) --+--> x32768 -> RNNoise L --+--> /32768 = wet
//!                                                |    (R: own state, or a  |
//!                                                |     copy of L, below)   |
//!                                                +--> 480-sample delay ----+--> dry_d
//!
//!   proc = ((1 - g) * wet + g * dry_d) * gate        g    = 10^(-LIMIT/20)  (0 at the "inf" stop)
//!   out  = (1 - en) * dry_d + en * proc              gate = VAD gate gain (1 when the gate is OFF)
//!                                                    en   = ENABLE crossfade 0..1 (20 ms)
//! \`\`\`
//!
//! REDUCTION LIMIT math: RNNoise applies real-valued (zero-phase) band gains \`h\` in 0..1, so wet is
//! (per band) \`h * dry_d\`, and the blend gives a per-band gain of \`(1 - g) * h + g\`, which always
//! lies in \`g..1\`: the reduction can never exceed LIMIT, speech (h ~ 1) passes at unity, 0 dB is
//! exactly the delayed dry signal and "inf" is exactly the denoiser output. The brief's
//! \`wet + g * dry_d\` form was NOT used: it is +6 dB on speech at LIMIT 0 and about +0.5 dB at the
//! 24 dB default. On noise-only input the measured reduction is \`-20*log10((1-g)*h + g)\`, i.e.
//! slightly LESS than LIMIT when RNNoise's own reduction \`h\` is not far below \`g\`.
//!
//! Latency: RNNoise's overlap-add output for frame k reconstructs input frame k-1, so the wet path
//! is exactly 480 samples late; the dry path is the previous sanitized input frame, so dry and wet
//! are sample-aligned and [AudioEffect::latency_samples] is always 480, whatever ENABLE says.
//! (Bypassing the insert also keeps the timing: the engine runs a bypassed latent insert as a
//! 480-sample delay and pre-rolls it on un-bypass. ENABLE is the other way to switch it off: a
//! 20 ms crossfade to the delayed dry signal.)
//! RNNoise keeps running while ENABLE is off (about 60 us per state per frame in release), so
//! turning it back on resumes from a current state instead of a stale one.
//!
//! Block sizes: the live engine always passes 480 frames; then the FIFO adds nothing.
//! For any other size the adapter accumulates 480-sample frames. A host that will pass blocks of
//! any size (the offline renderer: a scheduled command splits the block it lands in) calls
//! [AudioEffect::set_variable_blocks] first: the output FIFO then starts one frame full of
//! silence, so it never runs dry whatever the split, the delay is a constant 960 samples, and
//! [AudioEffect::latency_samples] reports 960. The output is the 480-block output delayed by 480,
//! bit-identical however the calls are cut (a test checks this). Without that call, the first
//! time the output FIFO would run dry it is padded with zeros once, which adds exactly one more
//! frame of delay (960 samples total) for the rest of the instance's life while
//! [AudioEffect::latency_samples] still reports 480; mid-stream, that one-time pad is a 10 ms gap.
//!
//! Stereo link: two RNNoise states (L, R). When L and R are bit-identical (\`to_bits\`) for a whole
//! frame the R state is not run and R's output is a copy of L's (bit-identical, half the CPU).
//! - Mono -> dual (first non-identical frame k): R's state is stale (it last saw some old frame), and
//!   its first output would reconstruct that stale frame. Frame k's output reconstructs input frame
//!   k-1, which WAS identical, so R keeps the copy of L for frame k while frame k primes R's state;
//!   frame k+1 crossfades R (linear, one frame) from the copy to R's own output.
//! - Dual -> mono: once the previous AND current frames are identical, both states reconstruct the
//!   same signal but have different histories, so R crossfades (one frame) from its own output to
//!   the copy, and the R state stops from the next frame.
//!
//! Faults: non-finite input samples are replaced by 0 before they reach RNNoise and light led:fault
//! for ~1 s. This sanitizing is a SAFETY requirement, not just hygiene: a NaN/inf frame poisons an
//! RNNoise state for good (measured), and the inverse real FFT in easyfft 0.4.2
//! (`dyn_size/realfft.rs:122`) calls `unwrap_unchecked()` on realfft's "DC/Nyquist imaginary part
//! is not zero" error, which a non-finite spectrum triggers: undefined behaviour in release, an abort
//! in debug builds. Finite input keeps those bins exactly 0. If a state still produces a non-finite
//! frame, that frame is muted, led:fault lights, and the poisoned state is swapped (pointer swap, no
//! allocation) with a pristine spare built in [VoiceClean::new] and never run again; the next frame
//! fades back in. A second fault on the same channel has no spare left: no state runs any more, the
//! output stays muted and led:fault stays lit until the insert is rebuilt (UI thread).
//!
//! Thread warm-up: \`nnnoiseless\` (easyfft) caches its FFT plans and scratch buffers in thread-local
//! maps that allocate on the FIRST frame any thread processes (48 allocations, measured). States
//! built in [VoiceClean::new] on the UI thread do not warm the engine thread, so the engine thread
//! must call [warm_up_thread] once, at start, before its loop (wave 2 wires it right after
//! \`set_pro_audio_thread()\` in the engine thread). After that, \`process\` allocates nothing.
//!
//! Realtime: \`process\` allocates nothing, takes no locks, does no I/O and has no panic paths
//! (FIFO bounds are fixed by [MAX_BLOCK_FRAMES] chunking); parameter targets are recomputed only
//! when [ParamBank::generation] changes; every gain (LIMIT blend, gate, ENABLE, link crossfades)
//! moves per sample; smoothing states are flushed against denormals once per frame.
use std::sync::Arc;

use nnnoiseless::DenoiseState;
use tapehand_core::{AudioEffect, MAX_BLOCK_FRAMES, SAMPLE_RATE};

use crate::params::{MeterBank, ParamBank, ParamSpec, Taper};

// =====================================================================================
// Constants
// =====================================================================================

/// RNNoise frame (hop) size: 10 ms at 48 kHz.
pub const FRAME: usize = 480;
/// Reported (and actual, for 480-frame blocks) latency in samples.
pub const LATENCY_SAMPLES: u32 = FRAME as u32;
/// Latency after [AudioEffect::set_variable_blocks] (any block sizes): one more frame.
pub const VARIABLE_LATENCY_SAMPLES: u32 = 2 * FRAME as u32;
/// REDUCTION LIMIT value that means "no limit" (pure denoiser output). The knob's top stop.
pub const LIMIT_FULL: f32 = 41.0;

const SR: f32 = SAMPLE_RATE as f32;
/// nnnoiseless works in the i16 range.
const SCALE: f32 = 32768.0;
const INV_SCALE: f32 = 1.0 / 32768.0;
/// Input clamp (+12 dBFS) after non-finite removal. 1e9 then reaches RNNoise as 4x i16 full scale.
const IN_CLAMP: f32 = 4.0;
/// ENABLE crossfade length (linear, equal-gain: dry and processed are coherent and aligned).
const ENABLE_FADE_SAMPLES: f32 = 960.0;
/// One-pole smoothing of the LIMIT blend gain.
const LIMIT_SMOOTH_TAU_S: f32 = 0.020;
/// VAD gate opening / closing time constants (per-sample one-pole on the linear gain).
const GATE_ATTACK_TAU_S: f32 = 0.003;
const GATE_RELEASE_TAU_S: f32 = 0.080;
/// gr:nr smoothing (per frame, only advanced on non-voice frames).
const GR_SMOOTH_TAU_S: f32 = 0.300;
const GR_MAX_DB: f32 = 80.0;
/// Non-voice frames quieter than this mean power (-90 dBFS) don't update gr:nr.
const GR_MIN_POWER: f32 = 1.0e-9;
/// led:voice threshold while the VAD gate is OFF.
const VOICE_LED_DEFAULT_THR: f32 = 0.5;
/// led:fault stays lit this many frames (1 s) after a transient fault.
const FAULT_HOLD_FRAMES: u32 = 100;
/// Output FIFO capacity per channel: >= MAX_BLOCK_FRAMES + FRAME - 1 (see process_chunk).
const FO_CAP: usize = 2048;

// =====================================================================================
// Public contract
// =====================================================================================

pub const DENOISE_MAGIC: &[u8; 8] = b"SMXDNOI1";

/// Parameter indices into [DENOISE_PARAMS].
pub mod p {
    pub const ENABLE: usize = 0;
    pub const LIMIT: usize = 1;
    pub const GATE_THR: usize = 2;
    pub const GATE_RANGE: usize = 3;
    pub const GATE_HOLD: usize = 4;
    pub const COUNT: usize = 5;
}

/// Meter indices into [DENOISE_METERS].
pub mod m {
    pub const PK_IN: usize = 0;
    pub const GR_NR: usize = 1;
    pub const LED_VOICE: usize = 2;
    pub const PK_OUT: usize = 3;
    pub const LED_FAULT: usize = 4;
    pub const COUNT: usize = 5;
}

/// pk:in = input sample peak (linear), gr:nr = estimated noise reduction (dB, positive: input vs
/// output level on non-voice frames, 300 ms smoothing), led:voice = VAD above the gate threshold
/// (0.5 while the gate is OFF), pk:out = output sample peak, led:fault = non-finite input or a
/// denoiser fault (see module docs).
pub static DENOISE_METERS: [&str; m::COUNT] = ["pk:in", "gr:nr", "led:voice", "pk:out", "led:fault"];

/// Largest finite REDUCTION LIMIT (dB); values between this and [LIMIT_FULL] act as this.
pub const LIMIT_MAX_DB: f32 = 40.0;

/// Linear dry-blend gain for a REDUCTION LIMIT value: 10^(-min(limit, 40)/20), 0 at [LIMIT_FULL].
pub fn limit_gain(limit_db: f32) -> f32 {
    if !(limit_db < LIMIT_FULL) { return 0.0; }
    10f32.powf(-limit_db.clamp(0.0, LIMIT_MAX_DB) / 20.0)
}

fn fmt_onoff(v: f32) -> String { if v >= 0.5 { "ON".into() } else { "OFF".into() } }
fn fmt_limit(v: f32) -> String {
    if v >= LIMIT_FULL { "\u{221e} (full)".into() } else if v <= 0.0 { "0 dB (no reduction)".into() } else { format!("{:.0} dB max", v.min(LIMIT_MAX_DB)) }
}
fn fmt_thr(v: f32) -> String { if v <= 0.0 { "OFF".into() } else { format!("{:.0}% voice", v * 100.0) } }
fn fmt_range(v: f32) -> String { format!("{v:.0} dB") }
fn fmt_hold(v: f32) -> String { format!("{v:.0} ms") }

/// The defaults are the "Voice Clean" preset: enabled, 24 dB limit, VAD gate off.
pub static DENOISE_PARAMS: [ParamSpec; p::COUNT] = [
    ParamSpec { id: "enable", name: "ENABLE", min: 0.0, max: 1.0, default: 1.0, taper: Taper::Toggle, off_at_min: true, format: fmt_onoff },
    // 0..40 dB, plus the top stop (41) = no limit.
    ParamSpec { id: "limit", name: "REDUCTION", min: 0.0, max: LIMIT_FULL, default: 24.0, taper: Taper::Linear, off_at_min: false, format: fmt_limit },
    ParamSpec { id: "gate_thr", name: "VAD GATE", min: 0.0, max: 1.0, default: 0.0, taper: Taper::Linear, off_at_min: true, format: fmt_thr },
    ParamSpec { id: "gate_rng", name: "GATE RANGE", min: 0.0, max: 40.0, default: 12.0, taper: Taper::Linear, off_at_min: false, format: fmt_range },
    ParamSpec { id: "gate_hold", name: "HOLD", min: 0.0, max: 1000.0, default: 200.0, taper: Taper::Linear, off_at_min: false, format: fmt_hold },
];

/// Panel grouping.
pub static DENOISE_SECTIONS: [(&str, &[usize]); 2] = [
    ("VOICE CLEAN", &[p::ENABLE, p::LIMIT]),
    ("VAD GATE", &[p::GATE_THR, p::GATE_RANGE, p::GATE_HOLD]),
];

/// Warms the CALLING thread's nnnoiseless/easyfft FFT-plan cache by running a throwaway state on
/// a few non-silent frames (a silent frame skips the RNN path). Allocates (~48 allocations on a
/// cold thread, nothing on a warm one). Call it ONCE on the engine thread before its processing
/// loop; after that [VoiceClean]'s \`process\` allocates nothing on that thread.
pub fn warm_up_thread() {
    thread_local! {
        static WARMED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if WARMED.with(|w| w.replace(true)) { return; }
    let mut st = DenoiseState::new();
    let mut inp = [0.0f32; FRAME];
    let mut out = [0.0f32; FRAME];
    let mut seed: u32 = 0x9E37_79B9;
    for f in 0..3 {
        for (i, x) in inp.iter_mut().enumerate() {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 2000.0;
            let t = (f * FRAME + i) as f32 / SR;
            *x = noise + 8000.0 * (2.0 * std::f32::consts::PI * 150.0 * t).sin();
        }
        st.process_frame(&mut out, &inp);
    }
    std::hint::black_box(&out);
}

// =====================================================================================
// Processor
// =====================================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Link {
    /// L == R: only the L state runs, R = copy.
    Mono,
    /// R's state was primed last frame: crossfade R from the copy to its own output this frame.
    Joining,
    /// Both states run.
    Dual,
}

type Frame2 = [[f32; FRAME]; 2];

pub struct VoiceClean {
    params: Arc<ParamBank>,
    meters: Arc<MeterBank>,
    last_gen: u32,

    // --- parameter-derived targets ---
    enable_tgt: f32,
    lim_g_tgt: f32,
    gate_on: bool,
    gate_thr: f32,
    gate_floor: f32,
    hold_frames: u32,

    // --- coefficients ---
    a_lim: f32,
    a_gate_att: f32,
    a_gate_rel: f32,
    a_gr: f32,

    // --- RNNoise ---
    st: [Box<DenoiseState<'static>>; 2],
    /// Pristine replacements for a poisoned state (swapped in, never dropped on the audio thread).
    spare: [Box<DenoiseState<'static>>; 2],
    spare_ok: [bool; 2],
    link: Link,
    prev_ident: bool,
    /// Frames each state has processed (diagnostics / tests).
    frames_run: [u64; 2],
    /// Tests: always run both states (reference for the copy shortcut).
    #[cfg(test)]
    force_dual: bool,
    /// Tests: make the next run of state c report a non-finite output (one shot).
    #[cfg(test)]
    inject_fault: [bool; 2],

    // --- frame buffers ---
    fin: Frame2,
    fin_fill: usize,
    cur: Frame2,
    dry: Frame2,
    inb: Frame2,
    outb: Frame2,
    res: Frame2,
    fo: [Box<[f32]>; 2],
    fo_head: usize,
    fo_len: usize,
    /// [AudioEffect::set_variable_blocks] was called: the FIFOs hold one frame between calls.
    variable: bool,

    // --- smoothing / state ---
    en_s: f32,
    lim_g_s: f32,
    gate_s: f32,
    hold_left: u32,
    gr_db_s: f32,
    fault_hold: u32,
    fault_latched: bool,
    fade_in: bool,
}

#[inline]
fn coef(tau_s: f32) -> f32 { 1.0 - (-1.0 / (tau_s * SR)).exp() }

#[inline]
fn san(x: f32, bad: &mut bool) -> f32 {
    if x.is_finite() { x.clamp(-IN_CLAMP, IN_CLAMP) } else { *bad = true; 0.0 }
}

#[inline]
fn all_finite(b: &[f32; FRAME]) -> bool {
    // Sum of |x| is non-finite iff any sample is (inputs are bounded, so no overflow otherwise).
    b.iter().fold(0.0f32, |a, x| a + x.abs()).is_finite()
}

impl VoiceClean {
    /// Builds the processor (allocates the RNNoise states: call off the audio thread).
    pub fn new(params: Arc<ParamBank>, meters: Arc<MeterBank>) -> Self {
        let mut s = Self {
            params,
            meters,
            last_gen: 0,
            enable_tgt: 1.0,
            lim_g_tgt: 1.0,
            gate_on: false,
            gate_thr: 0.0,
            gate_floor: 1.0,
            hold_frames: 0,
            a_lim: coef(LIMIT_SMOOTH_TAU_S),
            a_gate_att: coef(GATE_ATTACK_TAU_S),
            a_gate_rel: coef(GATE_RELEASE_TAU_S),
            a_gr: 1.0 - (-(FRAME as f32) / (GR_SMOOTH_TAU_S * SR)).exp(),
            st: [DenoiseState::new(), DenoiseState::new()],
            spare: [DenoiseState::new(), DenoiseState::new()],
            spare_ok: [true; 2],
            link: Link::Mono,
            prev_ident: true,
            frames_run: [0; 2],
            #[cfg(test)]
            force_dual: false,
            #[cfg(test)]
            inject_fault: [false; 2],
            fin: [[0.0; FRAME]; 2],
            fin_fill: 0,
            cur: [[0.0; FRAME]; 2],
            dry: [[0.0; FRAME]; 2],
            inb: [[0.0; FRAME]; 2],
            outb: [[0.0; FRAME]; 2],
            res: [[0.0; FRAME]; 2],
            fo: [vec![0.0; FO_CAP].into_boxed_slice(), vec![0.0; FO_CAP].into_boxed_slice()],
            fo_head: 0,
            fo_len: 0,
            variable: false,
            en_s: 1.0,
            lim_g_s: 1.0,
            gate_s: 1.0,
            hold_left: 0,
            gr_db_s: 0.0,
            fault_hold: 0,
            fault_latched: false,
            fade_in: false,
        };
        s.update_params(true);
        // Start at the targets (no fade on first use).
        s.en_s = s.enable_tgt;
        s.lim_g_s = s.lim_g_tgt;
        s
    }

    fn update_params(&mut self, force: bool) {
        let g = self.params.generation();
        if !force && g == self.last_gen { return; }
        self.last_gen = g;
        let v = |i: usize| self.params.get(i);
        self.enable_tgt = if v(p::ENABLE) >= 0.5 { 1.0 } else { 0.0 };
        self.lim_g_tgt = limit_gain(v(p::LIMIT));
        let thr = v(p::GATE_THR);
        self.gate_on = !DENOISE_PARAMS[p::GATE_THR].is_off(thr);
        self.gate_thr = thr;
        self.gate_floor = 10f32.powf(-v(p::GATE_RANGE).max(0.0) / 20.0);
        self.hold_frames = (v(p::GATE_HOLD).max(0.0) / (1000.0 * FRAME as f32 / SR)).round() as u32;
    }

    /// Runs state \`c\` on inb[c] -> outb[c]; returns (vad, output finite).
    #[inline]
    fn run_state(&mut self, c: usize) -> (f32, bool) {
        let vad = self.st[c].process_frame(&mut self.outb[c], &self.inb[c]);
        self.frames_run[c] += 1;
        #[cfg(test)]
        if self.inject_fault[c] {
            self.inject_fault[c] = false;
            self.outb[c][0] = f32::NAN;
        }
        (vad, all_finite(&self.outb[c]) && vad.is_finite())
    }

    /// Replaces a poisoned state with its spare if one is left.
    fn on_state_fault(&mut self, c: usize) {
        if self.spare_ok[c] {
            std::mem::swap(&mut self.st[c], &mut self.spare[c]);
            self.spare_ok[c] = false;
            self.fault_hold = FAULT_HOLD_FRAMES;
        } else {
            self.fault_latched = true;
        }
        // A fresh R state is stale relative to the stream: rejoin through the priming path.
        self.link = Link::Mono;
    }

    /// One 480-sample frame: fin -> res.
    fn run_frame(&mut self) {
        // ---- 1. sanitize, scale, L==R check, input peak ----
        let mut bad_in = false;
        let mut ident = true;
        let mut pk_in = 0.0f32;
        for i in 0..FRAME {
            let (l0, r0) = (self.fin[0][i], self.fin[1][i]);
            ident &= l0.to_bits() == r0.to_bits();
            let l = san(l0, &mut bad_in);
            let r = san(r0, &mut bad_in);
            pk_in = pk_in.max(l.abs()).max(r.abs());
            self.cur[0][i] = l;
            self.cur[1][i] = r;
            self.inb[0][i] = l * SCALE;
            self.inb[1][i] = r * SCALE;
        }
        if bad_in { self.fault_hold = FAULT_HOLD_FRAMES; }
        #[cfg(test)]
        let mono_now = ident && !self.force_dual;
        #[cfg(not(test))]
        let mono_now = ident;

        // ---- 2. RNNoise (stereo link) ----
        // A poisoned state must never run again (see module docs: easyfft UB on a non-finite
        // spectrum), so once latched nothing runs and the output stays muted.
        let (mut vad, ok0) = if self.fault_latched { (0.0, true) } else { self.run_state(0) };
        let mut ok1 = true;
        match self.link {
            _ if self.fault_latched => {}
            Link::Mono if mono_now => {
                self.outb[1] = self.outb[0];
            }
            Link::Mono => {
                // Prime R's (stale) state; its output this frame is discarded. Frame k's output
                // reconstructs frame k-1, which was identical, so the copy of L is exact here.
                let (_, ok) = self.run_state(1);
                ok1 = ok;
                self.outb[1] = self.outb[0];
                self.link = Link::Joining;
            }
            Link::Joining => {
                let (v1, ok) = self.run_state(1);
                ok1 = ok;
                vad = vad.max(v1);
                let [a, b] = &mut self.outb;
                for i in 0..FRAME {
                    let t = (i as f32 + 0.5) / FRAME as f32;
                    b[i] = (1.0 - t) * a[i] + t * b[i];
                }
                self.link = Link::Dual;
            }
            Link::Dual => {
                let (v1, ok) = self.run_state(1);
                ok1 = ok;
                vad = vad.max(v1);
                if mono_now && self.prev_ident {
                    let [a, b] = &mut self.outb;
                    for i in 0..FRAME {
                        let t = (i as f32 + 0.5) / FRAME as f32;
                        b[i] = (1.0 - t) * b[i] + t * a[i];
                    }
                    self.link = Link::Mono;
                }
            }
        }
        self.prev_ident = mono_now;
        let faulted = !ok0 || !ok1;
        if !ok0 { self.on_state_fault(0); }
        if !ok1 { self.on_state_fault(1); }
        if !vad.is_finite() { vad = 0.0; }

        // ---- 3. VAD gate target (per frame) ----
        let voice_thr = if self.gate_on { self.gate_thr } else { VOICE_LED_DEFAULT_THR };
        let voice = vad > voice_thr;
        let gate_tgt = if !self.gate_on {
            self.hold_left = 0;
            1.0
        } else if vad >= self.gate_thr {
            self.hold_left = self.hold_frames;
            1.0
        } else if self.hold_left > 0 {
            self.hold_left -= 1;
            1.0
        } else {
            self.gate_floor
        };
        let a_gate = if gate_tgt > self.gate_s { self.a_gate_att } else { self.a_gate_rel };
        let en_step = 1.0 / ENABLE_FADE_SAMPLES;

        // ---- 4. mix ----
        let mut pk_out = 0.0f32;
        let (mut p_in, mut p_out) = (0.0f32, 0.0f32);
        if faulted || self.fault_latched {
            for c in 0..2 { self.res[c] = [0.0; FRAME]; }
            self.fade_in = !self.fault_latched;
            // Keep the smoothers moving so un-muting lands on the current targets.
            self.lim_g_s = self.lim_g_tgt;
            self.gate_s = gate_tgt;
            self.en_s = self.enable_tgt;
        } else {
            let fade_in = self.fade_in;
            self.fade_in = false;
            for i in 0..FRAME {
                self.lim_g_s += (self.lim_g_tgt - self.lim_g_s) * self.a_lim;
                self.gate_s += (gate_tgt - self.gate_s) * a_gate;
                if self.en_s < self.enable_tgt {
                    self.en_s = (self.en_s + en_step).min(self.enable_tgt);
                } else if self.en_s > self.enable_tgt {
                    self.en_s = (self.en_s - en_step).max(self.enable_tgt);
                }
                let (g, gate, en) = (self.lim_g_s, self.gate_s, self.en_s);
                let fi = if fade_in { (i as f32 + 0.5) / FRAME as f32 } else { 1.0 };
                for c in 0..2 {
                    let wet = self.outb[c][i] * INV_SCALE;
                    let d = self.dry[c][i];
                    let proc = ((1.0 - g) * wet + g * d) * gate;
                    let y = ((1.0 - en) * d + en * proc) * fi;
                    self.res[c][i] = y;
                    pk_out = pk_out.max(y.abs());
                    p_in += d * d;
                    p_out += y * y;
                }
            }
            // Belt and braces: nothing non-finite ever leaves.
            if !(all_finite(&self.res[0]) && all_finite(&self.res[1])) {
                for c in 0..2 { self.res[c] = [0.0; FRAME]; }
                self.fault_hold = FAULT_HOLD_FRAMES;
                pk_out = 0.0;
            }
        }
        // Denormal / settle flush.
        if (self.lim_g_s - self.lim_g_tgt).abs() < 1.0e-9 { self.lim_g_s = self.lim_g_tgt; }
        if (self.gate_s - gate_tgt).abs() < 1.0e-9 { self.gate_s = gate_tgt; }

        // ---- 5. meters ----
        let n2 = (2 * FRAME) as f32;
        if !voice && !faulted && p_in / n2 > GR_MIN_POWER {
            let inst = (10.0 * (p_in / p_out.max(p_in * 1.0e-8)).log10()).clamp(0.0, GR_MAX_DB);
            self.gr_db_s += (inst - self.gr_db_s) * self.a_gr;
            if self.gr_db_s.abs() < 1.0e-6 { self.gr_db_s = 0.0; }
            if !self.gr_db_s.is_finite() { self.gr_db_s = 0.0; }
        }
        self.meters.max(m::PK_IN, pk_in);
        self.meters.max(m::PK_OUT, pk_out);
        self.meters.store(m::GR_NR, self.gr_db_s);
        self.meters.store(m::LED_VOICE, if voice { 1.0 } else { 0.0 });
        let fault_led = self.fault_latched || self.fault_hold > 0;
        self.meters.store(m::LED_FAULT, if fault_led { 1.0 } else { 0.0 });
        self.fault_hold = self.fault_hold.saturating_sub(1);

        // ---- 6. this frame's input is next frame's delayed dry ----
        std::mem::swap(&mut self.dry, &mut self.cur);
    }

    /// Push `FRAME` samples from `self.res` into the ring output FIFO (no shifting).
    fn fo_push_res(&mut self) {
        const MASK: usize = FO_CAP - 1;
        let tail = (self.fo_head + self.fo_len) & MASK;
        let first = FRAME.min(FO_CAP - tail);
        for c in 0..2 {
            self.fo[c][tail..tail + first].copy_from_slice(&self.res[c][..first]);
            if first < FRAME {
                self.fo[c][..FRAME - first].copy_from_slice(&self.res[c][first..]);
            }
        }
        self.fo_len += FRAME;
    }

    /// Prepend `d` leading zeros in front of the ring output FIFO (called at most once).
    fn fo_prepend_zeros(&mut self, d: usize) {
        if d == 0 { return; }
        const MASK: usize = FO_CAP - 1;
        self.fo_head = self.fo_head.wrapping_sub(d) & MASK;
        let first = d.min(FO_CAP - self.fo_head);
        for c in 0..2 {
            self.fo[c][self.fo_head..self.fo_head + first].fill(0.0);
            if first < d {
                self.fo[c][..d - first].fill(0.0);
            }
        }
        self.fo_len += d;
    }

    /// At most MAX_BLOCK_FRAMES samples: FIFO in, whole frames through run_frame, FIFO out.
    fn process_chunk(&mut self, l: &mut [f32], r: &mut [f32]) {
        const MASK: usize = FO_CAP - 1;
        let n = l.len();
        let mut i = 0;
        while i < n {
            let take = (n - i).min(FRAME - self.fin_fill);
            let at = self.fin_fill;
            self.fin[0][at..at + take].copy_from_slice(&l[i..i + take]);
            self.fin[1][at..at + take].copy_from_slice(&r[i..i + take]);
            self.fin_fill += take;
            i += take;
            if self.fin_fill == FRAME {
                self.run_frame();
                self.fin_fill = 0;
                // Bound: fo_len + fin_fill is 0 or FRAME between calls, so fo_len stays
                // <= FRAME + MAX_BLOCK_FRAMES < FO_CAP here.
                self.fo_push_res();
            }
        }
        if self.fo_len < n {
            // Misaligned block size: pad with zeros ONCE so that (out FIFO + in FIFO) holds
            // exactly one frame after this call. That fill (the extra delay) then stays FRAME
            // forever: each call adds n to it and removes n, and since fin_fill <= FRAME - 1
            // the output FIFO can never run dry again.
            let d = FRAME - self.fin_fill + n - self.fo_len;
            self.fo_prepend_zeros(d);
        }
        let head = self.fo_head;
        let first = n.min(FO_CAP - head);
        l[..first].copy_from_slice(&self.fo[0][head..head + first]);
        r[..first].copy_from_slice(&self.fo[1][head..head + first]);
        if first < n {
            l[first..].copy_from_slice(&self.fo[0][..n - first]);
            r[first..].copy_from_slice(&self.fo[1][..n - first]);
        }
        self.fo_head = (head + n) & MASK;
        self.fo_len -= n;
    }
}

impl AudioEffect for VoiceClean {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len().min(right.len());
        if n == 0 { return; }
        self.update_params(false);
        let mut off = 0;
        while off < n {
            let k = (n - off).min(MAX_BLOCK_FRAMES);
            self.process_chunk(&mut left[off..off + k], &mut right[off..off + k]);
            off += k;
        }
    }

    fn latency_samples(&self) -> u32 { if self.variable { VARIABLE_LATENCY_SAMPLES } else { LATENCY_SAMPLES } }

    fn set_variable_blocks(&mut self) {
        if self.variable { return; }
        self.variable = true;
        // Top (out FIFO + in FIFO) up to one frame with leading silence (the same state the
        // one-time pad in process_chunk reaches, set up front): from now on the output FIFO
        // holds at least n + 1 samples after taking in any n, so it never pads again.
        let d = FRAME.saturating_sub(self.fo_len + self.fin_fill);
        self.fo_prepend_zeros(d);
    }

    fn warm_up(&self) { warm_up_thread(); }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRU: usize = SAMPLE_RATE as usize;

    fn make() -> (VoiceClean, Arc<ParamBank>, Arc<MeterBank>) {
        let pb = ParamBank::new(&DENOISE_PARAMS);
        let mb = MeterBank::new(&DENOISE_METERS);
        (VoiceClean::new(pb.clone(), mb.clone()), pb, mb)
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
    fn rms(x: &[f32]) -> f32 { (x.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / x.len().max(1) as f64).sqrt() as f32 }

    /// Uniform white noise with the given RMS.
    fn white(n: usize, rms_amp: f32, seed: u64) -> Vec<f32> {
        let mut g = Lcg(seed);
        (0..n).map(|_| g.bi() * rms_amp * 3f32.sqrt()).collect()
    }

    /// Harmonic "syllables" with gaps. Useless for QUALITY (see denoise.md), fine for timing,
    /// click and safety tests because RNNoise passes most of it.
    fn speech_like(n: usize, peak: f32, seed: u64) -> Vec<f32> {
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
                ph += f0 / SR as f64;
                let mut s = 0.0f64;
                for h in 1..=14 { s += (2.0 * std::f64::consts::PI * h as f64 * ph).sin() / h as f64; }
                v[t + k] = a * env * s as f32;
            }
            t += syl + gap;
        }
        let pk = v.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        v.iter_mut().for_each(|x| *x *= peak / pk);
        v
    }

    fn add(a: &[f32], b: &[f32]) -> Vec<f32> { a.iter().zip(b).map(|(x, y)| x + y).collect() }

    /// Runs (l, r) through fx in \`block\`-sized calls; \`per_block(block_index)\` runs before each.
    fn run_with(fx: &mut VoiceClean, l: &[f32], r: &[f32], block: usize, mut per_block: impl FnMut(usize)) -> (Vec<f32>, Vec<f32>) {
        let (mut ol, mut or) = (Vec::with_capacity(l.len()), Vec::with_capacity(r.len()));
        for (k, (cl, cr)) in l.chunks(block).zip(r.chunks(block)).enumerate() {
            per_block(k);
            let (mut bl, mut br) = (cl.to_vec(), cr.to_vec());
            fx.process(&mut bl, &mut br);
            ol.extend_from_slice(&bl);
            or.extend_from_slice(&br);
        }
        (ol, or)
    }
    fn run(fx: &mut VoiceClean, l: &[f32], r: &[f32]) -> (Vec<f32>, Vec<f32>) { run_with(fx, l, r, FRAME, |_| {}) }

    /// Lag (0..max_lag) maximising sum x[i] * y[i + lag].
    fn xcorr_lag(x: &[f32], y: &[f32], max_lag: usize) -> usize {
        let n = x.len().min(y.len()) - max_lag;
        let mut best = (0usize, f64::MIN);
        for lag in 0..max_lag {
            let s: f64 = (0..n).map(|i| x[i] as f64 * y[i + lag] as f64).sum();
            if s > best.1 { best = (lag, s); }
        }
        best.0
    }

    fn pre_emph(v: &[f32]) -> Vec<f32> {
        (0..v.len()).map(|i| v[i] - if i > 0 { 0.97 * v[i - 1] } else { 0.0 }).collect()
    }

    fn max_step(x: &[f32]) -> f32 { x.windows(2).fold(0.0f32, |m, w| m.max((w[1] - w[0]).abs())) }
    fn max_d2(x: &[f32]) -> f32 { x.windows(3).fold(0.0f32, |m, w| m.max((w[2] - 2.0 * w[1] + w[0]).abs())) }

    #[test]
    fn denoise_contract_shape() {
        assert_eq!(DENOISE_MAGIC, b"SMXDNOI1");
        assert_eq!(DENOISE_METERS, ["pk:in", "gr:nr", "led:voice", "pk:out", "led:fault"]);
        let mut seen = [0usize; p::COUNT];
        for (_, idx) in DENOISE_SECTIONS.iter() { for &i in idx.iter() { seen[i] += 1; } }
        assert!(seen.iter().all(|&c| c == 1), "each param in exactly one section: {seen:?}");
        for (i, a) in DENOISE_PARAMS.iter().enumerate() {
            for b in DENOISE_PARAMS.iter().skip(i + 1) { assert_ne!(a.id, b.id); }
            assert!(a.default >= a.min && a.default <= a.max, "{}", a.id);
            for v in [a.min, a.default, a.max] { assert!(!(a.format)(v).is_empty()); }
        }
        // Default preset: enabled, 24 dB limit, VAD gate off.
        let (fx, pb, _mb) = make();
        assert_eq!(pb.get(p::ENABLE), 1.0);
        assert_eq!(pb.get(p::LIMIT), 24.0);
        assert!(DENOISE_PARAMS[p::GATE_THR].is_off(pb.get(p::GATE_THR)));
        assert_eq!(fx.latency_samples(), 480);
        assert_eq!((DENOISE_PARAMS[p::LIMIT].format)(LIMIT_FULL), "\u{221e} (full)");
        assert_eq!(limit_gain(LIMIT_FULL), 0.0);
        assert_eq!(limit_gain(0.0), 1.0);
        assert!((db(limit_gain(24.0)) + 24.0).abs() < 1e-3);
        assert_eq!(limit_gain(40.7), limit_gain(40.0));
        assert_eq!((DENOISE_PARAMS[p::LIMIT].format)(40.7), "40 dB max");
    }

    #[test]
    fn denoise_param_state_round_trip() {
        let (_fx, pb, _mb) = make();
        pb.set(p::ENABLE, 0.0);
        pb.set(p::LIMIT, 12.5);
        pb.set(p::GATE_THR, 0.65);
        pb.set(p::GATE_RANGE, 30.0);
        pb.set(p::GATE_HOLD, 450.0);
        let bytes = pb.to_bytes(DENOISE_MAGIC);
        let pb2 = ParamBank::new(&DENOISE_PARAMS);
        assert!(pb2.load_bytes(DENOISE_MAGIC, &bytes));
        for i in 0..p::COUNT { assert_eq!(pb2.get(i), pb.get(i), "{}", DENOISE_PARAMS[i].id); }
        assert!(!pb2.load_bytes(b"SMXBCST1", &bytes));
        // A processor built on the loaded bank picks the values up.
        let fx = VoiceClean::new(pb2.clone(), MeterBank::new(&DENOISE_METERS));
        assert_eq!(fx.enable_tgt, 0.0);
        assert!((fx.lim_g_tgt - limit_gain(12.5)).abs() < 1e-7);
        assert!(fx.gate_on);
        assert_eq!(fx.hold_frames, 45);
    }

    /// After set_variable_blocks the output is the 480-block output delayed by exactly one more
    /// frame, bit-identical however the calls are cut (splits inside and across frames, 1-sample
    /// calls, calls over MAX_BLOCK_FRAMES), and the reported latency says so.
    #[test]
    fn denoise_variable_blocks_keep_a_constant_latency() {
        let n = SRU;
        let l = add(&speech_like(n, 0.5, 21), &white(n, 0.01, 22));
        let r = add(&speech_like(n, 0.4, 23), &white(n, 0.01, 24));
        let (mut whole, _pb, _mb) = make();
        let (wl, wr) = run(&mut whole, &l, &r);
        let (mut fx, _pb, _mb) = make();
        fx.set_variable_blocks();
        fx.set_variable_blocks(); // idempotent
        assert_eq!(fx.latency_samples(), 960);
        let sizes = [100, 380, 480, 1, 479, 7, 1500, 333, 480, 2047, 13];
        let (mut ol, mut or) = (Vec::new(), Vec::new());
        let (mut i, mut k) = (0, 0);
        while i < n {
            let m = sizes[k % sizes.len()].min(n - i);
            let (mut bl, mut br) = (l[i..i + m].to_vec(), r[i..i + m].to_vec());
            fx.process(&mut bl, &mut br);
            ol.extend_from_slice(&bl);
            or.extend_from_slice(&br);
            i += m;
            k += 1;
        }
        assert!(ol[..FRAME].iter().chain(&or[..FRAME]).all(|v| v.to_bits() == 0), "one frame of leading silence");
        let same = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits());
        assert!(same(&ol[FRAME..], &wl[..n - FRAME]) && same(&or[FRAME..], &wr[..n - FRAME]), "split output != whole output delayed by 480");
        assert!(rms(&wl) > 0.02);
    }

    #[test]
    fn denoise_latency_is_480_by_xcorr() {
        let n = SRU;
        let x = add(&speech_like(n, 0.5, 7), &white(n, 0.003, 8));
        // Wet path only (LIMIT = inf), dry path only (ENABLE off), and the default blend.
        for (name, limit, enable) in [("wet", LIMIT_FULL, 1.0), ("dry", 24.0, 0.0), ("default", 24.0, 1.0)] {
            let (mut fx, pb, _mb) = make();
            pb.set(p::LIMIT, limit);
            pb.set(p::ENABLE, enable);
            fx = VoiceClean::new(pb.clone(), fx.meters.clone());
            let (out, _) = run(&mut fx, &x, &x);
            assert!(rms(&out) > 0.02, "{name}: output too quiet ({})", rms(&out));
            // Pre-emphasis: on this synthetic voice (100-160 Hz harmonics dominate) the RAW
            // correlation peak of the wet path reads 478 (measured), pre-emphasised 480. On real
            // speech the raw peak is 480 (asserted in denoise_speech_quality_si_sdr).
            let lag = xcorr_lag(&pre_emph(&x), &pre_emph(&out), 1024);
            assert_eq!(lag, 480, "{name}");
            assert_eq!(lag as u32, fx.latency_samples());
        }
    }

    #[test]
    fn denoise_mono_input_is_single_state_and_bit_identical() {
        let n = 2 * SRU;
        let x = add(&speech_like(n, 0.5, 11), &white(n, 0.01, 12));
        let (mut fx, _pb, _mb) = make();
        let (ol, or) = run(&mut fx, &x, &x);
        assert!(ol.iter().zip(&or).all(|(a, b)| a.to_bits() == b.to_bits()), "L==R in must give L==R out");
        assert_eq!(fx.frames_run[1], 0, "R state must not run for L==R input");
        assert_eq!(fx.frames_run[0], (n / FRAME) as u64);
        // Reference: both states run on the same input. The copy shortcut must be exact.
        let (mut rf, _pb2, _mb2) = make();
        rf.force_dual = true;
        rf.link = Link::Dual; // both fresh states from frame 0, no join crossfade
        let (rl, rr) = run(&mut rf, &x, &x);
        assert_eq!(rf.frames_run[1], (n / FRAME) as u64);
        assert!(ol.iter().zip(&rl).all(|(a, b)| a.to_bits() == b.to_bits()), "L differs from dual reference");
        assert!(or.iter().zip(&rr).all(|(a, b)| a.to_bits() == b.to_bits()), "R differs from dual reference");
    }

    #[test]
    fn denoise_lr_transition_is_click_free() {
        let n = 3 * SRU;
        let l = add(&speech_like(n, 0.5, 21), &white(n, 0.003, 22));
        let other = add(&speech_like(n, 0.4, 23), &white(n, 0.003, 24));
        // R: identical for 1 s, different for 1 s, identical again (transitions on frame edges and not).
        let (t1, t2) = (SRU + 1234, 2 * SRU);
        let r: Vec<f32> = (0..n).map(|i| if i >= t1 && i < t2 { other[i] } else { l[i] }).collect();
        let (mut fx, _pb, _mb) = make();
        let (ol, or) = run(&mut fx, &l, &r);
        let (mut rf, _pb2, _mb2) = make();
        rf.force_dual = true;
        let (_rl, rr) = run(&mut rf, &l, &r);
        assert!(ol.iter().chain(&or).all(|v| v.is_finite()));
        // Back to the single-state path after the second transition, and exact again.
        assert_eq!(fx.link, Link::Mono);
        let tail = 2 * SRU + 4 * FRAME;
        assert!(ol[tail..].iter().zip(&or[tail..]).all(|(a, b)| a.to_bits() == b.to_bits()));
        let dual_frames = fx.frames_run[1];
        assert!(dual_frames > 90 && dual_frames < 110, "R state ran {dual_frames} frames");
        // Click metric: around each transition (output time = input time + 480), the R output's
        // largest second difference must stay within the always-dual reference's.
        for t in [t1, t2] {
            let (a, b) = (t + FRAME - 2 * FRAME, t + FRAME + 4 * FRAME);
            let (got, want) = (max_d2(&or[a..b]), max_d2(&rr[a..b]));
            let (sgot, swant) = (max_step(&or[a..b]), max_step(&rr[a..b]));
            eprintln!("transition at {t}: max d2 {got:.5} (ref {want:.5}), max step {sgot:.5} (ref {swant:.5})");
            assert!(got <= want * 1.25 + 1e-3, "click at {t}: {got} vs {want}");
            assert!(sgot <= swant * 1.25 + 1e-3, "step at {t}: {sgot} vs {swant}");
        }
    }

    #[test]
    fn denoise_extreme_inputs_stay_finite() {
        let pre = add(&speech_like(SRU / 4, 0.5, 31), &white(SRU / 4, 0.01, 32));
        let post = add(&speech_like(SRU / 2, 0.5, 33), &white(SRU / 2, 0.01, 34));
        let cases: [(&str, f32, bool); 8] = [
            ("nan", f32::NAN, true),
            ("+inf", f32::INFINITY, true),
            ("-inf", f32::NEG_INFINITY, true),
            ("+1e9", 1.0e9, false),
            ("-1e9", -1.0e9, false),
            ("dc 0.5", 0.5, false),
            ("dc 1.0", 1.0, false),
            ("silence", 0.0, false),
        ];
        for (name, v, fault) in cases {
            let (mut fx, _pb, mb) = make();
            let (a, _) = run(&mut fx, &pre, &pre);
            let bad = vec![v; 10 * FRAME];
            // L only, then both channels.
            let (b1, b2) = run(&mut fx, &bad, &pre[..bad.len()]);
            let led = mb.load(m::LED_FAULT);
            let (c, d) = run(&mut fx, &bad, &bad);
            let (e, f) = run(&mut fx, &post, &post);
            for (k, o) in [&a, &b1, &b2, &c, &d, &e, &f].iter().enumerate() {
                assert!(o.iter().all(|x| x.is_finite()), "{name}: non-finite output in part {k}");
                assert!(o.iter().all(|x| x.abs() <= 8.0), "{name}: runaway output in part {k}");
            }
            assert_eq!(led == 1.0, fault, "{name}: led:fault = {led}");
            assert!(!fx.fault_latched, "{name}: state must not be poisoned (input is sanitized)");
            assert!(fx.spare_ok == [true, true], "{name}: no state fault expected");
            // The state recovers: speech after the bad block is not muted.
            let tail = &e[e.len() / 2..];
            assert!(rms(tail) > 0.01, "{name}: output after the bad block is silent ({})", rms(tail));
        }
        // Digital silence in -> exact silence out.
        let (mut fx, _pb, mb) = make();
        let z = vec![0.0f32; SRU / 2];
        let (ol, or) = run(&mut fx, &z, &z);
        assert!(ol.iter().chain(&or).all(|x| *x == 0.0));
        assert_eq!(mb.load(m::LED_FAULT), 0.0);
    }

    #[test]
    fn denoise_poisoned_state_mutes_then_recovers_once() {
        let x = add(&speech_like(SRU, 0.5, 41), &white(SRU, 0.01, 42));
        let (mut fx, _pb, mb) = make();
        run(&mut fx, &x[..20 * FRAME], &x[..20 * FRAME]);
        // Simulate a poisoned L state (feeding it NaN for real would hit easyfft's UB path).
        fx.inject_fault[0] = true;
        let (mut bl, mut br) = (x[20 * FRAME..21 * FRAME].to_vec(), x[20 * FRAME..21 * FRAME].to_vec());
        fx.process(&mut bl, &mut br);
        assert!(bl.iter().chain(&br).all(|v| *v == 0.0), "fault frame must be muted");
        assert_eq!(mb.load(m::LED_FAULT), 1.0);
        assert!(!fx.spare_ok[0] && !fx.fault_latched, "spare swapped in");
        let (ol, _) = run(&mut fx, &x[21 * FRAME..60 * FRAME], &x[21 * FRAME..60 * FRAME]);
        assert!(ol.iter().all(|v| v.is_finite()));
        assert!(rms(&ol[10 * FRAME..]) > 0.01, "recovered output is silent");
        // Second fault on the same channel: no spare left -> latched mute + LED.
        fx.inject_fault[0] = true;
        let frames_before = fx.frames_run[0];
        let (ol, or) = run(&mut fx, &x[..20 * FRAME], &x[..20 * FRAME]);
        assert!(ol.iter().chain(&or).all(|v| *v == 0.0));
        assert!(fx.fault_latched);
        assert_eq!(fx.frames_run[0], frames_before + 1, "a poisoned state must never run again");
        assert_eq!(mb.load(m::LED_FAULT), 1.0);
    }

    /// Pink noise at -60 dBFS RMS: RNNoise removes it almost completely (about -43 dB) and never
    /// calls it voice. (Synthetic noise is erratic for RNNoise: white noise at -30 / -45 dBFS was
    /// only reduced 12 / 1 dB, and pink noise at -30 dBFS read as voice in 95% of the frames.)
    fn quiet_pink(n: usize) -> Vec<f32> {
        let mut x = pink(n, 52);
        let k = 0.001 / rms(&x);
        x.iter_mut().for_each(|v| *v *= k);
        x
    }

    /// Renders x (L==R) with LIMIT and an optional (gate threshold, range); returns the output,
    /// the reduction over the last 2 s, and gr:nr / led:voice at the end.
    fn render_noise(x: &[f32], limit: f32, gate: Option<(f32, f32)>) -> (Vec<f32>, f32, f32, f32) {
        let pb = ParamBank::new(&DENOISE_PARAMS);
        let mb = MeterBank::new(&DENOISE_METERS);
        pb.set(p::LIMIT, limit);
        if let Some((thr, range)) = gate { pb.set(p::GATE_THR, thr); pb.set(p::GATE_RANGE, range); }
        let mut fx = VoiceClean::new(pb, mb.clone());
        let (out, _) = run(&mut fx, x, x);
        let n = x.len();
        let red = db(rms(&x[n - 2 * SRU - FRAME..n - FRAME])) - db(rms(&out[n - 2 * SRU..]));
        (out, red, mb.load(m::GR_NR), mb.load(m::LED_VOICE))
    }

    #[test]
    fn denoise_reduction_limit_respected_on_noise() {
        let n = 4 * SRU;
        for (noise, x) in [("pink -60 dBFS", quiet_pink(n)), ("white -30 dBFS", white(n, 0.0316, 51))] {
            let (full, full_red, ..) = render_noise(&x, LIMIT_FULL, None);
            eprintln!("{noise}: full (inf) reduction {full_red:.2} dB");
            for limit in [0.0f32, 6.0, 12.0, 18.0, 24.0, 40.0] {
                let (out, red, gr, voice) = render_noise(&x, limit, None);
                eprintln!("{noise}: limit {limit:>4}: reduction {red:6.2} dB, gr:nr {gr:6.2} dB, led:voice {voice}");
                // The documented math, exactly: out = (1 - g) * wet + g * dry_delayed.
                let g = limit_gain(limit);
                for i in FRAME..n {
                    let want = (1.0 - g) * full[i] + g * x[i - FRAME];
                    assert_eq!(out[i].to_bits(), want.to_bits(), "{noise} limit {limit} sample {i}");
                }
                // Never more reduction than LIMIT.
                assert!(red <= limit + 0.25, "{noise} limit {limit}: {red} dB");
                if noise.starts_with("pink") {
                    assert_eq!(voice, 0.0);
                    assert!((gr - red).abs() < 1.5, "gr:nr {gr} vs measured {red}");
                    // Within 1.5 dB of LIMIT while the denoiser's own reduction (about 43 dB here)
                    // is well beyond it. (At 40 dB: -20*log10(0.99*10^(-43/20) + 0.01) ~ 35 dB.)
                    if limit <= 24.0 { assert!(red >= limit - 1.5, "{noise} limit {limit}: only {red} dB"); }
                }
            }
            if noise.starts_with("pink") { assert!(full_red > 30.0, "full: only {full_red} dB"); }
        }
    }

    #[test]
    fn denoise_vad_gate_adds_range_on_noise() {
        let x = quiet_pink(4 * SRU);
        let (_, base, ..) = render_noise(&x, 12.0, None);
        let (_, gated, gr, voice) = render_noise(&x, 12.0, Some((0.5, 20.0)));
        eprintln!("gate: base {base:.2} dB, gated {gated:.2} dB, gr:nr {gr:.2}");
        assert_eq!(voice, 0.0);
        assert!((gated - base - 20.0).abs() < 0.5, "gate range: {gated} vs {base}");
        // Speech-like bursts open the gate (VAD) and the hold keeps it open between syllables.
        let n = 3 * SRU;
        let sp = add(&speech_like(n, 0.5, 63), &x[..n]);
        let (mut gated_fx, pb, _mb) = make();
        pb.set(p::GATE_THR, 0.5);
        pb.set(p::GATE_RANGE, 40.0);
        let (out, _) = run(&mut gated_fx, &sp, &sp);
        let (mut plain_fx, _pb2, _mb2) = make();
        let (ref_out, _) = run(&mut plain_fx, &sp, &sp);
        let (mut open, mut lit) = (0usize, 0usize);
        for (a, b) in out.chunks(FRAME).zip(ref_out.chunks(FRAME)).skip(10) {
            if rms(b) > 0.01 { lit += 1; if rms(a) > 0.5 * rms(b) { open += 1; } }
        }
        eprintln!("gate on speech-like: {open}/{lit} loud frames pass");
        assert!(open * 10 >= lit * 9, "gate closed on speech: {open}/{lit}");
    }

    #[test]
    fn denoise_enable_toggle_is_click_free_and_aligned() {
        let n = 3 * SRU;
        let x = add(&speech_like(n, 0.5, 61), &white(n, 0.01, 62));
        let render = |toggle: Option<usize>, fixed: f32| {
            let (mut fx, pb, _mb) = make();
            pb.set(p::ENABLE, fixed);
            fx.update_params(true);
            fx.en_s = fx.enable_tgt;
            let pb2 = pb.clone();
            run_with(&mut fx, &x, &x, FRAME, move |k| {
                if let Some(every) = toggle { if k > 0 && k % every == 0 { pb2.set(p::ENABLE, 1.0 - pb2.get(p::ENABLE)); } }
            }).0
        };
        let on = render(None, 1.0);
        let off = render(None, 0.0);
        let tog = render(Some(37), 1.0);
        // Off = the dry signal delayed by exactly 480 samples.
        assert!(off[FRAME..].iter().zip(&x).all(|(a, b)| a.to_bits() == b.to_bits()));
        // Toggled output = a crossfade of two aligned renders: no step beyond theirs plus the
        // fade's own slope (|on - off| / 960 per sample).
        let lim = max_step(&on).max(max_step(&off));
        let diff = on.iter().zip(&off).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        let got = max_step(&tog);
        eprintln!("enable toggle: max step {got:.5}, refs {lim:.5}, max |on-off| {diff:.5}");
        assert!(got <= lim + diff / ENABLE_FADE_SAMPLES + 1e-6, "click: {got} > {lim}");
        assert!(tog.iter().zip(on.iter().zip(&off)).all(|(t, (a, b))| *t >= a.min(*b) - 1e-6 && *t <= a.max(*b) + 1e-6));
    }

    #[test]
    fn denoise_odd_block_sizes_match_480_blocks() {
        let n = 2 * SRU;
        let l = add(&speech_like(n, 0.5, 71), &white(n, 0.01, 72));
        let r = add(&speech_like(n, 0.4, 73), &white(n, 0.01, 74));
        let (mut fx, _pb, _mb) = make();
        let (rl, rr) = run(&mut fx, &l, &r);
        for sizes in [&[100usize][..], &[7, 333, 480, 1024, 2000, 960, 1][..], &[960][..], &[1500][..]] {
            let (mut fx, _pb, _mb) = make();
            let (mut ol, mut or) = (Vec::new(), Vec::new());
            let (mut i, mut k) = (0, 0);
            while i < n {
                let b = sizes[k % sizes.len()].min(n - i);
                let (mut bl, mut br) = (l[i..i + b].to_vec(), r[i..i + b].to_vec());
                fx.process(&mut bl, &mut br);
                ol.extend_from_slice(&bl);
                or.extend_from_slice(&br);
                i += b;
                k += 1;
            }
            let e = (0..=FRAME).find(|&e| ol[e..].iter().zip(&rl).all(|(a, b)| a.to_bits() == b.to_bits())
                && or[e..].iter().zip(&rr).all(|(a, b)| a.to_bits() == b.to_bits()));
            let e = e.unwrap_or_else(|| panic!("sizes {sizes:?}: not a delayed copy of the 480-block output"));
            assert!(ol[..e].iter().all(|v| *v == 0.0));
            let want = if sizes.iter().all(|s| s % FRAME == 0) { 0 } else { FRAME };
            assert_eq!(e, want, "sizes {sizes:?}");
            eprintln!("sizes {sizes:?}: extra FIFO delay {e}");
        }
    }

    #[test]
    fn denoise_meters_track_levels() {
        let x = add(&speech_like(SRU, 0.5, 81), &white(SRU, 0.01, 82));
        let (mut fx, _pb, mb) = make();
        run(&mut fx, &x, &x);
        let pk_in = mb.take(m::PK_IN);
        assert!((pk_in - x.iter().fold(0.0f32, |a, v| a.max(v.abs()))).abs() < 1e-6);
        assert!(mb.take(m::PK_OUT) > 0.1);
        assert_eq!(mb.load(m::LED_FAULT), 0.0);
    }

    // ---------------------------------------------------------------------------------
    // Speech quality (needs a real speech recording; synthetic "voice" proves nothing).
    //   TAPEHAND_SPEECH_WAV=path\to\speech_48k.wav cargo test -p tapehand-engine --lib \
    //     denoise_speech_quality -- --ignored --nocapture
    // ---------------------------------------------------------------------------------

    /// Minimal RIFF/WAVE reader: PCM16 / PCM24 / float32, any channel count (mixed to mono).
    fn read_wav_mono(path: &str) -> (u32, Vec<f32>) {
        let b = std::fs::read(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
        assert!(b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WAVE", "not a RIFF/WAVE file");
        let u16le = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        let u32le = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let (mut fmt, mut data) = (None, None);
        let mut o = 12;
        while o + 8 <= b.len() {
            let (id, len) = (&b[o..o + 4], u32le(o + 4) as usize);
            let body = o + 8;
            let end = (body + len).min(b.len());
            if id == b"fmt " { fmt = Some((u16le(body), u16le(body + 2) as usize, u32le(body + 4), u16le(body + 14))); }
            if id == b"data" { data = Some((body, end)); }
            o = body + len + (len & 1);
        }
        let (tag, ch, rate, bits) = fmt.expect("no fmt chunk");
        let (s, e) = data.expect("no data chunk");
        let bps = (bits as usize) / 8;
        let frames = (e - s) / (bps * ch);
        let float = tag == 3 || (tag == 0xFFFE && bits == 32);
        let mut out = Vec::with_capacity(frames);
        for f in 0..frames {
            let mut acc = 0.0f32;
            for c in 0..ch {
                let q = s + (f * ch + c) * bps;
                acc += match (float, bits) {
                    (true, 32) => f32::from_le_bytes([b[q], b[q + 1], b[q + 2], b[q + 3]]),
                    (false, 16) => i16::from_le_bytes([b[q], b[q + 1]]) as f32 / 32768.0,
                    (false, 24) => ((i32::from_le_bytes([0, b[q], b[q + 1], b[q + 2]]) >> 8) as f32) / 8_388_608.0,
                    _ => panic!("unsupported WAV format tag {tag} / {bits} bits"),
                };
            }
            out.push(acc / ch as f32);
        }
        (rate, out)
    }

    fn si_sdr(est: &[f32], clean: &[f32]) -> f64 {
        let n = est.len().min(clean.len());
        let (mut sc, mut ss) = (0.0f64, 0.0f64);
        for i in 0..n { sc += est[i] as f64 * clean[i] as f64; ss += clean[i] as f64 * clean[i] as f64; }
        let a = sc / ss;
        let (mut ts, mut te) = (0.0f64, 0.0f64);
        for i in 0..n {
            let t = a * clean[i] as f64;
            let e = est[i] as f64 - t;
            ts += t * t;
            te += e * e;
        }
        10.0 * (ts / te.max(1e-20)).log10()
    }

    /// Pink noise (Paul Kellet's refined filter) from uniform white.
    fn pink(n: usize, seed: u64) -> Vec<f32> {
        let mut g = Lcg(seed);
        let mut b = [0.0f32; 7];
        (0..n).map(|_| {
            let w = g.bi();
            b[0] = 0.99886 * b[0] + w * 0.0555179;
            b[1] = 0.99332 * b[1] + w * 0.0750759;
            b[2] = 0.96900 * b[2] + w * 0.1538520;
            b[3] = 0.86650 * b[3] + w * 0.3104856;
            b[4] = 0.55000 * b[4] + w * 0.5329522;
            b[5] = -0.7616 * b[5] - w * 0.0168980;
            let y = b[0] + b[1] + b[2] + b[3] + b[4] + b[5] + b[6] + w * 0.5362;
            b[6] = w * 0.115926;
            y
        }).collect()
    }

    #[test]
    #[ignore = "needs TAPEHAND_SPEECH_WAV (a real 48 kHz speech recording)"]
    fn denoise_speech_quality_si_sdr() {
        let path = std::env::var("TAPEHAND_SPEECH_WAV").expect("set TAPEHAND_SPEECH_WAV to a 48 kHz speech WAV");
        let (rate, clean) = read_wav_mono(&path);
        assert_eq!(rate, SAMPLE_RATE, "the speech WAV must be 48 kHz");
        assert!(clean.len() > 2 * SRU, "need at least 2 s of speech");
        let n = clean.len();
        // Latency on real speech, raw cross-correlation (no pre-emphasis): wet path and default.
        for limit in [LIMIT_FULL, 24.0] {
            let (mut fx, pb, _mb) = make();
            pb.set(p::LIMIT, limit);
            fx.update_params(true);
            fx.lim_g_s = fx.lim_g_tgt;
            let m = n.min(3 * SRU);
            let (out, _) = run(&mut fx, &clean[..m], &clean[..m]);
            let lag = xcorr_lag(&clean[..m], &out, 1024);
            eprintln!("real speech, limit {limit}: raw xcorr lag {lag}");
            assert_eq!(lag, 480, "limit {limit}");
        }
        let p_clean = clean.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / n as f64;
        let mut worst = f64::MAX;
        for (noise_name, noise) in [("white", white(n, 1.0, 91)), ("pink", pink(n, 92))] {
            let p_noise = noise.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / n as f64;
            for snr in [0.0f64, 5.0, 10.0] {
                let k = (p_clean / p_noise / 10f64.powf(snr / 10.0)).sqrt() as f32;
                let noisy: Vec<f32> = clean.iter().zip(&noise).map(|(c, w)| c + k * w).collect();
                let (mut fx, _pb, _mb) = make();
                let (out, _) = run(&mut fx, &noisy, &noisy);
                let before = si_sdr(&noisy, &clean);
                let after = si_sdr(&out[FRAME..], &clean[..n - FRAME]);
                eprintln!("{noise_name:>5} noise, SNR {snr:>4} dB: SI-SDR {before:6.2} -> {after:6.2} dB ({:+.2})", after - before);
                worst = worst.min(after - before);
                assert!(after - before >= 2.5, "{noise_name} @ {snr} dB: SI-SDR gain {:.2} dB < 2.5", after - before);
            }
        }
        eprintln!("worst SI-SDR gain {worst:+.2} dB");
    }
}
