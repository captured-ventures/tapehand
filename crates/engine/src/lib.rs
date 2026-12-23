//! tapehand-engine: the mixing engine (single master clock thread).
//!
//! Threading model
//! - [Engine::start] spawns ONE engine thread (MMCSS Pro Audio) that ticks every BLOCK_FRAMES
//!   (10 ms) on an absolute-deadline high-resolution waitable timer.
//! - The [EngineHandle] lives on the UI/control thread. Every mutation is a [Command] pushed into a
//!   lock-free rtrb queue, drained at the top of each tick. Meters/stats are atomics.
//! - Nothing is allocated or freed on the engine thread: channel strips are built on the caller side
//!   and moved in; anything removed (effects, consumers, producers, strips) is pushed back on a
//!   return queue and dropped by [EngineHandle::collect_garbage] (call it every UI frame).
//! - Routing: each strip's post-fader signal goes to the BED (ducked; default), to DIRECT
//!   (duck off) or, for MIC strips, to the ducker KEY and DIRECT. Master = ducker(bed, key) +
//!   direct, then master gain -> loudness master (auto-ride -> true-peak limiter, both off by
//!   default) -> soft clip -> meters + loudness meter -> outputs. See [ducker::MsDucker] and
//!   [loudness]. The engine thread warms Voice Clean's per-thread FFT cache before its loop.
//!   Toggling MIC / DUCK crossfades the strip between the buses over [ROUTE_FADE_FRAMES]
//!   (equal-gain: bed and direct carry the same coherent signal), so a toggle while the ducker
//!   is engaged doesn't step by DEPTH.
//! - Mix buses: up to [MAX_BUSES]. [BusId::STREAM] is the
//!   master above (same processing order, bit-identical to the pre-bus engine); the others
//!   ([BusId::MONITOR], 2, 3) are fed by per-channel SENDS (tap: input / pre-fader / post-fader),
//!   each with its own bed/direct split, its own ducker shelves (one shared key detector), gain,
//!   mute, soft clip, meters and outputs. In [SoloMode::Cue], SOLO is a monitor-only CUE: it
//!   replaces what MONITOR plays and never touches STREAM.
//! - Effect returns ([Command::SetBusReturn], [Command::InsertBusEffect]): a bus can have its own
//!   insert chain, and a RETURN bus is added to STREAM after the ducker and before the master
//!   gain, so everything the master does covers it too. With no return bus nothing is added
//!   (bit-identical).
//! - Top of every strip (after the input ring, before taps / inserts / meters): capture
//!   compensation ([EngineHandle::set_capture_boost], with a guard that drops it when the input
//!   gets far too loud) and the input mode ([InputMode]: stereo / mono sum / input 1 / input 2,
//!   [EngineHandle::set_input_mode]); the mono hint ([EngineHandle::input_mono_hint]) measures
//!   between the two, only while asked. All of it is skipped at the defaults (bit-identical).
//! - [EngineHandle::shutdown] / Drop stops the thread and drops the remaining engine state on the
//!   CALLER's thread (so e.g. VST3 processors are released where they were created).
//! - Offline: [offline::Renderer] drives the same engine state synchronously (no thread, no
//!   rings) from in-memory track buffers, for deterministic file renders.

mod atomic;
pub mod broadcast;
pub mod compressor;
pub mod delay;
pub mod denoise;
mod dsp;
pub mod ducker;
pub mod effects;
pub mod eq;
#[cfg(test)]
mod legacy_v1;
pub mod loudness;
pub mod offline;
pub mod params;
pub mod reverb;
pub mod truepeak;
pub mod selftest;
mod timer;
pub mod tone;

pub use atomic::AtomicF32;
pub use tapehand_core;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use ducker::{DuckDetector, DuckShelves, MsDucker, DUCKER_METERS, DUCKER_PARAMS};
use loudness::{LoudnessControl, LoudnessMaster, LoudnessMeter, LOUDNESS_METERS, LOUDNESS_PARAMS};
use params::{MeterBank, ParamBank};
use tapehand_core::{db_to_gain, rtrb, AudioEffect, SampleConsumer, SampleProducer, BLOCK_FRAMES, CHANNELS, SAMPLE_RATE};

/// Max channel strips (preallocated slot table).
pub const MAX_CHANNELS: usize = 64;
/// Max inserts per channel.
pub const MAX_INSERTS: usize = 16;
/// Max outputs (NDI send, monitor device, test taps...), over all buses.
pub const MAX_OUTPUTS: usize = 8;
/// Mix buses: [BusId::STREAM], [BusId::MONITOR] and six spares.
pub const MAX_BUSES: usize = 8;
/// Longest insert latency (samples) a BYPASSED insert reproduces with its delay line (so toggling
/// bypass doesn't move the channel in time). Longer reported latencies are delayed by this much.
pub const MAX_BYPASS_DELAY: usize = 4096;
/// Default steady-state input latency target, in blocks (see [EngineHandle::set_input_latency]).
pub const DEFAULT_TARGET_BLOCKS: usize = 2;
/// Default hard cap of buffered input, in blocks.
pub const DEFAULT_MAX_BLOCKS: usize = 10;

const CMD_CAPACITY: usize = 1024;
const GARBAGE_CAPACITY: usize = 2048;
/// Window (ticks) over which the minimum input fill is tracked for drift trimming.
const TRIM_WINDOW_TICKS: u32 = 30;
/// Adaptive-rate input: max deviation of the read ratio from 1.0 (1000 ppm = 1.7 cents).
const RS_MAX_DEV: f32 = 1.0e-3;
/// Ratio deviation per frame of (smoothed) fill error: full correction at 240 frames off target.
const RS_GAIN: f32 = RS_MAX_DEV / 240.0;
/// Fill smoothing per tick (time constant ~1 s); the control loop itself settles in ~5 s.
const RS_EMA_ALPHA: f32 = 0.01;
/// Fade length (frames) applied when a channel starves (fade-out) and when it resumes (fade-in).
const EDGE_FADE_FRAMES: usize = 64;
/// Routing crossfade when MIC / DUCK is toggled: 20 ms at 48 kHz. Long enough that moving a strip
/// between the (ducked) bed and direct is a smooth level change rather than a step of up to DEPTH
/// in the mid voice band; short enough to feel instant on a button press. Also the length of the
/// MONITOR cue and listen crossfades.
pub const ROUTE_FADE_FRAMES: usize = 960;
/// RMS meter integration time constant.
const RMS_TAU_S: f32 = 0.3;
/// Master soft-clip knee (linear below this, smoothly saturates to 1.0 above).
pub const SOFT_CLIP_KNEE: f32 = 0.9;
/// Gain glides interpolate along dB; a glide from / to silence starts / ends at this gain
/// (-80 dB) and then snaps to exactly 0.
const GLIDE_FLOOR: f64 = 1.0e-4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChannelId(pub u32);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OutputId(pub u32);

/// A mix bus. [BusId::STREAM] (0) is the master that goes on air; [BusId::MONITOR] (1) is what
/// the streamer hears; the others are spare. Valid ids are below [MAX_BUSES].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BusId(pub u8);
impl BusId {
    pub const STREAM: BusId = BusId(0);
    pub const MONITOR: BusId = BusId(1);
    #[inline]
    pub fn index(self) -> usize { self.0 as usize }
    #[inline]
    pub fn is_valid(self) -> bool { (self.0 as usize) < MAX_BUSES }
}

/// Where a channel's SEND to a (non-Stream) bus is taken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SendTap {
    /// The channel's input, before the inserts (channel pan and mute still apply).
    Input,
    /// After the inserts, before the Stream fader (channel pan and mute apply; the fader doesn't).
    PreFader,
    /// After the Stream fader / pan / mute (and in-place solo): the default.
    #[default]
    PostFader,
}

/// What SOLO does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SoloMode {
    /// Legacy solo-in-place: any solo cuts every unsoloed channel from every mix (STREAM included).
    #[default]
    InPlace,
    /// Monitor-only CUE: soloed channels (post-fader) replace what MONITOR plays; STREAM is never
    /// touched.
    Cue,
}

/// What a non-Stream bus plays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Listen {
    /// Its own mix (its sends).
    #[default]
    Own,
    /// Another (lower-numbered) bus's final output, e.g. MONITOR listening to STREAM: "hear what
    /// the stream hears". The bus fader still applies. Ignored for STREAM itself.
    Bus(BusId),
}

/// How a strip reads its stereo input (interfaces often deliver one mic per side of a stereo
/// pair). Applied at the very top of the strip, before the inserts, the meters and every send
/// tap. A change crossfades over one block. With identical L/R the pan law acts as a mono panner
/// (see [pan_gains]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum InputMode {
    /// L and R as they come (default; the strip is untouched).
    #[default]
    Stereo,
    /// Mono: L = R = (L + R) / 2.
    MonoSum,
    /// Input 1 only: L = R = L.
    Left,
    /// Input 2 only: L = R = R.
    Right,
}
impl InputMode {
    /// True for the modes that make L == R.
    pub fn is_mono(self) -> bool { self != InputMode::Stereo }
    #[inline]
    fn map(self, l: f32, r: f32) -> (f32, f32) {
        match self {
            InputMode::Stereo => (l, r),
            InputMode::MonoSum => { let m = (l + r) * 0.5; (m, m) }
            InputMode::Left => (l, l),
            InputMode::Right => (r, r),
        }
    }
    /// Published hint code (0 = no hint).
    fn code(hint: Option<InputMode>) -> u32 {
        match hint { None | Some(InputMode::Stereo) => 0, Some(InputMode::MonoSum) => 1, Some(InputMode::Left) => 2, Some(InputMode::Right) => 3 }
    }
    fn from_code(c: u32) -> Option<InputMode> {
        match c { 1 => Some(InputMode::MonoSum), 2 => Some(InputMode::Left), 3 => Some(InputMode::Right), _ => None }
    }
}

/// Mono hint: a side whose window peak stays below this (-60 dBFS) is "silent".
pub const HINT_SILENT: f32 = 0.001;
/// Mono hint: the louder side must peak at least here (-50 dBFS) for a window to count at all.
pub const HINT_SIGNAL: f32 = 0.003_162_278;
/// Mono hint: L and R peak and RMS within this many dB (and correlated) = "the same signal".
pub const HINT_MATCH_DB: f32 = 0.5;
/// Mono hint: minimum L/R correlation for "the same signal".
pub const HINT_CORR: f32 = 0.98;
/// Mono hint window: 150 blocks = 1.5 s of input.
pub const HINT_WINDOW_BLOCKS: u32 = 150;

/// Capture compensation range (dB): [EngineHandle::set_capture_boost] clamps to 0..=this.
pub const CAPTURE_BOOST_MAX_DB: f32 = 80.0;
/// Capture compensation ramp on a change: 20 ms.
pub const BOOST_RAMP_FRAMES: u32 = 960;
/// Boost guard: ramp to 0 dB over 1.5 ms when it trips.
pub const BOOST_GUARD_RAMP_FRAMES: u32 = 72;
/// Boost guard: trips when a block's pre-boost peak x the boost would exceed this (+6 dBFS).
/// A compensated input (an app attenuated by N dB in Windows, boosted by N dB here) can't get
/// there unless the attenuation went away behind our back; the 6 dB margin keeps an app that
/// itself plays slightly over full scale (float) from tripping it.
pub const BOOST_GUARD_CEILING: f32 = 2.0;

/// Raw-input statistics of one hint window (before the input mode).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InputStats {
    /// Sample peak, L / R.
    pub peak: [f32; 2],
    /// Mean square, L / R.
    pub ms: [f32; 2],
    /// Normalised L/R correlation sum(LR) / sqrt(sum(L²) sum(R²)) (0 when a side is all zero).
    pub corr: f32,
}
impl InputStats {
    /// Measure a stretch of planar input (tests, offline use).
    pub fn measure(l: &[f32], r: &[f32]) -> Self {
        let mut a = HintAcc::default();
        a.add(l, r);
        a.stats(l.len().min(r.len()))
    }
    /// The louder side peaks at [HINT_SIGNAL] or more (a window without signal says nothing).
    pub fn has_signal(&self) -> bool { self.peak[0].max(self.peak[1]) >= HINT_SIGNAL }
}

/// Does this input look mono? Pure and cheap. Some(Left) when R is silent (< -60 dBFS) while L
/// has signal, Some(Right) the other way round, Some(MonoSum) when L and R carry the same signal
/// (peak and RMS within [HINT_MATCH_DB], correlation > [HINT_CORR]); None for a stereo-looking or
/// silent input.
pub fn mono_hint(s: &InputStats) -> Option<InputMode> {
    if !s.has_signal() { return None; }
    let [pl, pr] = s.peak;
    if pr < HINT_SILENT { return Some(InputMode::Left); }
    if pl < HINT_SILENT { return Some(InputMode::Right); }
    let [ml, mr] = s.ms;
    if ml <= 0.0 || mr <= 0.0 { return None; }
    let peak_db = (20.0 * (pl / pr).log10()).abs();
    let rms_db = (10.0 * (ml / mr).log10()).abs();
    (peak_db <= HINT_MATCH_DB && rms_db <= HINT_MATCH_DB && s.corr > HINT_CORR).then_some(InputMode::MonoSum)
}

/// Mono-hint accumulator (engine thread, per strip). Only runs while the hint is asked for.
#[derive(Clone, Copy, Debug, Default)]
struct HintAcc {
    blocks: u32,
    /// Frames added (blocks x BLOCK_FRAMES on the live engine).
    frames: usize,
    ll: f64,
    rr: f64,
    lr: f64,
    peak: [f32; 2],
}
impl HintAcc {
    fn add(&mut self, l: &[f32], r: &[f32]) {
        let (mut ll, mut rr, mut lr) = (0.0f32, 0.0f32, 0.0f32);
        let (mut pl, mut pr) = (self.peak[0], self.peak[1]);
        for (&a, &b) in l.iter().zip(r) {
            ll += a * a;
            rr += b * b;
            lr += a * b;
            pl = pl.max(a.abs());
            pr = pr.max(b.abs());
        }
        self.ll += ll as f64;
        self.rr += rr as f64;
        self.lr += lr as f64;
        self.peak = [pl, pr];
    }
    fn stats(&self, frames: usize) -> InputStats {
        let f = frames.max(1) as f64;
        let corr = if self.ll > 0.0 && self.rr > 0.0 { (self.lr / (self.ll * self.rr).sqrt()) as f32 } else { 0.0 };
        InputStats { peak: self.peak, ms: [(self.ll / f) as f32, (self.rr / f) as f32], corr }
    }
}

/// What a [Command::Glide] moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GlideParam {
    /// On [BusId::STREAM]: the channel fader. On another bus: the channel's send level to it.
    Gain,
    /// The channel's pan (the bus is ignored).
    Pan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    /// Command queue full (engine stalled?). Retry later.
    QueueFull,
    UnknownChannel,
    UnknownOutput,
    TooManyChannels,
    TooManyOutputs,
    /// Bus id >= [MAX_BUSES].
    UnknownBus,
}
impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{self:?}") }
}
impl std::error::Error for EngineError {}

// ---------------------------------------------------------------------------------------------
// Shared (atomic) state

#[derive(Default)]
struct MeterAtomics {
    /// Max-since-last-read peaks (reader resets them).
    peak: [AtomicF32; 2],
    peak_pre: [AtomicF32; 2],
    /// Smoothed RMS (300 ms), overwritten each tick.
    rms: [AtomicF32; 2],
}
impl MeterAtomics {
    fn read(&self) -> Meter {
        Meter {
            peak: [self.peak[0].take(), self.peak[1].take()],
            peak_pre: [self.peak_pre[0].take(), self.peak_pre[1].take()],
            rms: [self.rms[0].load(), self.rms[1].load()],
        }
    }
}

/// Linear meter values. `peak`/`peak_pre` are the max since the previous read (reading resets
/// them, so read from ONE place, normally the UI at 60 fps). `rms` is a 300 ms running RMS.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Meter {
    /// Post-fader (post pan/mute) sample peak, L/R.
    pub peak: [f32; 2],
    /// Pre-fader (post-insert) sample peak, L/R. For a bus this equals the pre-clip peak.
    pub peak_pre: [f32; 2],
    /// Post-fader RMS, L/R.
    pub rms: [f32; 2],
}

#[derive(Default)]
struct ChannelShared {
    meters: MeterAtomics,
    underruns: AtomicU64,
    starved_ticks: AtomicU64,
    rate_ppm: AtomicF32,
    trimmed_frames: AtomicU64,
    buffered_frames: AtomicU64,
    /// Sum of the inserts' reported latencies (bypassed ones included: bypass keeps the
    /// latency), refreshed every block.
    latency: AtomicU32,
    /// Mono hint: set by the reader ([EngineHandle::input_mono_hint]); the engine measures one
    /// window per request (nothing while nobody asks) and publishes [InputMode::code] in `hint`
    /// for windows that had signal.
    hint_want: AtomicBool,
    hint: AtomicU32,
    /// Latched by the engine when the boost guard drops the capture boost to 0 dB.
    boost_guard: AtomicBool,
}
impl ChannelShared {
    /// Ask for (another) hint window and return the last published hint.
    fn mono_hint(&self) -> Option<InputMode> {
        self.hint_want.store(true, Ordering::Relaxed);
        InputMode::from_code(self.hint.load(Ordering::Relaxed))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChannelStats {
    /// Times the input ran dry while playing (each one is a single gap: the channel fades out,
    /// waits until the ring holds the target fill again, then fades back in).
    pub underruns: u64,
    /// Ticks that produced silence because the input was (re)buffering, including the initial
    /// fill after the input is attached and any time the source delivers nothing (e.g. a
    /// loopback of a silent device).
    pub starved_ticks: u64,
    /// Current adaptive read-rate correction in ppm (+ = reading faster: the source runs fast).
    pub rate_ppm: f32,
    /// Frames discarded to bound latency (source running faster than the engine clock / bursts).
    pub trimmed_frames: u64,
    /// Frames currently buffered in the input ring.
    pub buffered_frames: u64,
}

#[derive(Default)]
struct EngineShared {
    /// Per-bus meters; index 0 (STREAM) is the master ([EngineHandle::master_meters]).
    bus_meters: [MeterAtomics; MAX_BUSES],
    load: AtomicF32,
    load_max: AtomicF32,
    ticks: AtomicU64,
    resyncs: AtomicU64,
    /// STREAM samples that went above the soft-clip knee.
    clipped_samples: AtomicU64,
    /// Per-bus processing latency after the channel mix (samples), refreshed every block:
    /// STREAM = the loudness master's (0, or LIM_LATENCY while the limiter is engaged).
    bus_latency: [AtomicU32; MAX_BUSES],
}
impl EngineShared {
    /// The STREAM (master) meters.
    fn master(&self) -> &MeterAtomics { &self.bus_meters[0] }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EngineStats {
    /// Smoothed fraction of the 10 ms block spent processing (0.0..1.0+).
    pub load: f32,
    /// Max load since previous call to [EngineHandle::stats].
    pub load_max: f32,
    pub ticks: u64,
    /// Times the clock fell > 5 blocks behind and resynchronised.
    pub resyncs: u64,
    /// Master (STREAM) samples that went above the soft-clip knee.
    pub clipped_samples: u64,
    pub sample_rate: u32,
    pub block_frames: usize,
}

#[derive(Default)]
struct OutputShared {
    dropped_blocks: AtomicU64,
}

// ---------------------------------------------------------------------------------------------
// Engine-thread state

/// Per-sample glide (snapshot recall): a gain moves geometrically (linear in dB) between
/// max(from, -80 dB) and max(to, -80 dB) and lands exactly on `to` (also 0); a pan moves linearly.
/// Never overshoots the target, so it is monotonic.
#[derive(Clone, Copy, Debug, Default)]
struct Glide {
    left: u32,
    v: f64,
    step: f64,
    target: f32,
    up: bool,
    lin: bool,
}

impl Glide {
    fn gain(from: f32, to: f32, frames: u32) -> Self {
        let (a, b) = ((from.max(0.0) as f64).max(GLIDE_FLOOR), (to.max(0.0) as f64).max(GLIDE_FLOOR));
        let step = (b / a).powf(1.0 / frames.max(1) as f64);
        Self { left: frames, v: a, step, target: to.max(0.0), up: to >= from, lin: false }
    }
    fn linear(from: f32, to: f32, frames: u32) -> Self {
        let step = (to as f64 - from as f64) / frames.max(1) as f64;
        Self { left: frames, v: from as f64, step, target: to, up: to >= from, lin: true }
    }
    #[inline]
    fn active(&self) -> bool { self.left > 0 }
    /// Next per-sample value (the target once done).
    #[inline]
    fn next(&mut self) -> f32 {
        if self.left == 0 { return self.target; }
        self.left -= 1;
        if self.left == 0 { return self.target; }
        self.v = if self.lin { self.v + self.step } else { self.v * self.step };
        let x = self.v as f32;
        if self.up { x.min(self.target) } else { x.max(self.target) }
    }
}

/// Fixed delay used while an insert with latency is bypassed (and to feed the bypass
/// crossfade). Built on the caller's side; a channel owns MAX_INSERTS of them.
struct BypassLine {
    l: Box<[f32]>,
    r: Box<[f32]>,
    w: usize,
}

impl BypassLine {
    fn new() -> Self {
        Self { l: vec![0.0; MAX_BYPASS_DELAY].into_boxed_slice(), r: vec![0.0; MAX_BYPASS_DELAY].into_boxed_slice(), w: 0 }
    }
    fn clear(&mut self) {
        self.l.fill(0.0);
        self.r.fill(0.0);
        self.w = 0;
    }
    /// Record the input (keeps the history current while the insert runs).
    fn push(&mut self, l: &[f32], r: &[f32]) {
        const MASK: usize = MAX_BYPASS_DELAY - 1;
        for (&a, &b) in l.iter().zip(r) {
            self.l[self.w] = a;
            self.r[self.w] = b;
            self.w = (self.w + 1) & MASK;
        }
    }
    /// In place: x <- x delayed by `lat` (1..=MAX_BYPASS_DELAY) samples.
    fn delay(&mut self, l: &mut [f32], r: &mut [f32], lat: usize) {
        const MASK: usize = MAX_BYPASS_DELAY - 1;
        for (a, b) in l.iter_mut().zip(r.iter_mut()) {
            let rd = self.w.wrapping_sub(lat) & MASK;
            let (dl, dr) = (self.l[rd], self.r[rd]);
            self.l[self.w] = *a;
            self.r[self.w] = *b;
            *a = dl;
            *b = dr;
            self.w = (self.w + 1) & MASK;
        }
    }
}
const _: () = assert!(MAX_BYPASS_DELAY.is_power_of_two() && BLOCK_FRAMES <= ducker::MAX_CHUNK);

struct EffectSlot {
    fx: Box<dyn AudioEffect>,
    bypass: bool,
    /// Wet amount: 1.0 = running, 0.0 = bypassed; moves over one block on a toggle.
    mix: f32,
    /// Frames the effect still runs (output discarded) before it fades back in, so a latent
    /// insert's buffers hold current audio when it becomes audible again.
    preroll: u32,
    /// Delay matching the effect's latency while bypassed (None only if the pool ran dry).
    line: Option<BypassLine>,
}

/// One channel's send to one (non-Stream) bus.
#[derive(Clone, Copy, Debug)]
struct SendState {
    /// Linear send level (default 1.0 = 0 dB: a new bus mirrors the Stream mix, un-ducked).
    gain: f32,
    mute: bool,
    /// Requested tap.
    tap: SendTap,
    /// Tap in use: a tap change fades the send out, switches, and fades back in.
    cur_tap: SendTap,
    /// Send level at the end of the last block (ramp start).
    g: f32,
    /// Per side factor at the end of the last block: on/off x (pan for the pre taps).
    k: [f32; 2],
    glide: Glide,
}

impl Default for SendState {
    fn default() -> Self {
        Self { gain: 1.0, mute: false, tap: SendTap::PostFader, cur_tap: SendTap::PostFader, g: 1.0, k: [0.0; 2], glide: Glide::default() }
    }
}

impl SendState {
    /// Is this send (still) contributing anything?
    #[inline]
    fn live(&self) -> bool { self.k != [0.0, 0.0] || (!self.mute && self.gain > 0.0) || self.glide.active() }
    /// Where the per side factors are heading. The post-fader signal already carries the pan and
    /// the mute / solo gate (`audible`).
    #[inline]
    fn target(&self, audible: bool, pan: f32) -> [f32; 2] {
        let on = !self.mute && self.tap == self.cur_tap && (self.cur_tap == SendTap::PostFader || audible);
        if !on {
            [0.0, 0.0]
        } else if self.cur_tap == SendTap::PostFader {
            [1.0, 1.0]
        } else {
            let (pl, pr) = pan_gains(pan);
            [pl, pr]
        }
    }
}

/// A channel strip as owned by the engine thread. Built (with all buffers) on the caller side.
pub struct Channel {
    id: ChannelId,
    input: Option<SampleConsumer>,
    /// Offline source ([offline::Renderer] only): when set it feeds the strip directly and the
    /// ring input above is never read (no adaptive-rate reader, no trimming, no rebuffering).
    buffer: Option<offline::BufferSource>,
    inserts: Vec<EffectSlot>,
    gain: f32,
    pan: f32,
    mute: bool,
    solo: bool,
    /// Voice source: summed (post-fader) into the ducker key and straight into the mix; never ducked.
    mic: bool,
    /// Ducked by the voice ducker (ignored when `mic` is set).
    duck: bool,
    /// Smoothed routing: fraction of the strip sent to the BED (the rest goes to DIRECT) and
    /// fraction sent to the ducker KEY. Ramp linearly toward [Channel::bed_target] /
    /// [Channel::key_target] over [ROUTE_FADE_FRAMES]; exactly 0.0 or 1.0 when steady. The same
    /// bed/direct split applies on every bus.
    bed_frac: f32,
    key_frac: f32,
    cur_g: [f32; 2],
    ms: [f32; 2],
    min_fill: usize,
    window_ticks: u32,
    /// Input is playing (false: rebuffering until the ring holds target + one block).
    primed: bool,
    /// Adaptive-rate reader: smoothed pre-read fill, fractional read position, the last three
    /// consumed input frames and a scratch window (history + new frames), all preallocated.
    fill_ema: f32,
    rs_pos: f64,
    hist: [[f32; 2]; 3],
    wl: Vec<f32>,
    wr: Vec<f32>,
    left: Vec<f32>,
    right: Vec<f32>,
    // ---- buses ----
    /// Sends to the buses; index 0 (STREAM) is unused (the Stream feed is the fader itself).
    sends: [SendState; MAX_BUSES],
    /// Cue (Monitor-only solo) level ramp, 0..1.
    cue_g: f32,
    /// Audible (mute / in-place solo) at the end of the last block, 0.0 or 1.0 (glide path).
    gate: f32,
    gain_glide: Glide,
    pan_glide: Glide,
    /// Input mode: the target, and the mode the last block ended on (they differ for the one
    /// block that crossfades after a change).
    input_mode: InputMode,
    mode_cur: InputMode,
    /// Mono-hint window in progress.
    hint: HintAcc,
    /// Capture compensation (linear, >= 1): target, gain at the end of the last block, the target
    /// the running ramp heads for, its per-sample factor and the samples it has left.
    boost: f32,
    boost_cur: f32,
    boost_to: f32,
    boost_k: f32,
    boost_left: u32,
    /// Tap copies (made only while some send uses them), send scratch, insert scratch.
    in_l: Vec<f32>,
    in_r: Vec<f32>,
    pre_l: Vec<f32>,
    pre_r: Vec<f32>,
    snd_l: Vec<f32>,
    snd_r: Vec<f32>,
    fx_l: Vec<f32>,
    fx_r: Vec<f32>,
    /// Pool of bypass delay lines (one per possible insert); a slot borrows one while it lives.
    spare_lines: Vec<BypassLine>,
    shared: Arc<ChannelShared>,
}

impl Channel {
    fn new(id: ChannelId, shared: Arc<ChannelShared>) -> Self {
        let mut spare_lines = Vec::with_capacity(MAX_INSERTS);
        for _ in 0..MAX_INSERTS { spare_lines.push(BypassLine::new()); }
        Self::build(id, shared, spare_lines, true)
    }

    /// Offline strip: skips the 512 KB bypass-line pool and live resampler scratch (bypass lines
    /// are allocated on demand by [offline::Renderer] only when a latent insert is bypassed).
    fn new_offline(id: ChannelId, shared: Arc<ChannelShared>) -> Self {
        Self::build(id, shared, Vec::new(), false)
    }

    fn build(id: ChannelId, shared: Arc<ChannelShared>, spare_lines: Vec<BypassLine>, live_scratch: bool) -> Self {
        Self {
            id,
            input: None,
            buffer: None,
            inserts: Vec::with_capacity(MAX_INSERTS),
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
            min_fill: usize::MAX,
            window_ticks: 0,
            primed: false,
            fill_ema: 0.0,
            rs_pos: 0.0,
            hist: [[0.0; 2]; 3],
            wl: if live_scratch { vec![0.0; BLOCK_FRAMES + 16] } else { Vec::new() },
            wr: if live_scratch { vec![0.0; BLOCK_FRAMES + 16] } else { Vec::new() },
            left: vec![0.0; BLOCK_FRAMES],
            right: vec![0.0; BLOCK_FRAMES],
            sends: [SendState::default(); MAX_BUSES],
            cue_g: 0.0,
            gate: 0.0,
            gain_glide: Glide::default(),
            pan_glide: Glide::default(),
            input_mode: InputMode::Stereo,
            mode_cur: InputMode::Stereo,
            hint: HintAcc::default(),
            boost: 1.0,
            boost_cur: 1.0,
            boost_to: 1.0,
            boost_k: 1.0,
            boost_left: 0,
            in_l: vec![0.0; BLOCK_FRAMES],
            in_r: vec![0.0; BLOCK_FRAMES],
            pre_l: vec![0.0; BLOCK_FRAMES],
            pre_r: vec![0.0; BLOCK_FRAMES],
            snd_l: vec![0.0; BLOCK_FRAMES],
            snd_r: vec![0.0; BLOCK_FRAMES],
            fx_l: vec![0.0; BLOCK_FRAMES],
            fx_r: vec![0.0; BLOCK_FRAMES],
            spare_lines,
            shared,
        }
    }

    /// Where the routing fractions are heading: the whole strip to the bed iff !mic && duck.
    #[inline]
    fn bed_target(&self) -> f32 { if !self.mic && self.duck { 1.0 } else { 0.0 } }
    #[inline]
    fn key_target(&self) -> f32 { if self.mic { 1.0 } else { 0.0 } }

    /// Jump the routing fractions to their targets (no crossfade).
    fn snap_route(&mut self) {
        self.bed_frac = self.bed_target();
        self.key_frac = self.key_target();
    }

    /// After a MIC / DUCK change: snap when the strip is silent going into the next block (fresh
    /// strip not yet processed, e.g. a session restore's add + set_mic; or muted / fader at zero),
    /// so it starts at its target with no fade-in from the old routing. Otherwise the next
    /// blocks crossfade.
    fn route_changed(&mut self) {
        if self.cur_g == [0.0, 0.0] { self.snap_route(); }
    }

    /// Capture compensation, in place (the very first stage). Nothing at all at 0 dB (steady 1.0:
    /// bit-identical). A change ramps exponentially (dB-linear) over [BOOST_RAMP_FRAMES], landing
    /// exactly on the target. The guard checks the whole block before applying anything: if its
    /// pre-boost peak x the largest gain this block would apply exceeds [BOOST_GUARD_CEILING]
    /// (so a ramp up only trips on what it really reaches), the boost goes to 0 dB over
    /// [BOOST_GUARD_RAMP_FRAMES] starting at this block's first sample and the flag latches.
    #[cfg(test)]
    fn apply_boost(&mut self) { self.apply_boost_frames(BLOCK_FRAMES) }
    /// [Channel::apply_boost] on the first `n` frames.
    fn apply_boost_frames(&mut self, n: usize) {
        if self.boost_cur == 1.0 && self.boost == 1.0 { return; }
        if self.boost != self.boost_to { self.start_boost_ramp(BOOST_RAMP_FRAMES); }
        // the largest gain this block will apply (a ramp is monotonic)
        let g_end = if self.boost_left as usize <= n { self.boost } else { self.boost_cur * self.boost_k.powi(n as i32) };
        let g_max = self.boost_cur.max(g_end);
        if g_max > 1.0 && peak(&self.left[..n]).max(peak(&self.right[..n])) * g_max > BOOST_GUARD_CEILING {
            self.boost = 1.0;
            self.start_boost_ramp(BOOST_GUARD_RAMP_FRAMES);
            self.shared.boost_guard.store(true, Ordering::Relaxed);
        }
        let mut g = self.boost_cur;
        for (a, b) in self.left[..n].iter_mut().zip(self.right[..n].iter_mut()) {
            if self.boost_left > 0 {
                self.boost_left -= 1;
                g = if self.boost_left == 0 { self.boost } else { g * self.boost_k };
            }
            *a *= g;
            *b *= g;
        }
        self.boost_cur = g;
    }
    fn start_boost_ramp(&mut self, frames: u32) {
        self.boost_to = self.boost;
        self.boost_left = frames;
        self.boost_k = (self.boost / self.boost_cur).powf(1.0 / frames as f32);
    }

    /// Mono hint: add this block's raw input to the window when one is running or was asked for
    /// (otherwise one relaxed load); publish the verdict at the end of a window with signal.
    fn hint_block(&mut self, n: usize) {
        if self.hint.blocks == 0 {
            if !self.shared.hint_want.load(Ordering::Relaxed) { return; }
            self.shared.hint_want.store(false, Ordering::Relaxed);
        }
        self.hint.add(&self.left[..n], &self.right[..n]);
        self.hint.blocks += 1;
        self.hint.frames += n;
        if self.hint.blocks >= HINT_WINDOW_BLOCKS {
            let s = self.hint.stats(self.hint.frames);
            if s.has_signal() { self.shared.hint.store(InputMode::code(mono_hint(&s)), Ordering::Relaxed); }
            self.hint = HintAcc::default();
        }
    }

    /// Input mode stage, in place: nothing at all while steady Stereo (bit-identical); one
    /// block's linear crossfade from the previous mode after a change, landing exactly on the
    /// new mode at the last sample.
    fn apply_input_mode(&mut self, n: usize) {
        let (from, to) = (self.mode_cur, self.input_mode);
        self.mode_cur = to;
        let (l, r) = (&mut self.left[..n], &mut self.right[..n]);
        if from == to {
            match to {
                InputMode::Stereo => {}
                InputMode::MonoSum => for (a, b) in l.iter_mut().zip(r.iter_mut()) { let m = (*a + *b) * 0.5; *a = m; *b = m; },
                InputMode::Left => r.copy_from_slice(l),
                InputMode::Right => l.copy_from_slice(r),
            }
            return;
        }
        let n = l.len();
        for i in 0..n {
            let (a0, b0) = from.map(l[i], r[i]);
            let (a1, b1) = to.map(l[i], r[i]);
            if i + 1 == n {
                l[i] = a1;
                r[i] = b1;
            } else {
                let t = (i + 1) as f32 / n as f32;
                l[i] = a0 + (a1 - a0) * t;
                r[i] = b0 + (b1 - b0) * t;
            }
        }
    }

    /// The strip's insert chain on left/right ([run_chain]).
    fn run_inserts(&mut self, n: usize) -> u32 {
        run_chain(&mut self.inserts, &mut self.left[..n], &mut self.right[..n], &mut self.fx_l[..n], &mut self.fx_r[..n])
    }
}

/// Run an insert chain on left/right, in place (`fx_l` / `fx_r`: scratch, as long). Steady slots
/// behave exactly like the pre-bus engine (bypassed: skipped; running: processed), except that a
/// latent insert's delay line is fed while running and plays while bypassed (constant latency). A
/// bypass toggle crossfades wet/dry over one block. Returns the summed reported latency.
fn run_chain(slots: &mut [EffectSlot], left: &mut [f32], right: &mut [f32], fx_l: &mut [f32], fx_r: &mut [f32]) -> u32 {
    let n = left.len();
    let mut total = 0u32;
    for slot in slots.iter_mut() {
        let lat_raw = slot.fx.latency_samples();
        total = total.saturating_add(lat_raw);
        let lat = if slot.line.is_some() { (lat_raw as usize).min(MAX_BYPASS_DELAY) } else { 0 };
        let target = if slot.bypass { 0.0 } else { 1.0 };
        if slot.mix == 1.0 && target == 1.0 {
            if lat > 0 { if let Some(line) = slot.line.as_mut() { line.push(left, right); } }
            slot.fx.process(left, right);
        } else if slot.mix == 0.0 && (target == 0.0 || slot.preroll > 0) {
            if slot.preroll > 0 {
                if target == 0.0 {
                    slot.preroll = 0;
                } else {
                    // pre-roll: run the effect on a copy, play the dry (delayed) signal
                    fx_l.copy_from_slice(left);
                    fx_r.copy_from_slice(right);
                    slot.fx.process(fx_l, fx_r);
                    // counted in frames, so blocks split by the offline renderer pre-roll
                    // as long as whole ones (live: ceil(lat / 480) blocks, as before)
                    slot.preroll = slot.preroll.saturating_sub(n as u32);
                }
            }
            if lat > 0 { if let Some(line) = slot.line.as_mut() { line.delay(left, right, lat); } }
        } else {
            // crossfade wet <-> dry over this block
            fx_l.copy_from_slice(left);
            fx_r.copy_from_slice(right);
            slot.fx.process(fx_l, fx_r);
            if lat > 0 { if let Some(line) = slot.line.as_mut() { line.delay(left, right, lat); } }
            let (from, step) = (slot.mix, (target - slot.mix) / n as f32);
            for i in 0..n {
                let m = if i + 1 == n { target } else { from + step * (i + 1) as f32 };
                left[i] = left[i] * (1.0 - m) + fx_l[i] * m;
                right[i] = right[i] * (1.0 - m) + fx_r[i] * m;
            }
            slot.mix = target;
        }
    }
    total
}

/// An output sink (ring the engine pushes a bus's interleaved audio into).
pub struct Output {
    id: OutputId,
    producer: SampleProducer,
    shared: Arc<OutputShared>,
    bus: BusId,
    /// Set for one block after [Command::SetOutputBus]: crossfade from this bus.
    prev_bus: Option<BusId>,
    scratch: Vec<f32>,
}

/// Control messages (UI -> engine).
pub enum Command {
    AddChannel(Box<Channel>),
    RemoveChannel(ChannelId),
    SetInput(ChannelId, Option<SampleConsumer>),
    /// How the strip reads its stereo input (crossfades over one block).
    SetInputMode(ChannelId, InputMode),
    /// Capture compensation gain (linear, >= 1; ramps).
    SetCaptureBoost(ChannelId, f32),
    SetGain(ChannelId, f32),
    SetPan(ChannelId, f32),
    SetMute(ChannelId, bool),
    SetSolo(ChannelId, bool),
    /// Mark the channel as a voice (key) source for the ducker.
    SetMic(ChannelId, bool),
    /// Let the ducker duck this channel (non-mic channels only).
    SetDuck(ChannelId, bool),
    InsertEffect(ChannelId, usize, Box<dyn AudioEffect>),
    RemoveEffect(ChannelId, usize),
    MoveEffect(ChannelId, usize, usize),
    SetEffectBypass(ChannelId, usize, bool),
    /// STREAM bus gain (linear).
    MasterGain(f32),
    /// STREAM bus mute.
    MasterMute(bool),
    AddOutput(Box<Output>),
    RemoveOutput(OutputId),
    SetInputLatency { target_blocks: usize, max_blocks: usize },
    // ---- buses (additive) ----
    /// A channel's send to a non-Stream bus: linear gain, mute, tap. Ignored for STREAM.
    SetSend { ch: ChannelId, bus: BusId, gain: f32, mute: bool, tap: SendTap },
    /// Run a non-Stream bus (inactive buses cost nothing and output silence). STREAM is always on.
    SetBusActive(BusId, bool),
    /// Bus fader (linear). On STREAM the same as [Command::MasterGain].
    SetBusGain(BusId, f32),
    /// Bus mute. On STREAM the same as [Command::MasterMute].
    SetBusMute(BusId, bool),
    /// Let the voice ducker duck this bus's bed (default: STREAM on, others off). Ramps.
    SetBusDucked(BusId, bool),
    /// What a non-Stream bus plays (crossfades).
    SetListen(BusId, Listen),
    SetSoloMode(SoloMode),
    /// Move an output to another bus (crossfades over one block).
    SetOutputBus(OutputId, BusId),
    /// Per-sample glide of a channel's fader (bus STREAM) / send level (other bus) / pan, over
    /// `frames` samples (several blocks), landing exactly on `target` (gain: linear; pan: -1..1).
    Glide { ch: ChannelId, bus: BusId, param: GlideParam, target: f32, frames: u32 },
    /// Per-sample glide of a bus fader (linear target; STREAM = master gain).
    BusGlide { bus: BusId, target: f32, frames: u32 },
    // ---- effect returns (additive) ----
    /// Add an insert to a non-Stream bus's chain (after its sends are summed and ducked, before
    /// its fader). A bus has no latency compensation and no bypass delay lines.
    InsertBusEffect(BusId, usize, Box<dyn AudioEffect>),
    SetBusEffectBypass(BusId, usize, bool),
    /// Add a non-Stream bus to STREAM, after its fader. A return bus plays only its own sends
    /// (no listen, no cue). Meant to be set while the bus is off: the change itself is a step.
    SetBusReturn(BusId, bool),
}

/// Things handed back from the engine thread to be dropped (or inspected) on the control thread.
/// Payloads of rejected commands (unknown channel, chain/slot table full) come back here too.
pub enum Garbage {
    Channel(Box<Channel>),
    Effect(ChannelId, Box<dyn AudioEffect>),
    BusEffect(BusId, Box<dyn AudioEffect>),
    Input(SampleConsumer),
    Output(Box<Output>),
}

/// A non-Stream bus (index 0 holds only STREAM's ducker shelves / duck toggle / glide; STREAM's
/// gain, buffers and meters stay in [EngineState] exactly as before the buses).
struct Bus {
    enabled: bool,
    gain: f32,
    mute: bool,
    /// Fader value at the end of the last block (0 when idle).
    cur: f32,
    glide: Glide,
    ducked: bool,
    duck_amt: f32,
    shelves: DuckShelves,
    /// On/off (enabled && !mute) at the end of the last block, 0.0 or 1.0 (glide path).
    gate: f32,
    listen: Listen,
    /// Bus the listen crossfade currently fades from / to.
    listen_from: BusId,
    listen_frac: f32,
    cue_frac: f32,
    inserts: Vec<EffectSlot>,
    /// Added to STREAM.
    returns: bool,
    /// The bus's bed (ducked) and direct sums; after processing `bed` holds the bus output.
    bed_l: Vec<f32>,
    bed_r: Vec<f32>,
    direct_l: Vec<f32>,
    direct_r: Vec<f32>,
    ms: [f32; 2],
    interleaved: Vec<f32>,
    /// Output buffers hold silence (bus not running).
    idle: bool,
}

impl Bus {
    fn new(stream: bool) -> Self {
        Self {
            enabled: stream,
            gain: 1.0,
            mute: false,
            cur: if stream { 1.0 } else { 0.0 },
            glide: Glide::default(),
            ducked: stream,
            duck_amt: if stream { 1.0 } else { 0.0 },
            shelves: DuckShelves::new(),
            gate: if stream { 1.0 } else { 0.0 },
            listen: Listen::Own,
            listen_from: BusId::STREAM,
            listen_frac: 0.0,
            cue_frac: 0.0,
            inserts: Vec::with_capacity(if stream { 0 } else { MAX_INSERTS }),
            returns: false,
            bed_l: if stream { Vec::new() } else { vec![0.0; BLOCK_FRAMES] },
            bed_r: if stream { Vec::new() } else { vec![0.0; BLOCK_FRAMES] },
            direct_l: if stream { Vec::new() } else { vec![0.0; BLOCK_FRAMES] },
            direct_r: if stream { Vec::new() } else { vec![0.0; BLOCK_FRAMES] },
            ms: [0.0; 2],
            interleaved: if stream { Vec::new() } else { vec![0.0; BLOCK_FRAMES * CHANNELS] },
            idle: true,
        }
    }
    /// Is this (non-Stream) bus processed this block? (on, or still fading out)
    #[inline]
    fn running(&self) -> bool { self.enabled || self.cur != 0.0 }

    /// What the sends make of the bus, into `bed`: its bed through its shelves (own duck amount),
    /// plus direct, through its inserts.
    fn sum(&mut self, detector: &DuckDetector, any_direct: bool, warm_shelves: bool, fx_l: &mut [f32], fx_r: &mut [f32]) {
        let n = fx_l.len();
        let tgt = if self.ducked { 1.0 } else { 0.0 };
        self.shelves.apply_chunk_inner(detector, &mut self.bed_l[..n], &mut self.bed_r[..n], &mut self.duck_amt, tgt, warm_shelves);
        if warm_shelves { self.shelves.sanitize(); }
        if any_direct {
            add_into(&mut self.bed_l[..n], &mut self.bed_r[..n], &self.direct_l[..n], &self.direct_r[..n]);
        }
        run_chain(&mut self.inserts, &mut self.bed_l[..n], &mut self.bed_r[..n], fx_l, fx_r);
    }

    /// The fader, on `bed`. Returns whether it stayed at or below 0 dB without a glide.
    fn fade(&mut self, n: usize) -> bool {
        let gate1 = if self.enabled && !self.mute { 1.0 } else { 0.0 };
        let (cur0, glided) = (self.cur, self.glide.active());
        if glided {
            let start = if self.gate == 1.0 { self.gain } else { self.gain * self.gate };
            let (g, v) = glide_fader(&mut self.bed_l[..n], &mut self.bed_r[..n], &mut self.glide, self.gate, gate1, self.cur - start);
            self.gain = g;
            self.cur = v;
        } else {
            let t = gate1 * self.gain;
            apply_ramp(&mut self.bed_l[..n], self.cur, t);
            apply_ramp(&mut self.bed_r[..n], self.cur, t);
            self.cur = t;
        }
        self.gate = gate1;
        !glided && cur0 <= 1.0 && self.cur <= 1.0
    }
}

struct EngineState {
    channels: Vec<Box<Channel>>,
    outputs: Vec<Box<Output>>,
    /// STREAM fader / mute (the master): kept here, processed exactly as before the buses.
    master_gain: f32,
    master_mute: bool,
    master_cur: f32,
    master_ms: [f32; 2],
    /// The STREAM mix bus. During the channel loop it collects the BED (ducked channels), in
    /// channel order, so with no direct channels the master is bit-identical to the plain sum.
    mix_l: Vec<f32>,
    mix_r: Vec<f32>,
    /// Ducker key: post-fader (Stream) sum of the mic channels.
    key_l: Vec<f32>,
    key_r: Vec<f32>,
    /// Not ducked: mic channels and channels with duck off. Added to the mix after the ducker.
    direct_l: Vec<f32>,
    direct_r: Vec<f32>,
    /// The one key detector (run once per block); every bus has its own shelves.
    detector: DuckDetector,
    /// Index 0: STREAM's duck state / glide only. 1..: the other buses.
    buses: Vec<Bus>,
    solo_mode: SoloMode,
    /// MONITOR cue sum (Cue mode: post-fader of the soloed channels).
    cue_l: Vec<f32>,
    cue_r: Vec<f32>,
    /// Scratch of the buses' insert chains (bypass crossfades).
    fx_l: Vec<f32>,
    fx_r: Vec<f32>,
    interleaved: Vec<f32>,
    target_frames: usize,
    max_frames: usize,
    rms_alpha: f32,
    /// STREAM loudness master (auto-ride -> true-peak limiter), at the insertion point between
    /// the master fader / pre-clip meter and the soft clip. Defaults (both off) are a no-op.
    loudness: Box<LoudnessMaster>,
    /// EBU-mode loudness meter on the STREAM output (post soft clip). Read-only; None offline.
    loud_meter: Option<Box<LoudnessMeter>>,
    /// Update live UI meters & mono hints (false in offline::Renderer, where nothing reads them).
    live_meters: bool,
    /// True whenever the ducker shelves must stay warm across silent blocks (always true live;
    /// offline sets it only when a mic/key track exists or is scheduled).
    ducker_warm: bool,
}

impl EngineState {
    /// Test / legacy constructor: default (off) loudness master and a private meter.
    #[cfg(test)]
    fn new(ducker: MsDucker) -> Self {
        let meters = MeterBank::new(&LOUDNESS_METERS);
        let master = Box::new(LoudnessMaster::new(ParamBank::new(&LOUDNESS_PARAMS), Some(meters.clone())));
        let meter = Box::new(LoudnessMeter::new(Some(meters)));
        Self::with_loudness(ducker, master, meter)
    }

    /// `loudness` / `loud_meter` are built on the caller's thread (they allocate) and moved in.
    fn with_loudness(ducker: MsDucker, loudness: Box<LoudnessMaster>, loud_meter: Box<LoudnessMeter>) -> Self {
        Self::build(ducker, loudness, Some(loud_meter), true)
    }

    /// Offline engine state: skips the unread live loudness meter and UI peak/RMS meters.
    fn offline(ducker: MsDucker, loudness: Box<LoudnessMaster>) -> Self {
        Self::build(ducker, loudness, None, false)
    }

    fn build(ducker: MsDucker, loudness: Box<LoudnessMaster>, loud_meter: Option<Box<LoudnessMeter>>, live_meters: bool) -> Self {
        let (detector, stream_shelves) = ducker.into_parts();
        let mut buses = Vec::with_capacity(MAX_BUSES);
        for b in 0..MAX_BUSES { buses.push(Bus::new(b == 0)); }
        buses[0].shelves = stream_shelves;
        Self {
            channels: Vec::with_capacity(MAX_CHANNELS),
            outputs: Vec::with_capacity(MAX_OUTPUTS),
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
            detector,
            buses,
            solo_mode: SoloMode::InPlace,
            cue_l: vec![0.0; BLOCK_FRAMES],
            cue_r: vec![0.0; BLOCK_FRAMES],
            fx_l: vec![0.0; BLOCK_FRAMES],
            fx_r: vec![0.0; BLOCK_FRAMES],
            interleaved: vec![0.0; BLOCK_FRAMES * CHANNELS],
            target_frames: DEFAULT_TARGET_BLOCKS * BLOCK_FRAMES,
            max_frames: DEFAULT_MAX_BLOCKS * BLOCK_FRAMES,
            rms_alpha: 1.0 - (-(BLOCK_FRAMES as f32 / SAMPLE_RATE as f32) / RMS_TAU_S).exp(),
            loudness,
            loud_meter,
            live_meters,
            ducker_warm: live_meters,
        }
    }

    fn ch_mut(&mut self, id: ChannelId) -> Option<&mut Channel> {
        self.channels.iter_mut().find(|c| c.id == id).map(|b| &mut **b)
    }

    /// A non-Stream bus, if `bus` names one.
    fn aux_mut(&mut self, bus: BusId) -> Option<&mut Bus> {
        if bus.is_valid() && bus != BusId::STREAM { Some(&mut self.buses[bus.index()]) } else { None }
    }

    /// Apply one command. Returns an item to hand back (never dropped here).
    fn apply(&mut self, cmd: Command) -> Option<Garbage> {
        match cmd {
            Command::AddChannel(mut ch) => {
                if self.channels.len() < self.channels.capacity() {
                    // a strip built with its flags already set starts at its routing, not a fade
                    ch.snap_route();
                    self.channels.push(ch);
                    None
                } else {
                    Some(Garbage::Channel(ch))
                }
            }
            Command::RemoveChannel(id) => {
                let i = self.channels.iter().position(|c| c.id == id)?;
                Some(Garbage::Channel(self.channels.remove(i)))
            }
            Command::SetInput(id, input) => match self.ch_mut(id) {
                Some(ch) => {
                    ch.min_fill = usize::MAX;
                    ch.window_ticks = 0;
                    ch.primed = false;
                    // a new source: the mono hint starts over
                    ch.hint = HintAcc::default();
                    ch.shared.hint.store(0, Ordering::Relaxed);
                    std::mem::replace(&mut ch.input, input).map(Garbage::Input)
                }
                None => input.map(Garbage::Input),
            },
            Command::SetInputMode(id, m) => { if let Some(c) = self.ch_mut(id) { c.input_mode = m; } None }
            Command::SetCaptureBoost(id, g) => { if let Some(c) = self.ch_mut(id) { c.boost = if g.is_finite() { g.max(1.0) } else { 1.0 }; } None }
            Command::SetGain(id, g) => { if let Some(c) = self.ch_mut(id) { c.gain = g.max(0.0); c.gain_glide = Glide::default(); } None }
            Command::SetPan(id, p) => { if let Some(c) = self.ch_mut(id) { c.pan = p.clamp(-1.0, 1.0); c.pan_glide = Glide::default(); } None }
            Command::SetMute(id, m) => { if let Some(c) = self.ch_mut(id) { c.mute = m; } None }
            Command::SetSolo(id, s) => { if let Some(c) = self.ch_mut(id) { c.solo = s; } None }
            Command::SetMic(id, m) => {
                if let Some(c) = self.ch_mut(id) {
                    c.mic = m;
                    c.route_changed();
                    if m { self.ducker_warm = true; }
                }
                None
            }
            Command::SetDuck(id, d) => { if let Some(c) = self.ch_mut(id) { c.duck = d; c.route_changed(); } None }
            Command::InsertEffect(id, idx, fx) => match self.ch_mut(id) {
                Some(c) if c.inserts.len() < c.inserts.capacity() => {
                    let idx = idx.min(c.inserts.len());
                    let mut line = c.spare_lines.pop();
                    if let Some(l) = line.as_mut() { l.clear(); }
                    c.inserts.insert(idx, EffectSlot { fx, bypass: false, mix: 1.0, preroll: 0, line });
                    None
                }
                _ => Some(Garbage::Effect(id, fx)),
            },
            Command::RemoveEffect(id, idx) => {
                let c = self.ch_mut(id)?;
                if idx < c.inserts.len() {
                    let slot = c.inserts.remove(idx);
                    // the pool's capacity is MAX_INSERTS and there are only that many lines
                    if let Some(l) = slot.line { if c.spare_lines.len() < c.spare_lines.capacity() { c.spare_lines.push(l); } }
                    Some(Garbage::Effect(id, slot.fx))
                } else {
                    None
                }
            }
            Command::MoveEffect(id, from, to) => {
                if let Some(c) = self.ch_mut(id) {
                    if from < c.inserts.len() {
                        let s = c.inserts.remove(from);
                        let to = to.min(c.inserts.len());
                        c.inserts.insert(to, s);
                    }
                }
                None
            }
            Command::SetEffectBypass(id, idx, b) => {
                if let Some(c) = self.ch_mut(id) {
                    // a silent strip (fresh, e.g. a session restore's insert + bypass; or muted
                    // with no live send) snaps instead of crossfading
                    let silent = c.cur_g == [0.0, 0.0] && c.sends.iter().all(|s| s.k == [0.0, 0.0]);
                    if let Some(s) = c.inserts.get_mut(idx) {
                        if b != s.bypass {
                            s.bypass = b;
                            let lat = (s.fx.latency_samples() as usize).min(MAX_BYPASS_DELAY);
                            if silent {
                                s.mix = if b { 0.0 } else { 1.0 };
                                s.preroll = 0;
                            } else {
                                s.preroll = if !b && s.mix == 0.0 && lat > 0 && s.line.is_some() { lat as u32 } else { 0 };
                            }
                        }
                    }
                }
                None
            }
            Command::MasterGain(g) => { self.master_gain = g.max(0.0); self.buses[0].glide = Glide::default(); None }
            Command::MasterMute(m) => { self.master_mute = m; None }
            Command::AddOutput(o) => {
                if self.outputs.len() < self.outputs.capacity() && o.bus.is_valid() { self.outputs.push(o); None } else { Some(Garbage::Output(o)) }
            }
            Command::RemoveOutput(id) => {
                let i = self.outputs.iter().position(|o| o.id == id)?;
                Some(Garbage::Output(self.outputs.remove(i)))
            }
            Command::SetInputLatency { target_blocks, max_blocks } => {
                self.target_frames = target_blocks.max(1) * BLOCK_FRAMES;
                self.max_frames = max_blocks.max(target_blocks + 1) * BLOCK_FRAMES;
                None
            }
            Command::SetSend { ch, bus, gain, mute, tap } => {
                if bus.is_valid() && bus != BusId::STREAM {
                    if let Some(c) = self.ch_mut(ch) {
                        let s = &mut c.sends[bus.index()];
                        s.gain = if gain.is_finite() { gain.max(0.0) } else { 0.0 };
                        s.mute = mute;
                        s.tap = tap;
                        s.glide = Glide::default();
                    }
                }
                None
            }
            Command::SetBusActive(bus, on) => { if let Some(b) = self.aux_mut(bus) { b.enabled = on; } None }
            Command::SetBusGain(bus, g) => {
                let g = if g.is_finite() { g.max(0.0) } else { 0.0 };
                if bus == BusId::STREAM { return self.apply(Command::MasterGain(g)); }
                if let Some(b) = self.aux_mut(bus) { b.gain = g; b.glide = Glide::default(); }
                None
            }
            Command::SetBusMute(bus, m) => {
                if bus == BusId::STREAM { self.master_mute = m; } else if let Some(b) = self.aux_mut(bus) { b.mute = m; }
                None
            }
            Command::SetBusDucked(bus, d) => { if bus.is_valid() { self.buses[bus.index()].ducked = d; } None }
            Command::SetListen(bus, l) => { if let Some(b) = self.aux_mut(bus) { b.listen = l; } None }
            Command::SetSoloMode(m) => { self.solo_mode = m; None }
            Command::SetOutputBus(id, bus) => {
                if bus.is_valid() {
                    if let Some(o) = self.outputs.iter_mut().find(|o| o.id == id) {
                        if o.bus != bus {
                            // a second switch within the same block just retargets
                            if o.prev_bus.is_none() { o.prev_bus = Some(o.bus); }
                            o.bus = bus;
                        }
                    }
                }
                None
            }
            Command::Glide { ch, bus, param, target, frames } => {
                if !bus.is_valid() || !target.is_finite() { return None; }
                if let Some(c) = self.ch_mut(ch) {
                    match param {
                        GlideParam::Pan => {
                            let t = target.clamp(-1.0, 1.0);
                            if frames == 0 { c.pan = t; c.pan_glide = Glide::default(); } else { c.pan_glide = Glide::linear(c.pan, t, frames); }
                        }
                        GlideParam::Gain if bus == BusId::STREAM => {
                            let t = target.max(0.0);
                            if frames == 0 { c.gain = t; c.gain_glide = Glide::default(); } else { c.gain_glide = Glide::gain(c.gain, t, frames); }
                        }
                        GlideParam::Gain => {
                            let s = &mut c.sends[bus.index()];
                            let t = target.max(0.0);
                            if frames == 0 { s.gain = t; s.glide = Glide::default(); } else { s.glide = Glide::gain(s.gain, t, frames); }
                        }
                    }
                }
                None
            }
            Command::BusGlide { bus, target, frames } => {
                if !bus.is_valid() || !target.is_finite() { return None; }
                let t = target.max(0.0);
                let from = if bus == BusId::STREAM { self.master_gain } else { self.buses[bus.index()].gain };
                let b = &mut self.buses[bus.index()];
                if frames == 0 {
                    b.glide = Glide::default();
                    if bus == BusId::STREAM { self.master_gain = t; } else { b.gain = t; }
                } else {
                    b.glide = Glide::gain(from, t, frames);
                }
                None
            }
            Command::InsertBusEffect(bus, idx, fx) => match self.aux_mut(bus) {
                Some(b) if b.inserts.len() < b.inserts.capacity() => {
                    let idx = idx.min(b.inserts.len());
                    b.inserts.insert(idx, EffectSlot { fx, bypass: false, mix: 1.0, preroll: 0, line: None });
                    None
                }
                _ => Some(Garbage::BusEffect(bus, fx)),
            },
            Command::SetBusEffectBypass(bus, idx, bypass) => {
                if let Some(b) = self.aux_mut(bus) {
                    // a bus that isn't heard yet snaps, like a silent strip
                    let silent = b.cur == 0.0;
                    if let Some(s) = b.inserts.get_mut(idx) {
                        s.bypass = bypass;
                        if silent { s.mix = if bypass { 0.0 } else { 1.0 }; }
                    }
                }
                None
            }
            Command::SetBusReturn(bus, on) => { if let Some(b) = self.aux_mut(bus) { b.returns = on; } None }
        }
    }

    /// One 10 ms block. No allocation, no locks, no waiting.
    fn process(&mut self, shared: &EngineShared) { self.process_frames(shared, BLOCK_FRAMES) }

    /// One block of `n` frames (1..=[BLOCK_FRAMES]; the live engine always passes BLOCK_FRAMES,
    /// the offline renderer splits blocks at scheduled commands). Only the first `n` frames of
    /// every scratch buffer are used. Per-block ramps (fader / mute / input mode / bypass / bus
    /// on-off / output moves) last `n` frames. No allocation, no locks, no waiting.
    pub(crate) fn process_frames(&mut self, shared: &EngineShared, n: usize) {
        let (run, any_direct, cue_on, any_cue) = self.process_tracks_and_ducker(shared, n);
        self.process_return_buses(n, &run, any_direct);
        self.process_master_stage(shared, n);
        self.process_non_stream_buses_and_outputs(shared, n, &run, any_direct, cue_on, any_cue);
    }

    /// Channels, ducker and direct sum into `self.mix_l` / `self.mix_r` (pre-return-bus STREAM).
    pub(crate) fn process_tracks_and_ducker(&mut self, shared: &EngineShared, n: usize) -> ([bool; MAX_BUSES], bool, bool, bool) {
        let _ = shared;
        debug_assert!((1..=BLOCK_FRAMES).contains(&n), "block of {n} frames");
        let n = n.clamp(1, BLOCK_FRAMES);
        let any_solo = self.channels.iter().any(|c| c.solo);
        // In-place solo gates every mix (legacy); in Cue mode solo only feeds the MONITOR cue.
        let cue_mode = self.solo_mode == SoloMode::Cue;
        let solo_gate = any_solo && !cue_mode;
        let any_cue = any_solo && cue_mode;
        let any_direct = self.channels.iter().any(|c| c.bed_frac != 1.0 || c.bed_target() != 1.0);
        let any_key = self.channels.iter().any(|c| c.key_frac != 0.0 || c.key_target() != 0.0);
        self.mix_l[..n].fill(0.0);
        self.mix_r[..n].fill(0.0);
        if any_key || !self.detector.is_idle() {
            self.key_l[..n].fill(0.0);
            self.key_r[..n].fill(0.0);
        }
        if any_direct {
            self.direct_l[..n].fill(0.0);
            self.direct_r[..n].fill(0.0);
        }
        let (target_frames, max_frames, alpha) = (self.target_frames, self.max_frames, self.rms_alpha);
        let live_meters = self.live_meters;
        // Non-Stream buses that run this block (on, or fading out).
        let mut run = [false; MAX_BUSES];
        for (b, bus) in self.buses.iter_mut().enumerate().skip(1) {
            run[b] = bus.running();
            if run[b] {
                bus.bed_l[..n].fill(0.0);
                bus.bed_r[..n].fill(0.0);
                if any_direct {
                    bus.direct_l[..n].fill(0.0);
                    bus.direct_r[..n].fill(0.0);
                }
            }
        }
        let monitor = BusId::MONITOR.index();
        let cue_on = run[monitor];
        // Per-channel cue fades only matter while the cue is (partly) heard: before that they
        // snap (MONITOR's own crossfade does the fade-in), and on release every channel holds its
        // level until MONITOR has crossfaded back to its own mix (no dip).
        let cue_frac0 = self.buses[monitor].cue_frac;
        let cue_hold = !any_cue && cue_frac0 != 0.0;
        if cue_on {
            self.cue_l[..n].fill(0.0);
            self.cue_r[..n].fill(0.0);
        }

        for ch in self.channels.iter_mut() {
            let ch = &mut **ch;
            // ---- pull input (with rebuffering: after running dry, stay silent until the ring
            // holds the target fill again, so a starving source gives one clean gap instead of
            // a crackle on every tick). Fill-paced producers (test tones) keep exactly the
            // target queued, so the prime threshold must not exceed it.
            let mut got = 0usize;
            if let Some(src) = ch.buffer.as_mut() {
                // offline file / buffer source: sample-exact, straight to the strip
                got = src.read_block(&mut ch.left[..n], &mut ch.right[..n]);
            } else if let Some(input) = ch.input.as_mut() {
                let mut avail = input.slots() / CHANNELS;
                // hard cap: discard oldest so at most target+1 blocks remain
                if avail > max_frames {
                    let drop = avail - (target_frames + n);
                    discard_frames(input, drop);
                    ch.shared.trimmed_frames.fetch_add(drop as u64, Ordering::Relaxed);
                    avail -= drop;
                    ch.min_fill = usize::MAX;
                    ch.window_ticks = 0;
                }
                let mut fade_in = false;
                if !ch.primed {
                    if avail >= target_frames {
                        ch.primed = true;
                        fade_in = true;
                        ch.fill_ema = avail as f32;
                        ch.rs_pos = 0.0;
                        ch.hist = [[0.0; 2]; 3];
                        ch.min_fill = usize::MAX;
                        ch.window_ticks = 0;
                    } else {
                        ch.shared.starved_ticks.fetch_add(1, Ordering::Relaxed);
                    }
                }
                if ch.primed {
                    // Adaptive rate: steer the smoothed pre-read fill to the target by reading
                    // slightly faster/slower (Catmull-Rom interpolation), so clock drift between
                    // the source and the engine is absorbed instead of trimmed or starved.
                    ch.fill_ema += RS_EMA_ALPHA * (avail as f32 - ch.fill_ema);
                    let dev = ((ch.fill_ema - target_frames as f32) * RS_GAIN).clamp(-RS_MAX_DEV, RS_MAX_DEV);
                    ch.shared.rate_ppm.store(dev * 1.0e6);
                    let mut r = 1.0 + dev as f64;
                    // Output k sits at u = 1 + pos + k*r in the window W = [hist(3), ring...].
                    // After the block, consume m - 1 ring frames (m = floor(u_next)); the
                    // interpolation needs ring frames up to index floor(u_last) - 1, so peek
                    // p = max(floor(u_last), m - 1). At ratio 1 / pos 0 that is exactly one block.
                    let mut u_next = 1.0 + ch.rs_pos + n as f64 * r;
                    let mut m = u_next as usize;
                    let mut p = ((1.0 + ch.rs_pos + (n - 1) as f64 * r) as usize).max(m - 1);
                    if avail < p && avail >= n {
                        // one block is there but not the extra frame a faster ratio needs: play
                        // this block at ratio 1 (seamless) instead of starving
                        r = 1.0;
                        ch.rs_pos = 0.0;
                        u_next = 1.0 + n as f64;
                        m = u_next as usize;
                        p = n;
                    }
                    let mut used = 0usize;
                    if avail >= p && m >= 4 && p + 3 <= ch.wl.len() {
                        if let Ok(chunk) = input.read_chunk(p * CHANNELS) {
                            for (j, h) in ch.hist.iter().enumerate() {
                                ch.wl[j] = h[0];
                                ch.wr[j] = h[1];
                            }
                            let (a, b) = chunk.as_slices();
                            let mut f = 3usize;
                            for part in [a, b] {
                                for fr in part.chunks_exact(CHANNELS) {
                                    ch.wl[f] = fr[0];
                                    ch.wr[f] = fr[1];
                                    f += 1;
                                }
                            }
                            for k in 0..n {
                                let u = 1.0 + ch.rs_pos + k as f64 * r;
                                let i = u as usize;
                                let t = (u - i as f64) as f32;
                                ch.left[k] = catmull_rom(&ch.wl[i - 1..i + 3], t);
                                ch.right[k] = catmull_rom(&ch.wr[i - 1..i + 3], t);
                            }
                            for j in 0..3 {
                                ch.hist[j] = [ch.wl[m - 1 + j], ch.wr[m - 1 + j]];
                            }
                            ch.rs_pos = u_next - m as f64;
                            chunk.commit((m - 1) * CHANNELS);
                            got = n;
                            used = m - 1;
                        }
                    } else {
                        // not enough for a full block: play what is there, then rebuffer below
                        let take = avail.min(n);
                        if take > 0 {
                            if let Ok(chunk) = input.read_chunk(take * CHANNELS) {
                                let (a, b) = chunk.as_slices();
                                let mut f = 0usize;
                                for part in [a, b] {
                                    // parts are even-length because we only ever read/discard whole frames
                                    for fr in part.chunks_exact(CHANNELS) {
                                        ch.left[f] = fr[0];
                                        ch.right[f] = fr[1];
                                        f += 1;
                                    }
                                }
                                chunk.commit_all();
                                got = f;
                                used = f;
                            }
                        }
                    }
                    if fade_in {
                        fade(&mut ch.left[..got], &mut ch.right[..got], true);
                    }
                    if got < n {
                        // ran dry: fade out what we have, then rebuffer
                        ch.shared.underruns.fetch_add(1, Ordering::Relaxed);
                        ch.shared.starved_ticks.fetch_add(1, Ordering::Relaxed);
                        fade(&mut ch.left[..got], &mut ch.right[..got], false);
                        ch.primed = false;
                    } else {
                        // drift trim (safety net beyond the rate correction's range): if the ring never
                        // drained below target over the window, cut the excess
                        let fill = avail - used;
                        ch.min_fill = ch.min_fill.min(fill);
                        ch.window_ticks += 1;
                        if ch.window_ticks >= TRIM_WINDOW_TICKS {
                            if ch.min_fill != usize::MAX && ch.min_fill > target_frames + n / 2 {
                                let drop = ch.min_fill - target_frames;
                                discard_frames(input, drop);
                                ch.shared.trimmed_frames.fetch_add(drop as u64, Ordering::Relaxed);
                            }
                            ch.min_fill = usize::MAX;
                            ch.window_ticks = 0;
                        }
                    }
                }
                ch.shared.buffered_frames.store((input.slots() / CHANNELS) as u64, Ordering::Relaxed);
            }
            ch.left[got..n].fill(0.0);
            ch.right[got..n].fill(0.0);

            // ---- capture compensation, then the input mode (top of the strip: before the taps,
            // inserts and meters). The mono hint looks at the compensated input, before the mode.
            ch.apply_boost_frames(n);
            if live_meters { ch.hint_block(n); }
            ch.apply_input_mode(n);

            // ---- send taps: copy only what a live send on a running bus uses
            let (mut need_in, mut need_pre) = (false, false);
            for (b, s) in ch.sends.iter_mut().enumerate().skip(1) {
                if !run[b] { continue; }
                // a tap change: the send fades out on the old tap, then switches here
                if s.tap != s.cur_tap && s.k == [0.0, 0.0] { s.cur_tap = s.tap; }
                if s.live() {
                    match s.cur_tap {
                        SendTap::Input => need_in = true,
                        SendTap::PreFader => need_pre = true,
                        SendTap::PostFader => {}
                    }
                }
            }
            if need_in {
                ch.in_l[..n].copy_from_slice(&ch.left[..n]);
                ch.in_r[..n].copy_from_slice(&ch.right[..n]);
            }

            // ---- inserts (planar, in place); bypass keeps a latent insert's delay
            let latency = ch.run_inserts(n);
            if live_meters {
                ch.shared.latency.store(latency, Ordering::Relaxed);
                // ---- pre-fader peak
                let m = &ch.shared.meters;
                m.peak_pre[0].fetch_max_pos(peak(&ch.left[..n]));
                m.peak_pre[1].fetch_max_pos(peak(&ch.right[..n]));
            }
            if need_pre {
                ch.pre_l[..n].copy_from_slice(&ch.left[..n]);
                ch.pre_r[..n].copy_from_slice(&ch.right[..n]);
            }

            // ---- fader / pan / mute / solo, ramped across the block (no zipper)
            let audible = !ch.mute && (!solo_gate || ch.solo);
            let gate = if audible { 1.0 } else { 0.0 };
            if ch.gain_glide.active() || ch.pan_glide.active() {
                ch.fader_glide(gate, n);
            } else {
                let (pl, pr) = pan_gains(ch.pan);
                let tgt = if audible { [ch.gain * pl, ch.gain * pr] } else { [0.0, 0.0] };
                apply_ramp(&mut ch.left[..n], ch.cur_g[0], tgt[0]);
                apply_ramp(&mut ch.right[..n], ch.cur_g[1], tgt[1]);
                ch.cur_g = tgt;
            }
            ch.gate = gate;

            // ---- post meters + sum
            if live_meters {
                let m = &ch.shared.meters;
                m.peak[0].fetch_max_pos(peak(&ch.left[..n]));
                m.peak[1].fetch_max_pos(peak(&ch.right[..n]));
                ch.ms[0] += alpha * (mean_sq(&ch.left[..n]) - ch.ms[0]);
                ch.ms[1] += alpha * (mean_sq(&ch.right[..n]) - ch.ms[1]);
                m.rms[0].store(ch.ms[0].sqrt());
                m.rms[1].store(ch.ms[1].sqrt());
            }
            // ---- route: mic -> key + direct (never ducked); duck -> bed; else -> direct.
            // Post-fader, so a muted / soloed-out mic adds silence to the key and doesn't duck.
            // Steady strips take the plain adds (bit-identical to unsmoothed routing); a strip
            // whose MIC / DUCK just changed crossfades bed <-> direct and fades the key.
            let bed_t = ch.bed_target();
            let bed_f0 = ch.bed_frac;
            if ch.bed_frac == bed_t {
                if bed_t == 1.0 {
                    add_into(&mut self.mix_l[..n], &mut self.mix_r[..n], &ch.left[..n], &ch.right[..n]);
                } else {
                    add_into(&mut self.direct_l[..n], &mut self.direct_r[..n], &ch.left[..n], &ch.right[..n]);
                }
            } else {
                ch.bed_frac = crossfade_into(
                    &mut self.mix_l[..n], &mut self.mix_r[..n], &mut self.direct_l[..n], &mut self.direct_r[..n],
                    &ch.left[..n], &ch.right[..n], ch.bed_frac, bed_t,
                );
            }
            let key_t = ch.key_target();
            if ch.key_frac == key_t {
                if key_t == 1.0 { add_into(&mut self.key_l[..n], &mut self.key_r[..n], &ch.left[..n], &ch.right[..n]); }
            } else {
                ch.key_frac = fade_into(&mut self.key_l[..n], &mut self.key_r[..n], &ch.left[..n], &ch.right[..n], ch.key_frac, key_t);
            }

            // ---- sends to the other buses: tap x ramped send level, then the same bed/direct
            // split as on STREAM (replaying this block's routing ramp from its start value)
            for b in 1..MAX_BUSES {
                if !run[b] { continue; }
                let s = &mut ch.sends[b];
                if !s.live() { continue; }
                let k1 = s.target(audible, ch.pan);
                let (src_l, src_r): (&[f32], &[f32]) = match s.cur_tap {
                    SendTap::Input => (&ch.in_l[..n], &ch.in_r[..n]),
                    SendTap::PreFader => (&ch.pre_l[..n], &ch.pre_r[..n]),
                    SendTap::PostFader => (&ch.left[..n], &ch.right[..n]),
                };
                let (k0, g0) = (s.k, s.g);
                s.k = k1;
                let direct_src;
                if s.glide.active() {
                    let mut g = g0;
                    let err = g0 - s.gain; // normally 0 (see fader_glide)
                    for i in 0..n {
                        g = s.glide.next();
                        let t = (i + 1) as f32 / n as f32;
                        if err != 0.0 && i + 1 < n { g += err * (1.0 - t); }
                        ch.snd_l[i] = src_l[i] * (g * (k0[0] + (k1[0] - k0[0]) * t));
                        ch.snd_r[i] = src_r[i] * (g * (k0[1] + (k1[1] - k0[1]) * t));
                    }
                    s.gain = g;
                    s.g = g;
                    direct_src = false;
                } else {
                    let g1 = s.gain;
                    s.g = g1;
                    if g0 == g1 && k0 == k1 {
                        let (a, c) = (g1 * k1[0], g1 * k1[1]);
                        if a == 0.0 && c == 0.0 { continue; }
                        if a == 1.0 && c == 1.0 {
                            direct_src = true;
                        } else {
                            for i in 0..n {
                                ch.snd_l[i] = src_l[i] * a;
                                ch.snd_r[i] = src_r[i] * c;
                            }
                            direct_src = false;
                        }
                    } else {
                        for i in 0..n {
                            let t = (i + 1) as f32 / n as f32;
                            let g = g0 + (g1 - g0) * t;
                            ch.snd_l[i] = src_l[i] * (g * (k0[0] + (k1[0] - k0[0]) * t));
                            ch.snd_r[i] = src_r[i] * (g * (k0[1] + (k1[1] - k0[1]) * t));
                        }
                        direct_src = false;
                    }
                }
                let (xl, xr): (&[f32], &[f32]) = if direct_src { (src_l, src_r) } else { (&ch.snd_l[..n], &ch.snd_r[..n]) };
                let bus = &mut self.buses[b];
                if bed_f0 == bed_t {
                    if bed_t == 1.0 {
                        add_into(&mut bus.bed_l[..n], &mut bus.bed_r[..n], xl, xr);
                    } else {
                        add_into(&mut bus.direct_l[..n], &mut bus.direct_r[..n], xl, xr);
                    }
                } else {
                    crossfade_into(&mut bus.bed_l[..n], &mut bus.bed_r[..n], &mut bus.direct_l[..n], &mut bus.direct_r[..n], xl, xr, bed_f0, bed_t);
                }
            }

            // ---- cue (Cue mode): post-fader of the soloed channels, faded per channel
            if cue_on {
                let tgt = if any_cue { if ch.solo { 1.0 } else { 0.0 } } else if cue_hold { ch.cue_g } else { 0.0 };
                let from = if cue_frac0 == 0.0 { tgt } else { ch.cue_g };
                if from != 0.0 || tgt != 0.0 {
                    ramp_add_into(&mut self.cue_l[..n], &mut self.cue_r[..n], &ch.left[..n], &ch.right[..n], from, tgt);
                }
                ch.cue_g = tgt;
            } else {
                ch.cue_g = 0.0;
            }
        }

        // ---- voice ducker: the key detector runs once (every block, also with a silent key: it
        // keeps its state coherent); each bus's shelves apply it times the bus's duck amount
        // (STREAM at amount 1.0 is bit-exact the single-bus ducker; amount 0 is bit-exact
        // passthrough), then bed + direct
        if any_key || !self.detector.is_idle() {
            self.detector.detect_block(&self.key_l[..n], &self.key_r[..n]);
        } else {
            self.detector.skip_silent_block(n, live_meters);
        }
        let warm_shelves = self.ducker_warm;
        {
            let sb = &mut self.buses[0];
            let tgt = if sb.ducked { 1.0 } else { 0.0 };
            sb.shelves.apply_chunk_inner(&self.detector, &mut self.mix_l[..n], &mut self.mix_r[..n], &mut sb.duck_amt, tgt, warm_shelves);
            if warm_shelves { sb.shelves.sanitize(); }
        }
        if any_direct {
            add_into(&mut self.mix_l[..n], &mut self.mix_r[..n], &self.direct_l[..n], &self.direct_r[..n]);
        }
        (run, any_direct, cue_on, any_cue)
    }

    /// Effect returns: summed into `self.mix_l` / `self.mix_r` (completing the pre-master STREAM mix).
    pub(crate) fn process_return_buses(&mut self, n: usize, run: &[bool; MAX_BUSES], any_direct: bool) {
        let n = n.clamp(1, BLOCK_FRAMES);
        let warm_shelves = self.ducker_warm;
        // ---- effect returns: what ducked strips send is ducked before the bus's inserts, as it is
        // on STREAM; the return itself isn't (a voice's reverb is not music)
        for (b, bus) in self.buses.iter_mut().enumerate().skip(1) {
            if !run[b] || !bus.returns { continue; }
            bus.sum(&self.detector, any_direct, warm_shelves, &mut self.fx_l[..n], &mut self.fx_r[..n]);
            bus.fade(n);
            add_into(&mut self.mix_l[..n], &mut self.mix_r[..n], &bus.bed_l[..n], &bus.bed_r[..n]);
        }
    }

    /// Master fader / mute / glide, loudness master / limiter, soft clip, master meters and R128.
    pub(crate) fn process_master_stage(&mut self, shared: &EngineShared, n: usize) {
        let n = n.clamp(1, BLOCK_FRAMES);
        let alpha = self.rms_alpha;
        let live_meters = self.live_meters;
        let has_outputs = live_meters || !self.outputs.is_empty();
        // ---- STREAM (master)
        let mt = if self.master_mute { 0.0 } else { self.master_gain };
        let gate1 = if self.master_mute { 0.0 } else { 1.0 };
        if self.buses[0].glide.active() {
            let sb = &mut self.buses[0];
            let start = if sb.gate == 1.0 { self.master_gain } else { self.master_gain * sb.gate };
            let (g, v) = glide_fader(&mut self.mix_l[..n], &mut self.mix_r[..n], &mut sb.glide, sb.gate, gate1, self.master_cur - start);
            self.master_gain = g;
            self.master_cur = v;
        } else {
            apply_ramp(&mut self.mix_l[..n], self.master_cur, mt);
            apply_ramp(&mut self.mix_r[..n], self.master_cur, mt);
            self.master_cur = mt;
        }
        self.buses[0].gate = gate1;
        let mm = shared.master();
        if live_meters {
            mm.peak_pre[0].fetch_max_pos(peak(&self.mix_l[..n]));
            mm.peak_pre[1].fetch_max_pos(peak(&self.mix_r[..n]));
        }
        // ======== LOUDNESS MASTER INSERTION POINT (STREAM only) ========
        // On self.mix_l / self.mix_r (post master fader, pre soft clip): the loudness auto-ride
        // gain, then the true-peak limiter (crate::loudness). With both off (the defaults) the
        // buffer is not touched, so STREAM stays bit-identical to the pre-bus engine (legacy_v1
        // property tests). Its latency (0 <-> LIM_LATENCY) changes only mid-switch: republish.
        self.loudness.process(&mut self.mix_l[..n], &mut self.mix_r[..n]);
        if live_meters { shared.bus_latency[0].store(self.loudness.latency() as u32, Ordering::Relaxed); }
        let any_hot = self.mix_l[..n].iter().chain(&self.mix_r[..n]).any(|&x| !(x.abs() <= SOFT_CLIP_KNEE));
        if any_hot {
            let mut clipped = 0u64;
            for i in 0..n {
                let (l, cl) = soft_clip(self.mix_l[i]);
                let (r, cr) = soft_clip(self.mix_r[i]);
                clipped += cl as u64 + cr as u64;
                self.mix_l[i] = l;
                self.mix_r[i] = r;
                if has_outputs {
                    self.interleaved[i * 2] = l;
                    self.interleaved[i * 2 + 1] = r;
                }
            }
            if clipped > 0 { shared.clipped_samples.fetch_add(clipped, Ordering::Relaxed); }
        } else if has_outputs {
            for i in 0..n {
                self.interleaved[i * 2] = self.mix_l[i];
                self.interleaved[i * 2 + 1] = self.mix_r[i];
            }
        }
        if live_meters {
            mm.peak[0].fetch_max_pos(peak(&self.mix_l[..n]));
            mm.peak[1].fetch_max_pos(peak(&self.mix_r[..n]));
            self.master_ms[0] += alpha * (mean_sq(&self.mix_l[..n]) - self.master_ms[0]);
            self.master_ms[1] += alpha * (mean_sq(&self.mix_r[..n]) - self.master_ms[1]);
            mm.rms[0].store(self.master_ms[0].sqrt());
            mm.rms[1].store(self.master_ms[1].sqrt());
        }
        // EBU-mode loudness of what STREAM actually sends (post clip).
        if let Some(m) = self.loud_meter.as_mut() { m.process(&self.mix_l[..n], &self.mix_r[..n]); }
    }

    /// Non-Stream buses and live output rings.
    pub(crate) fn process_non_stream_buses_and_outputs(
        &mut self,
        shared: &EngineShared,
        n: usize,
        run: &[bool; MAX_BUSES],
        any_direct: bool,
        cue_on: bool,
        any_cue: bool,
    ) {
        let _ = cue_on;
        let n = n.clamp(1, BLOCK_FRAMES);
        let alpha = self.rms_alpha;
        let live_meters = self.live_meters;
        let has_outputs = live_meters || !self.outputs.is_empty();
        let warm_shelves = self.ducker_warm;
        let monitor = BusId::MONITOR.index();

        // ---- the other buses: shelves (own duck amount) + direct -> inserts -> listen -> cue ->
        // fader -> soft clip -> meters -> interleave (a return is past its fader already)
        for b in 1..MAX_BUSES {
            let (lower, upper) = self.buses.split_at_mut(b);
            let bus = &mut upper[0];
            let bm = &shared.bus_meters[b];
            if !run[b] {
                if !bus.idle {
                    // whole buffers: an idle bus reads as silence whatever the next block's size
                    bus.bed_l.fill(0.0);
                    bus.bed_r.fill(0.0);
                    if has_outputs { bus.interleaved.fill(0.0); }
                    bus.ms = [0.0; 2];
                    if live_meters {
                        bm.rms[0].store(0.0);
                        bm.rms[1].store(0.0);
                    }
                    bus.cue_frac = 0.0;
                    bus.idle = true;
                }
                continue;
            }
            bus.idle = false;
            let mut pure_listen = false;
            if !bus.returns {
                bus.sum(&self.detector, any_direct, warm_shelves, &mut self.fx_l[..n], &mut self.fx_r[..n]);
                // listen: another (lower) bus's final output; an idle bus reads as silence
                let lt = match bus.listen {
                    Listen::Bus(x) if x.index() < b => {
                        if bus.listen_frac == 0.0 || x == bus.listen_from {
                            bus.listen_from = x;
                            1.0
                        } else {
                            0.0 // switching between two sources: fade the old one out first
                        }
                    }
                    _ => 0.0,
                };
                if bus.listen_frac != 0.0 || lt != 0.0 {
                    let x = bus.listen_from.index();
                    let (sl, sr): (&[f32], &[f32]) = if x == 0 { (&self.mix_l[..n], &self.mix_r[..n]) } else { (&lower[x].bed_l[..n], &lower[x].bed_r[..n]) };
                    bus.listen_frac = mix_toward(&mut bus.bed_l[..n], &mut bus.bed_r[..n], sl, sr, bus.listen_frac, lt);
                }
                // cue (MONITOR): replaces whatever the bus plays, also a listened bus
                let ct = if b == monitor && any_cue { 1.0 } else { 0.0 };
                if bus.cue_frac != 0.0 || ct != 0.0 {
                    bus.cue_frac = mix_toward(&mut bus.bed_l[..n], &mut bus.bed_r[..n], &self.cue_l[..n], &self.cue_r[..n], bus.cue_frac, ct);
                }
                let unity = bus.fade(n);
                // A bus playing only a listened (already clipped, |x| <= 1) output at <= 0 dB is
                // not clipped again, so "listen to STREAM" is bit-identical to STREAM.
                pure_listen = bus.listen_frac == 1.0 && lt == 1.0 && bus.cue_frac == 0.0 && ct == 0.0 && unity;
            }
            if live_meters {
                bm.peak_pre[0].fetch_max_pos(peak(&bus.bed_l[..n]));
                bm.peak_pre[1].fetch_max_pos(peak(&bus.bed_r[..n]));
            }
            if !pure_listen && bus.bed_l[..n].iter().chain(&bus.bed_r[..n]).any(|&x| !(x.abs() <= SOFT_CLIP_KNEE)) {
                for i in 0..n {
                    let l = soft_clip(bus.bed_l[i]).0;
                    let r = soft_clip(bus.bed_r[i]).0;
                    bus.bed_l[i] = l;
                    bus.bed_r[i] = r;
                    if has_outputs {
                        bus.interleaved[i * 2] = l;
                        bus.interleaved[i * 2 + 1] = r;
                    }
                }
            } else if has_outputs {
                for i in 0..n {
                    bus.interleaved[i * 2] = bus.bed_l[i];
                    bus.interleaved[i * 2 + 1] = bus.bed_r[i];
                }
            }
            if live_meters {
                bm.peak[0].fetch_max_pos(peak(&bus.bed_l[..n]));
                bm.peak[1].fetch_max_pos(peak(&bus.bed_r[..n]));
                bus.ms[0] += alpha * (mean_sq(&bus.bed_l[..n]) - bus.ms[0]);
                bus.ms[1] += alpha * (mean_sq(&bus.bed_r[..n]) - bus.ms[1]);
                bm.rms[0].store(bus.ms[0].sqrt());
                bm.rms[1].store(bus.ms[1].sqrt());
            }
        }

        // ---- outputs: each pushes its bus, whole block or nothing (drop if the sink is behind);
        // an output that just changed bus crossfades from the old one over this block
        for o in self.outputs.iter_mut() {
            let cur = &bus_block(&self.interleaved, &self.buses, o.bus)[..n * CHANNELS];
            let data: &[f32] = match o.prev_bus.take() {
                Some(p) => {
                    let prev = &bus_block(&self.interleaved, &self.buses, p)[..n * CHANNELS];
                    for i in 0..n {
                        let t = (i + 1) as f32 / n as f32;
                        for c in 0..CHANNELS {
                            let k = i * CHANNELS + c;
                            o.scratch[k] = prev[k] * (1.0 - t) + cur[k] * t;
                        }
                    }
                    &o.scratch[..n * CHANNELS]
                }
                None => cur,
            };
            if o.producer.slots() >= data.len() {
                tapehand_core::push_interleaved(&mut o.producer, data);
            } else {
                o.shared.dropped_blocks.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

impl Channel {
    /// Fader stage while a gain / pan glide runs: per-sample gain x pan law x a linear on/off
    /// ramp. Leaves gain / pan / cur_g where the glide got to (exactly the targets at its end, so
    /// the plain ramp takes over without a step).
    fn fader_glide(&mut self, gate: f32, n: usize) {
        let g0 = self.gate;
        let (mut g, mut p) = (self.gain, self.pan);
        let (mut pl, mut pr) = pan_gains(p);
        // Where the last block left the fader vs where this block's values start: normally
        // equal (0.0 error); a setter drained in the same tick as the glide is ramped out over
        // this block instead of stepping.
        let a0 = if g0 == 1.0 { [g * pl, g * pr] } else { [g * pl * g0, g * pr * g0] };
        let err = [self.cur_g[0] - a0[0], self.cur_g[1] - a0[1]];
        let mut last = self.cur_g;
        for i in 0..n {
            if self.gain_glide.active() { g = self.gain_glide.next(); }
            if self.pan_glide.active() {
                p = self.pan_glide.next();
                (pl, pr) = pan_gains(p);
            }
            let k = if g0 == gate { gate } else { g0 + (gate - g0) * (i + 1) as f32 / n as f32 };
            let (mut a, mut b) = if k == 1.0 { (g * pl, g * pr) } else { (g * pl * k, g * pr * k) };
            if err != [0.0, 0.0] && i + 1 < n {
                let w = 1.0 - (i + 1) as f32 / n as f32;
                a += err[0] * w;
                b += err[1] * w;
            }
            self.left[i] *= a;
            self.right[i] *= b;
            last = [a, b];
        }
        self.gain = g;
        self.pan = p;
        self.cur_g = last;
    }
}

/// A bus's interleaved block (STREAM's lives in the engine state).
#[inline]
fn bus_block<'a>(stream: &'a [f32], buses: &'a [Bus], bus: BusId) -> &'a [f32] {
    if bus == BusId::STREAM { stream } else { &buses[bus.index()].interleaved }
}

/// Bus fader while a glide runs: per-sample glide gain x a linear on/off ramp from `gate0` to
/// `gate1`. Returns (glide gain, last applied gain).
/// `err` (last applied gain minus this block's start value; normally 0) is ramped out over
/// the block so a setter drained in the same tick doesn't step.
fn glide_fader(l: &mut [f32], r: &mut [f32], glide: &mut Glide, gate0: f32, gate1: f32, err: f32) -> (f32, f32) {
    let n = l.len().min(r.len());
    let (mut g, mut v) = (glide.target, glide.target * gate1);
    for i in 0..n {
        g = glide.next();
        let k = if gate0 == gate1 { gate1 } else { gate0 + (gate1 - gate0) * (i + 1) as f32 / n as f32 };
        v = if k == 1.0 { g } else { g * k };
        if err != 0.0 && i + 1 < n { v += err * (1.0 - (i + 1) as f32 / n as f32); }
        l[i] *= v;
        r[i] *= v;
    }
    (g, v)
}

/// d += x * g, with g ramping linearly from `from` to `to` across the block.
fn ramp_add_into(dl: &mut [f32], dr: &mut [f32], l: &[f32], r: &[f32], from: f32, to: f32) {
    let n = l.len().min(r.len()).min(dl.len()).min(dr.len());
    if from == to {
        if to == 1.0 {
            add_into(dl, dr, l, r);
        } else {
            for i in 0..n {
                dl[i] += l[i] * to;
                dr[i] += r[i] * to;
            }
        }
        return;
    }
    let step = (to - from) / n as f32;
    let mut g = from;
    for i in 0..n {
        g += step;
        dl[i] += l[i] * g;
        dr[i] += r[i] * g;
    }
}

/// d = d * (1 - f) + x * f, with f ramping per sample toward `target` over [ROUTE_FADE_FRAMES]
/// (steady f = 1: d = x exactly). Returns the new f.
fn mix_toward(dl: &mut [f32], dr: &mut [f32], l: &[f32], r: &[f32], mut f: f32, target: f32) -> f32 {
    let n = l.len().min(r.len()).min(dl.len()).min(dr.len());
    if f == target {
        if f == 1.0 {
            dl[..n].copy_from_slice(&l[..n]);
            dr[..n].copy_from_slice(&r[..n]);
        }
        return f;
    }
    for i in 0..n {
        f = route_step(f, target);
        let g = 1.0 - f;
        dl[i] = dl[i] * g + l[i] * f;
        dr[i] = dr[i] * g + r[i] * f;
    }
    f
}

/// Catmull-Rom cubic between p[1] and p[2] at t in [0, 1).
#[inline]
fn catmull_rom(p: &[f32], t: f32) -> f32 {
    let (p0, p1, p2, p3) = (p[0], p[1], p[2], p[3]);
    p1 + 0.5 * t * (p2 - p0 + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3 + t * (3.0 * (p1 - p2) + p3 - p0)))
}

/// Linear fade over the first (fade-in) or last (fade-out) EDGE_FADE_FRAMES frames.
fn fade(l: &mut [f32], r: &mut [f32], fade_in: bool) {
    let len = l.len().min(EDGE_FADE_FRAMES);
    if len == 0 { return; }
    let start = if fade_in { 0 } else { l.len() - len };
    for k in 0..len {
        let g = if fade_in { (k + 1) as f32 / len as f32 } else { (len - k - 1) as f32 / len as f32 };
        l[start + k] *= g;
        r[start + k] *= g;
    }
}

fn discard_frames(c: &mut SampleConsumer, frames: usize) {
    let s = (frames * CHANNELS).min(c.slots() / CHANNELS * CHANNELS);
    if s > 0 {
        if let Ok(chunk) = c.read_chunk(s) { chunk.commit_all(); }
    }
}

#[inline]
fn add_into(dl: &mut [f32], dr: &mut [f32], l: &[f32], r: &[f32]) {
    for (d, s) in dl.iter_mut().zip(l) { *d += *s; }
    for (d, s) in dr.iter_mut().zip(r) { *d += *s; }
}

/// One step of a linear routing ramp toward `target` (lands on it exactly; stays in [0, 1]).
#[inline]
fn route_step(f: f32, target: f32) -> f32 {
    const STEP: f32 = 1.0 / ROUTE_FADE_FRAMES as f32;
    let f = if target > f { f + STEP } else { f - STEP };
    // f32 sums of 1/960 drift by ~1e-5 over a fade: land within half a step, so a fade takes
    // exactly ROUTE_FADE_FRAMES samples and ends on exactly 0.0 / 1.0 (the fast paths).
    if (target - f).abs() <= 0.5 * STEP { target } else { f }
}

/// a += x * f, b += x * (1 - f), with f ramping per sample toward `target`. Returns the new f.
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

/// d += x * f, with f ramping per sample toward `target`. Returns the new f.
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

/// Pan law: constant-power (sin/cos) normalised to unity at centre and clamped to 0 dB,
/// i.e. centre = 0 dB on both sides, hard pan = far side silent, near side 0 dB (no boost).
/// For pan p: θ = (p+1)·π/4, gL = min(1, √2·cos θ), gR = min(1, √2·sin θ).
///
/// On a mono strip ([InputMode] other than Stereo: L == R) this is a mono panner: centre plays
/// the signal at 0 dB on both sides (exactly what a Stereo strip with identical L/R did before
/// input modes existed); towards a side the near channel stays at 0 dB and the far one follows
/// √2·sin / √2·cos down to silence. It is a centre-unity law, not constant power: the summed
/// power gL² + gR² goes from 2 at centre to 1 at hard pan (-3 dB at the sides relative to centre).
pub fn pan_gains(pan: f32) -> (f32, f32) {
    let th = (pan.clamp(-1.0, 1.0) + 1.0) * std::f32::consts::FRAC_PI_4;
    let s2 = std::f32::consts::SQRT_2;
    ((s2 * th.cos()).min(1.0), (s2 * th.sin()).min(1.0))
}

/// Linear below [SOFT_CLIP_KNEE], tanh saturation above, never exceeds ±1.0.
#[inline]
pub fn soft_clip(x: f32) -> (f32, bool) {
    let a = x.abs();
    if a <= SOFT_CLIP_KNEE || !a.is_finite() {
        return (if a.is_finite() { x } else { 0.0 }, false);
    }
    let room = 1.0 - SOFT_CLIP_KNEE;
    let y = SOFT_CLIP_KNEE + room * ((a - SOFT_CLIP_KNEE) / room).tanh();
    (y.copysign(x), true)
}

// ---------------------------------------------------------------------------------------------
// Public control API

/// Entry point.
pub struct Engine;

impl Engine {
    /// Spawn the engine thread and return the control handle.
    pub fn start() -> EngineHandle {
        let (cmd_tx, mut cmd_rx) = rtrb::RingBuffer::<Command>::new(CMD_CAPACITY);
        let (mut gar_tx, garbage_rx) = rtrb::RingBuffer::<Garbage>::new(GARBAGE_CAPACITY);
        let shared = Arc::new(EngineShared::default());
        let running = Arc::new(AtomicBool::new(true));
        // The ducker (and its banks) is built here, on the caller's thread, and moved in.
        let ducker_params = ParamBank::new(&DUCKER_PARAMS);
        let ducker_meters = MeterBank::new(&DUCKER_METERS);
        let ducker = MsDucker::new(ducker_params.clone(), ducker_meters.clone());
        // STREAM loudness master + meter: one param bank, one meter bank shared by both.
        let loudness_params = ParamBank::new(&LOUDNESS_PARAMS);
        let loudness_meters = MeterBank::new(&LOUDNESS_METERS);
        let loudness = Box::new(LoudnessMaster::new(loudness_params.clone(), Some(loudness_meters.clone())));
        let loud_meter = Box::new(LoudnessMeter::new(Some(loudness_meters.clone())));
        let loudness_control = loud_meter.control().clone();
        let (sh, run) = (shared.clone(), running.clone());
        let thread = std::thread::Builder::new()
            .name("tapehand-engine".into())
            .spawn(move || {
                tapehand_core::set_pro_audio_thread();
                // Voice Clean's FFT plans are cached per thread: allocate them here, once.
                denoise::warm_up_thread();
                let mut st = EngineState::with_loudness(ducker, loudness, loud_meter);
                let mut clock = timer::Clock::new(BLOCK_FRAMES, SAMPLE_RATE);
                let period = clock.period_ticks();
                let mut load_avg = 0.0f32;
                while run.load(Ordering::Acquire) {
                    let t0 = timer::now_ticks();
                    // Drain commands, but only while we can hand back whatever they release.
                    while gar_tx.slots() >= 1 {
                        let Ok(cmd) = cmd_rx.pop() else { break };
                        if let Some(g) = st.apply(cmd) {
                            if let Err(rtrb::PushError::Full(_g)) = gar_tx.push(g) {
                                unreachable!("checked slots before pop");
                            }
                        }
                    }
                    st.process(&sh);
                    let load = (timer::now_ticks() - t0) as f32 / period as f32;
                    load_avg += 0.05 * (load - load_avg);
                    sh.load.store(load_avg);
                    sh.load_max.fetch_max_pos(load);
                    sh.ticks.fetch_add(1, Ordering::Relaxed);
                    clock.wait_next(5);
                    sh.resyncs.store(clock.resyncs, Ordering::Relaxed);
                }
                st
            })
            .expect("spawn engine thread");
        EngineHandle {
            cmd_tx,
            garbage_rx,
            shared,
            channels: HashMap::new(),
            outputs: HashMap::new(),
            next_id: 1,
            running,
            thread: Some(thread),
            ducker_params,
            ducker_meters,
            loudness_params,
            loudness_meters,
            loudness_control,
        }
    }
}

/// Control handle (UI thread). Not Sync; owns the command queue producer.
pub struct EngineHandle {
    cmd_tx: rtrb::Producer<Command>,
    garbage_rx: rtrb::Consumer<Garbage>,
    shared: Arc<EngineShared>,
    channels: HashMap<ChannelId, Arc<ChannelShared>>,
    outputs: HashMap<OutputId, Arc<OutputShared>>,
    next_id: u32,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<EngineState>>,
    ducker_params: Arc<ParamBank>,
    ducker_meters: Arc<MeterBank>,
    loudness_params: Arc<ParamBank>,
    loudness_meters: Arc<MeterBank>,
    loudness_control: Arc<LoudnessControl>,
}

impl EngineHandle {
    fn send(&mut self, cmd: Command) -> Result<(), (EngineError, Command)> {
        self.cmd_tx.push(cmd).map_err(|rtrb::PushError::Full(c)| (EngineError::QueueFull, c))
    }
    fn send_simple(&mut self, cmd: Command) -> Result<(), EngineError> { self.send(cmd).map_err(|(e, _)| e) }
    fn check_ch(&self, ch: ChannelId) -> Result<(), EngineError> {
        if self.channels.contains_key(&ch) { Ok(()) } else { Err(EngineError::UnknownChannel) }
    }

    /// Add an empty channel strip (no input, 0 dB, centre, unmuted).
    pub fn add_channel(&mut self) -> Result<ChannelId, EngineError> {
        if self.channels.len() >= MAX_CHANNELS { return Err(EngineError::TooManyChannels); }
        let id = ChannelId(self.next_id);
        let shared = Arc::new(ChannelShared::default());
        // cur_g starts at 0: the strip fades in to its first gain over one block (no transient).
        let ch = Channel::new(id, shared.clone());
        self.send_simple(Command::AddChannel(Box::new(ch)))?;
        self.next_id += 1;
        self.channels.insert(id, shared);
        Ok(id)
    }
    pub fn remove_channel(&mut self, ch: ChannelId) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        self.send_simple(Command::RemoveChannel(ch))?;
        self.channels.remove(&ch);
        Ok(())
    }
    /// Attach (or detach with None) the channel's input ring. The old consumer comes back as garbage.
    pub fn set_input(&mut self, ch: ChannelId, input: Option<SampleConsumer>) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        self.send_simple(Command::SetInput(ch, input))
    }
    /// How the strip reads its stereo input (Stereo / mono sum / input 1 / input 2). Applied at the
    /// top of the strip; a change crossfades over one block. Default Stereo.
    pub fn set_input_mode(&mut self, ch: ChannelId, mode: InputMode) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        self.send_simple(Command::SetInputMode(ch, mode))
    }
    /// Does the strip's raw input look mono? Some(Left) = input 2 is silent, Some(Right) = input 1
    /// is silent, Some(MonoSum) = both carry the same signal; None = stereo, silent so far, or not
    /// measured yet. Each call asks the engine for another 1.5 s window, so poll it (e.g. every
    /// UI frame) while the answer matters; a strip nobody asks about costs nothing. The verdict
    /// is from the last window that had signal and resets when the input changes. Never switches
    /// anything by itself.
    pub fn input_mono_hint(&self, ch: ChannelId) -> Option<InputMode> {
        self.channels.get(&ch).and_then(|c| c.mono_hint())
    }
    /// Capture compensation: a gain of `db` (clamped to 0..=[CAPTURE_BOOST_MAX_DB]) at the very top
    /// of the strip, to undo an attenuation applied before capture (e.g. an app's Windows session
    /// volume, which per-app capture sees). Ramps over 20 ms. Default 0 dB (untouched). The boost
    /// guard drops it back to 0 dB by itself when the input gets far too loud for it (the
    /// attenuation was undone behind our back); see [EngineHandle::take_boost_guard].
    pub fn set_capture_boost(&mut self, ch: ChannelId, db: f32) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        let db = if db.is_finite() { db.clamp(0.0, CAPTURE_BOOST_MAX_DB) } else { 0.0 };
        self.send_simple(Command::SetCaptureBoost(ch, db_to_gain(db)))
    }
    /// True once after the boost guard tripped on this channel (its boost is back at 0 dB; set it
    /// again to re-arm). False for an unknown channel.
    pub fn take_boost_guard(&self, ch: ChannelId) -> bool {
        self.channels.get(&ch).is_some_and(|c| c.boost_guard.swap(false, Ordering::Relaxed))
    }
    pub fn set_gain_db(&mut self, ch: ChannelId, db: f32) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        self.send_simple(Command::SetGain(ch, db_to_gain(db)))
    }
    /// -1.0 (left) .. 0.0 (centre) .. +1.0 (right). See [pan_gains] for the law.
    pub fn set_pan(&mut self, ch: ChannelId, pan: f32) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        self.send_simple(Command::SetPan(ch, pan))
    }
    pub fn set_mute(&mut self, ch: ChannelId, mute: bool) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        self.send_simple(Command::SetMute(ch, mute))
    }
    pub fn set_solo(&mut self, ch: ChannelId, solo: bool) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        self.send_simple(Command::SetSolo(ch, solo))
    }
    /// Mark a channel as a voice source: its post-fader signal feeds the ducker key (and the mix,
    /// never ducked). Default false.
    pub fn set_mic(&mut self, ch: ChannelId, mic: bool) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        self.send_simple(Command::SetMic(ch, mic))
    }
    /// Let the voice ducker duck this channel's mid voice band. Default true; ignored for mic
    /// channels (they are never ducked).
    pub fn set_duck(&mut self, ch: ChannelId, duck: bool) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        self.send_simple(Command::SetDuck(ch, duck))
    }
    /// Parameters of the engine's voice ducker ([ducker::DUCKER_PARAMS]); write from the UI,
    /// persist with [ParamBank::to_bytes]`(ducker::DUCKER_MAGIC)`.
    pub fn ducker_params(&self) -> &Arc<ParamBank> { &self.ducker_params }
    /// Meters of the engine's voice ducker ([ducker::DUCKER_METERS]).
    pub fn ducker_meters(&self) -> &Arc<MeterBank> { &self.ducker_meters }
    /// Parameters of the STREAM loudness master ([loudness::LOUDNESS_PARAMS]: limiter, auto-ride;
    /// both off by default). Persist with [ParamBank::to_bytes]`(loudness::LOUDNESS_MAGIC)`;
    /// presets: [loudness::apply_loudness_preset].
    pub fn loudness_params(&self) -> &Arc<ParamBank> { &self.loudness_params }
    /// STREAM loudness meters ([loudness::LOUDNESS_METERS]; the meter taps STREAM post clip).
    /// Read with `load()`, never `take()`; values <= -100 mean "no reading".
    pub fn loudness_meters(&self) -> &Arc<MeterBank> { &self.loudness_meters }
    /// Running / stand-by and reset of the STREAM loudness meter.
    pub fn loudness_control(&self) -> &Arc<LoudnessControl> { &self.loudness_control }

    /// Insert at `index` (clamped to the chain length). On error the effect is handed back.
    pub fn insert_effect(&mut self, ch: ChannelId, index: usize, fx: Box<dyn AudioEffect>) -> Result<(), (EngineError, Box<dyn AudioEffect>)> {
        if let Err(e) = self.check_ch(ch) { return Err((e, fx)); }
        self.send(Command::InsertEffect(ch, index, fx)).map_err(|(e, c)| match c {
            Command::InsertEffect(_, _, fx) => (e, fx),
            _ => unreachable!(),
        })
    }
    pub fn remove_effect(&mut self, ch: ChannelId, index: usize) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        self.send_simple(Command::RemoveEffect(ch, index))
    }
    pub fn move_effect(&mut self, ch: ChannelId, from: usize, to: usize) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        self.send_simple(Command::MoveEffect(ch, from, to))
    }
    pub fn set_effect_bypass(&mut self, ch: ChannelId, index: usize, bypass: bool) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        self.send_simple(Command::SetEffectBypass(ch, index, bypass))
    }
    pub fn set_master_gain_db(&mut self, db: f32) -> Result<(), EngineError> { self.send_simple(Command::MasterGain(db_to_gain(db))) }
    pub fn set_master_mute(&mut self, mute: bool) -> Result<(), EngineError> { self.send_simple(Command::MasterMute(mute)) }

    fn check_bus(bus: BusId) -> Result<(), EngineError> {
        if bus.is_valid() { Ok(()) } else { Err(EngineError::UnknownBus) }
    }
    /// A channel's send to a non-Stream bus: level (dB; <= -96 is off), mute, tap. Default for
    /// every send: 0 dB, unmuted, post-fader (a new bus mirrors the Stream mix). The STREAM
    /// "send" is the channel fader itself: setting it is a no-op.
    pub fn set_send(&mut self, ch: ChannelId, bus: BusId, gain_db: f32, mute: bool, tap: SendTap) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        Self::check_bus(bus)?;
        self.send_simple(Command::SetSend { ch, bus, gain: db_to_gain(gain_db), mute, tap })
    }
    /// Run (or stop) a non-Stream bus. Buses other than STREAM start inactive.
    pub fn set_bus_active(&mut self, bus: BusId, active: bool) -> Result<(), EngineError> {
        Self::check_bus(bus)?;
        self.send_simple(Command::SetBusActive(bus, active))
    }
    /// Bus fader in dB (STREAM: the master fader).
    pub fn set_bus_gain_db(&mut self, bus: BusId, db: f32) -> Result<(), EngineError> {
        Self::check_bus(bus)?;
        self.send_simple(Command::SetBusGain(bus, db_to_gain(db)))
    }
    /// Bus mute (STREAM: the master mute).
    pub fn set_bus_mute(&mut self, bus: BusId, mute: bool) -> Result<(), EngineError> {
        Self::check_bus(bus)?;
        self.send_simple(Command::SetBusMute(bus, mute))
    }
    /// Voice ducker on this bus's bed (defaults: STREAM on, the others off).
    pub fn set_bus_ducked(&mut self, bus: BusId, ducked: bool) -> Result<(), EngineError> {
        Self::check_bus(bus)?;
        self.send_simple(Command::SetBusDucked(bus, ducked))
    }
    /// What a non-Stream bus plays: its own mix or a lower bus's output (MONITOR -> STREAM).
    pub fn set_listen(&mut self, bus: BusId, listen: Listen) -> Result<(), EngineError> {
        Self::check_bus(bus)?;
        if let Listen::Bus(x) = listen { Self::check_bus(x)?; }
        self.send_simple(Command::SetListen(bus, listen))
    }
    /// Solo-in-place (engine default, old sessions) or Monitor-only cue (new sessions).
    pub fn set_solo_mode(&mut self, mode: SoloMode) -> Result<(), EngineError> { self.send_simple(Command::SetSoloMode(mode)) }
    /// Glide a channel's fader (bus STREAM) or send level (other bus) to `target_db` over
    /// `frames` samples, per sample along dB, landing exactly.
    pub fn glide_gain_db(&mut self, ch: ChannelId, bus: BusId, target_db: f32, frames: u32) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        Self::check_bus(bus)?;
        self.send_simple(Command::Glide { ch, bus, param: GlideParam::Gain, target: db_to_gain(target_db), frames })
    }
    /// Glide a channel's pan (-1..1) over `frames` samples, linearly in pan position.
    pub fn glide_pan(&mut self, ch: ChannelId, target: f32, frames: u32) -> Result<(), EngineError> {
        self.check_ch(ch)?;
        self.send_simple(Command::Glide { ch, bus: BusId::STREAM, param: GlideParam::Pan, target, frames })
    }
    /// Glide a bus fader (STREAM: master) to `target_db` over `frames` samples.
    pub fn glide_bus_gain_db(&mut self, bus: BusId, target_db: f32, frames: u32) -> Result<(), EngineError> {
        Self::check_bus(bus)?;
        self.send_simple(Command::BusGlide { bus, target: db_to_gain(target_db), frames })
    }

    /// Add a sink: the engine pushes every master (STREAM) block (interleaved stereo) into it,
    /// dropping the whole block if it doesn't fit.
    pub fn add_output(&mut self, producer: SampleProducer) -> Result<OutputId, EngineError> {
        self.add_output_on(BusId::STREAM, producer)
    }
    /// Add a sink fed by `bus` (an inactive bus delivers silence).
    pub fn add_output_on(&mut self, bus: BusId, producer: SampleProducer) -> Result<OutputId, EngineError> {
        Self::check_bus(bus)?;
        if self.outputs.len() >= MAX_OUTPUTS { return Err(EngineError::TooManyOutputs); }
        let id = OutputId(self.next_id);
        let shared = Arc::new(OutputShared::default());
        let o = Output { id, producer, shared: shared.clone(), bus, prev_bus: None, scratch: vec![0.0; BLOCK_FRAMES * CHANNELS] };
        self.send_simple(Command::AddOutput(Box::new(o)))?;
        self.next_id += 1;
        self.outputs.insert(id, shared);
        Ok(id)
    }
    /// Move an output to another bus (crossfades over one block).
    pub fn set_output_bus(&mut self, id: OutputId, bus: BusId) -> Result<(), EngineError> {
        Self::check_bus(bus)?;
        if !self.outputs.contains_key(&id) { return Err(EngineError::UnknownOutput); }
        self.send_simple(Command::SetOutputBus(id, bus))
    }
    pub fn remove_output(&mut self, id: OutputId) -> Result<(), EngineError> {
        if !self.outputs.contains_key(&id) { return Err(EngineError::UnknownOutput); }
        self.send_simple(Command::RemoveOutput(id))?;
        self.outputs.remove(&id);
        Ok(())
    }
    /// Blocks dropped because the output ring was full.
    pub fn output_dropped_blocks(&self, id: OutputId) -> Option<u64> {
        self.outputs.get(&id).map(|o| o.dropped_blocks.load(Ordering::Relaxed))
    }

    /// Input latency policy: steady-state target (blocks kept buffered; excess trimmed when the
    /// ring never drained below it for 0.3 s) and hard cap (immediate trim). Defaults 2 / 10.
    pub fn set_input_latency(&mut self, target_blocks: usize, max_blocks: usize) -> Result<(), EngineError> {
        self.send_simple(Command::SetInputLatency { target_blocks, max_blocks })
    }

    /// Read (and reset the peak accumulators of) a channel's meters.
    pub fn meters(&self, ch: ChannelId) -> Option<Meter> { self.channels.get(&ch).map(|c| c.meters.read()) }
    /// The STREAM bus meters (same as `bus_meters(BusId::STREAM)`).
    pub fn master_meters(&self) -> Meter { self.shared.master().read() }
    /// A bus's meters (peak_pre = pre-clip, peak / rms = output). Reading resets the peaks.
    pub fn bus_meters(&self, bus: BusId) -> Option<Meter> {
        bus.is_valid().then(|| self.shared.bus_meters[bus.index()].read())
    }
    /// Sum of the latencies (samples) the channel's inserts report, bypassed ones included.
    pub fn channel_latency(&self, ch: ChannelId) -> Option<u32> {
        self.channels.get(&ch).map(|c| c.latency.load(Ordering::Relaxed))
    }
    /// Latency (samples) a bus adds after the channel mix, refreshed every block. STREAM: the
    /// loudness master's (0, or [loudness::LIM_LATENCY] = 96 while the limiter is engaged; it
    /// switches at the silent midpoint of the engage fade). Other buses: 0. None for an unknown bus.
    pub fn bus_latency(&self, bus: BusId) -> Option<u32> {
        bus.is_valid().then(|| self.shared.bus_latency[bus.index()].load(Ordering::Relaxed))
    }
    pub fn channel_stats(&self, ch: ChannelId) -> Option<ChannelStats> {
        self.channels.get(&ch).map(|c| ChannelStats {
            underruns: c.underruns.load(Ordering::Relaxed),
            starved_ticks: c.starved_ticks.load(Ordering::Relaxed),
            rate_ppm: c.rate_ppm.load(),
            trimmed_frames: c.trimmed_frames.load(Ordering::Relaxed),
            buffered_frames: c.buffered_frames.load(Ordering::Relaxed),
        })
    }
    /// Engine load etc. Resets `load_max`.
    pub fn stats(&self) -> EngineStats {
        EngineStats {
            load: self.shared.load.load(),
            load_max: self.shared.load_max.take(),
            ticks: self.shared.ticks.load(Ordering::Relaxed),
            resyncs: self.shared.resyncs.load(Ordering::Relaxed),
            clipped_samples: self.shared.clipped_samples.load(Ordering::Relaxed),
            sample_rate: SAMPLE_RATE,
            block_frames: BLOCK_FRAMES,
        }
    }
    pub fn channel_ids(&self) -> Vec<ChannelId> {
        let mut v: Vec<_> = self.channels.keys().copied().collect();
        v.sort();
        v
    }
    pub fn is_running(&self) -> bool { self.thread.as_ref().is_some_and(|t| !t.is_finished()) }

    /// Drop everything the engine handed back. Call every UI frame. Returns items dropped.
    pub fn collect_garbage(&mut self) -> usize { self.collect_garbage_with(drop) }
    /// Like [Self::collect_garbage] but lets the caller inspect/keep items.
    pub fn collect_garbage_with(&mut self, mut f: impl FnMut(Garbage)) -> usize {
        let mut n = 0;
        while let Ok(g) = self.garbage_rx.pop() {
            f(g);
            n += 1;
        }
        n
    }

    /// Stop the engine thread and drop all engine state (channels, effects, rings) on THIS thread.
    pub fn shutdown(mut self) { self.stop(); }
    fn stop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(t) = self.thread.take() {
            if let Ok(state) = t.join() { drop(state); }
        }
        // Commands still queued at shutdown live inside the ring and are dropped with it.
        self.collect_garbage();
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) { self.stop(); }
}

#[cfg(test)]
mod routing_tests {
    //! Ducker routing, driven on EngineState directly (apply + process, no thread). Signals come
    //! from a generator insert on input-less channels, so the input stage plays no part.
    use super::*;
    use crate::ducker::{m as dm, p as dp};

    pub(super) const SR: f64 = SAMPLE_RATE as f64;

    pub(super) fn sig(f: f64, a: f32, n: u64) -> f32 { (a as f64 * (2.0 * std::f64::consts::PI * f * n as f64 / SR).sin()) as f32 }

    /// Writes a sine (L = R) over whatever the channel had.
    pub(super) struct Gen { pub f: f64, pub a: f32, pub n: u64 }
    impl AudioEffect for Gen {
        fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
            for (x, y) in l.iter_mut().zip(r.iter_mut()) {
                let v = sig(self.f, self.a, self.n);
                *x = v;
                *y = v;
                self.n += 1;
            }
        }
    }

    pub(super) struct Rig { pub st: EngineState, pub shared: EngineShared, pub params: Arc<ParamBank>, pub meters: Arc<MeterBank> }

    pub(super) fn rig() -> Rig {
        let params = ParamBank::new(&DUCKER_PARAMS);
        let meters = MeterBank::new(&DUCKER_METERS);
        let st = EngineState::new(MsDucker::new(params.clone(), meters.clone()));
        Rig { st, shared: EngineShared::default(), params, meters }
    }

    impl Rig {
        pub(super) fn cmd(&mut self, c: Command) { assert!(self.st.apply(c).is_none(), "command rejected"); }
        /// Channel `id` playing a sine of peak `a` at `f` Hz, linear gain `g`.
        pub(super) fn tone(&mut self, id: u32, f: f64, a: f32, g: f32) -> ChannelId {
            let id = ChannelId(id);
            self.cmd(Command::AddChannel(Box::new(Channel::new(id, Arc::new(ChannelShared::default())))));
            self.cmd(Command::InsertEffect(id, 0, Box::new(Gen { f, a, n: 0 })));
            self.cmd(Command::SetGain(id, g));
            id
        }
        /// Process `blocks` blocks; returns the master L/R (post soft clip).
        pub(super) fn run(&mut self, blocks: usize) -> (Vec<f32>, Vec<f32>) {
            let (mut l, mut r) = (Vec::new(), Vec::new());
            for _ in 0..blocks {
                self.st.process(&self.shared);
                l.extend_from_slice(&self.st.mix_l);
                r.extend_from_slice(&self.st.mix_r);
            }
            (l, r)
        }
        pub(super) fn gr(&self) -> f32 { self.meters.load(dm::GR_MID) }
    }

    /// Amplitude of the f component (window must hold whole cycles).
    pub(super) fn amp(x: &[f32], f: f64) -> f64 {
        let (mut s, mut c) = (0.0, 0.0);
        for (i, v) in x.iter().enumerate() {
            let ph = 2.0 * std::f64::consts::PI * f * i as f64 / SR;
            s += *v as f64 * ph.sin();
            c += *v as f64 * ph.cos();
        }
        2.0 / x.len() as f64 * (s * s + c * c).sqrt()
    }
    pub(super) fn db(x: f64) -> f64 { 20.0 * x.log10() }
    /// The last second (300 Hz and 1 kHz both complete whole cycles in it).
    pub(super) fn last_second(x: &[f32]) -> &[f32] { &x[x.len() - SAMPLE_RATE as usize..] }

    pub(super) const MIC_F: f64 = 300.0;
    pub(super) const MIC_A: f32 = 0.25; // -12 dBFS peak: far above THRESHOLD + RANGE (-28 dBFS) -> full DEPTH
    pub(super) const BED_F: f64 = 1000.0;
    pub(super) const BED_A: f32 = 0.1;
    const BLOCKS: usize = 200; // 2 s

    /// (a) No mic channels: the master is bit-identical to the plain channel sum (soft clip of
    /// sum(sig * gain * pan) in channel order), and the ducker never engages.
    #[test]
    fn routing_no_mic_is_bit_identical_sum() {
        let mut r = rig();
        let chans = [(1u32, 500.0, 0.3f32, 1.0f32, 0.0f32), (2, 1000.0, 0.4, 0.5, 0.3), (3, 2500.0, 0.2, 0.8, -0.6)];
        for &(id, f, a, g, pan) in &chans {
            r.tone(id, f, a, g);
            r.cmd(Command::SetPan(ChannelId(id), pan));
        }
        let (l, rr) = r.run(50);
        // block 0 holds the fade-in ramp of the strip gains; compare from block 1 on
        for i in BLOCK_FRAMES..l.len() {
            let (mut el, mut er) = (0.0f32, 0.0f32);
            for &(_, f, a, g, pan) in &chans {
                let (pl, pr) = pan_gains(pan);
                let s = sig(f, a, i as u64);
                el += s * (g * pl);
                er += s * (g * pr);
            }
            assert_eq!(l[i].to_bits(), soft_clip(el).0.to_bits(), "L sample {i}");
            assert_eq!(rr[i].to_bits(), soft_clip(er).0.to_bits(), "R sample {i}");
        }
        assert_eq!(r.gr(), 0.0);
    }

    /// (b) A loud mic ducks a centred bed by about DEPTH; the mic itself passes unchanged.
    #[test]
    fn routing_mic_ducks_bed_by_depth_and_is_not_ducked() {
        let mut r = rig();
        let depth = r.params.get(dp::DEPTH) as f64;
        assert_eq!(depth, 9.0);
        let mic = r.tone(1, MIC_F, MIC_A, 1.0);
        r.cmd(Command::SetMic(mic, true)); // duck flag stays at its default (true): ignored for mics
        r.tone(2, BED_F, BED_A, 1.0);
        let (l, rr) = r.run(BLOCKS);
        let (l, rr) = (last_second(&l), last_second(&rr));
        let bed_change = db(amp(l, BED_F) / BED_A as f64);
        assert!((bed_change + depth).abs() < 1.0, "bed change {bed_change:.2} dB, want about -{depth} dB");
        assert!((db(amp(rr, BED_F) / BED_A as f64) - bed_change).abs() < 1e-3, "L/R ducked alike");
        let mic_change = db(amp(l, MIC_F) / MIC_A as f64);
        assert!(mic_change.abs() < 0.01, "mic changed by {mic_change:.4} dB");
        assert!((r.gr() as f64 - depth).abs() < 0.5, "gr:mid {}", r.gr());
        assert_eq!(r.meters.load(dm::LED_ACTIVE), 1.0);
        assert!(r.meters.take(dm::PK_KEY) > 0.2);
    }

    /// (c) A non-mic channel with duck off is not reduced even while the ducker is fully engaged.
    #[test]
    fn routing_duck_off_channel_is_not_reduced() {
        let mut r = rig();
        let mic = r.tone(1, MIC_F, MIC_A, 1.0);
        r.cmd(Command::SetMic(mic, true));
        let bed = r.tone(2, BED_F, BED_A, 1.0);
        r.cmd(Command::SetDuck(bed, false));
        let (l, _) = r.run(BLOCKS);
        let l = last_second(&l);
        assert!((r.gr() - 9.0).abs() < 0.5, "ducker engaged: gr:mid {}", r.gr());
        let change = db(amp(l, BED_F) / BED_A as f64);
        assert!(change.abs() < 1e-3, "duck-off channel changed by {change:.4} dB");
        assert!(db(amp(l, MIC_F) / MIC_A as f64).abs() < 0.01);
    }

    /// (d) A muted mic, or a mic soloed out, puts silence on the key: no duck, bed bit-identical.
    #[test]
    fn routing_muted_or_soloed_out_mic_does_not_duck() {
        for solo_bed in [false, true] {
            let mut r = rig();
            let mic = r.tone(1, MIC_F, MIC_A, 1.0);
            r.cmd(Command::SetMic(mic, true));
            let bed = r.tone(2, BED_F, BED_A, 1.0);
            if solo_bed { r.cmd(Command::SetSolo(bed, true)); } else { r.cmd(Command::SetMute(mic, true)); }
            let (l, rr) = r.run(BLOCKS);
            assert_eq!(r.gr(), 0.0, "solo_bed={solo_bed}");
            assert_eq!(r.meters.load(dm::LED_ACTIVE), 0.0);
            let (pl, pr) = pan_gains(0.0);
            for i in BLOCK_FRAMES..l.len() {
                let s = sig(BED_F, BED_A, i as u64);
                assert_eq!(l[i].to_bits(), soft_clip(s * pl).0.to_bits(), "solo_bed={solo_bed} L sample {i}");
                assert_eq!(rr[i].to_bits(), soft_clip(s * pr).0.to_bits(), "solo_bed={solo_bed} R sample {i}");
            }
        }
    }

    /// Turning the mic flag off releases the duck back to exact unity.
    #[test]
    fn routing_mic_off_releases_to_unity() {
        let mut r = rig();
        let mic = r.tone(1, MIC_F, MIC_A, 1.0);
        r.cmd(Command::SetMic(mic, true));
        r.tone(2, BED_F, BED_A, 1.0);
        r.run(100);
        assert!(r.gr() > 8.0);
        r.cmd(Command::SetMic(mic, false));
        r.run(150); // hold 150 ms + release 400 ms (from full depth) is well inside 1.5 s
        assert_eq!(r.gr(), 0.0);
    }

    /// Like [Rig::tone], with the generator started `n0` samples in (sets the phase at block edges).
    pub(super) fn tone_at(r: &mut Rig, id: u32, f: f64, a: f32, n0: u64) -> ChannelId {
        let id = ChannelId(id);
        r.cmd(Command::AddChannel(Box::new(Channel::new(id, Arc::new(ChannelShared::default())))));
        r.cmd(Command::InsertEffect(id, 0, Box::new(Gen { f, a, n: n0 })));
        id
    }

    /// Max |x[i] - x[i-1]|, starting from `prev` (the sample before `x`).
    pub(super) fn max_step(prev: f32, x: &[f32]) -> f32 {
        let mut p = prev;
        x.iter().fold(0.0f32, |m, &v| { let d = (v - p).abs(); p = v; m.max(d) })
    }

    /// Max sample step of the clean, unducked master (soft clip of the plain sum) over 1 s.
    pub(super) fn clean_max_step(tones: &[(f64, f32, u64)]) -> f32 {
        let s = |i: u64| soft_clip(tones.iter().map(|&(f, a, n0)| sig(f, a, i + n0)).sum::<f32>()).0;
        (1..SAMPLE_RATE as u64).map(|i| (s(i) - s(i - 1)).abs()).fold(0.0, f32::max)
    }

    // Generator offsets set the phase on block edges (where a routing change lands). The mic sits
    // at its peak (a quarter of its 160-sample period); the bed's offset was picked by a scan as
    // the phase where the unsmoothed jump is largest (the ducker's shelves feed most of the input
    // straight through, so part of the bed's level change rides on their transient instead).
    pub(super) const MIC_N0: u64 = 40;
    pub(super) const BED_N0: u64 = 10;
    pub(super) const STEP_TOL: f32 = 1.2;
    pub(super) const STEP_EPS: f32 = 1e-4;

    /// Mic + bed with the ducker fully engaged, then `toggle(mic, bed)` and `post` blocks.
    /// `snap` jumps the routing (the old, unsmoothed behaviour) as a negative control.
    /// Returns the rig and the master L (last pre-toggle sample, post-toggle samples).
    fn toggle_run(toggle: fn(ChannelId, ChannelId) -> Command, snap: bool, post: usize) -> (Rig, f32, Vec<f32>) {
        let mut r = rig();
        let mic = tone_at(&mut r, 1, MIC_F, MIC_A, MIC_N0);
        r.cmd(Command::SetMic(mic, true));
        let bed = tone_at(&mut r, 2, BED_F, BED_A, BED_N0);
        let (pre, _) = r.run(100);
        assert!(r.gr() > 8.5, "ducker engaged: gr:mid {}", r.gr());
        r.cmd(toggle(mic, bed));
        if snap {
            for id in [mic, bed] { r.st.ch_mut(id).unwrap().snap_route(); }
        }
        let (l, _) = r.run(post);
        (r, *pre.last().unwrap(), l)
    }

    /// DUCK off on a bed channel while the ducker is fully engaged: the bed channel crossfades to
    /// direct (no step), then plays unducked.
    #[test]
    fn routing_duck_toggle_is_click_free() {
        let toggle: fn(ChannelId, ChannelId) -> Command = |_, bed| Command::SetDuck(bed, false);
        let clean = clean_max_step(&[(MIC_F, MIC_A, MIC_N0), (BED_F, BED_A, BED_N0)]);
        let (r, prev, l) = toggle_run(toggle, false, 150);
        let step = max_step(prev, &l);
        let (_, sprev, sl) = toggle_run(toggle, true, 2);
        let snapped = max_step(sprev, &sl);
        eprintln!("duck toggle: max step {step:.5} (clean {clean:.5}, ratio {:.3}); unsmoothed {snapped:.5}", step / clean);
        assert!(step <= STEP_TOL * clean + STEP_EPS, "step {step} vs clean {clean}");
        assert!(snapped > STEP_TOL * clean + STEP_EPS, "negative control: unsmoothed step {snapped} should fail");
        // after the fade: unducked bed, mic unchanged, ducker still engaged by the mic
        let l = last_second(&l);
        let bed_change = db(amp(l, BED_F) / BED_A as f64);
        assert!(bed_change.abs() < 1e-3, "bed changed by {bed_change:.4} dB after DUCK off");
        assert!(db(amp(l, MIC_F) / MIC_A as f64).abs() < 0.01);
        assert!(r.gr() > 8.5, "gr:mid {}", r.gr());
        let c = &r.st.channels[1];
        assert_eq!((c.bed_frac, c.key_frac), (0.0, 0.0));
    }

    /// MIC off on the mic channel while the ducker is fully engaged: the mic crossfades into the
    /// (still ducked) bed and the key fades out, then the bed releases on the ducker's own RELEASE.
    /// No step anywhere; ends at unity.
    #[test]
    fn routing_mic_toggle_is_click_free() {
        let toggle: fn(ChannelId, ChannelId) -> Command = |mic, _| Command::SetMic(mic, false);
        let clean = clean_max_step(&[(MIC_F, MIC_A, MIC_N0), (BED_F, BED_A, BED_N0)]);
        // 2 s: HOLD 150 ms + RELEASE 400 ms are over before the last second starts
        let (r, prev, l) = toggle_run(toggle, false, 200);
        let step = max_step(prev, &l);
        let (_, sprev, sl) = toggle_run(toggle, true, 2);
        let snapped = max_step(sprev, &sl);
        eprintln!("mic toggle: max step {step:.5} (clean {clean:.5}, ratio {:.3}); unsmoothed {snapped:.5}", step / clean);
        assert!(step <= STEP_TOL * clean + STEP_EPS, "step {step} vs clean {clean}");
        assert!(snapped > STEP_TOL * clean + STEP_EPS, "negative control: unsmoothed step {snapped} should fail");
        assert_eq!(r.gr(), 0.0);
        let l = last_second(&l);
        for (f, a) in [(MIC_F, MIC_A), (BED_F, BED_A)] {
            let change = db(amp(l, f) / a as f64);
            assert!(change.abs() < 1e-3, "{f} Hz changed by {change:.4} dB after release");
        }
        let c = &r.st.channels[0];
        assert_eq!((c.bed_frac, c.key_frac), (1.0, 0.0));
    }

    /// A strip added with its flags set, or flagged before its first block (session restore),
    /// starts at its routing; a later toggle ramps and lands exactly on the target after
    /// ROUTE_FADE_FRAMES.
    #[test]
    fn routing_fresh_strip_starts_at_target_and_fade_lands_exactly() {
        let mut r = rig();
        let mut ch = Channel::new(ChannelId(7), Arc::new(ChannelShared::default()));
        ch.mic = true;
        r.cmd(Command::AddChannel(Box::new(ch)));
        let c = r.st.ch_mut(ChannelId(7)).unwrap();
        assert_eq!((c.bed_frac, c.key_frac), (0.0, 1.0));

        let id = r.tone(1, BED_F, BED_A, 1.0);
        r.cmd(Command::SetDuck(id, false)); // not processed yet: snaps
        assert_eq!(r.st.ch_mut(id).unwrap().bed_frac, 0.0);
        r.run(1);
        r.cmd(Command::SetDuck(id, true)); // audible now: fades
        assert_eq!(r.st.ch_mut(id).unwrap().bed_frac, 0.0);
        r.run(1);
        let f = r.st.ch_mut(id).unwrap().bed_frac;
        assert!(f > 0.4 && f < 0.6, "half-way after one block: {f}");
        assert_eq!(ROUTE_FADE_FRAMES, 2 * BLOCK_FRAMES);
        r.run(1);
        assert_eq!(r.st.ch_mut(id).unwrap().bed_frac, 1.0);
    }
}

#[cfg(test)]
mod alloc_count {
    //! Counting global allocator for the test binary: counts only on threads that opted in, so
    //! parallel tests don't interfere.
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU64, Ordering};

    pub struct Counting;
    thread_local! {
        static ON: Cell<bool> = const { Cell::new(false) };
        static COUNT: Cell<u64> = const { Cell::new(0) };
    }
    pub static TOTAL: AtomicU64 = AtomicU64::new(0);

    #[inline]
    fn note() {
        let _ = ON.try_with(|on| {
            if on.get() {
                let _ = COUNT.try_with(|c| c.set(c.get() + 1));
                TOTAL.fetch_add(1, Ordering::Relaxed);
            }
        });
    }

    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 { note(); unsafe { System.alloc(l) } }
        unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 { note(); unsafe { System.alloc_zeroed(l) } }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) { note(); unsafe { System.dealloc(p, l) } }
        unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 { note(); unsafe { System.realloc(p, l, n) } }
    }

    #[global_allocator]
    static A: Counting = Counting;

    /// Runs `f` and returns how many allocations / frees / reallocs it made on this thread.
    pub fn count<R>(f: impl FnOnce() -> R) -> (u64, R) {
        COUNT.with(|c| c.set(0));
        ON.with(|o| o.set(true));
        let r = f();
        ON.with(|o| o.set(false));
        (COUNT.with(|c| c.get()), r)
    }
}

#[cfg(test)]
mod bus_tests {
    //! Mix buses, sends, cue, per-bus ducking, listen, outputs, glides, bypass with latency.
    //! Driven on EngineState directly like the routing tests (whose helpers are reused).
    use super::routing_tests::*;
    use super::*;
    use crate::ducker::p as dp;

    const MON: BusId = BusId::MONITOR;
    const B2: BusId = BusId(2);

    /// Constant L / R.
    struct Dc(f32, f32);
    impl AudioEffect for Dc {
        fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
            l.fill(self.0);
            r.fill(self.1);
        }
    }
    /// Silences the channel.
    struct Kill;
    impl AudioEffect for Kill {
        fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
            l.fill(0.0);
            r.fill(0.0);
        }
    }
    struct Gain(f32);
    impl AudioEffect for Gain {
        fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
            for v in l.iter_mut().chain(r.iter_mut()) { *v *= self.0; }
        }
    }
    /// Pure delay of `lat` samples that reports it (a latent insert, like denoise).
    struct Delay { l: Vec<f32>, r: Vec<f32>, w: usize, lat: usize }
    impl Delay {
        fn new(lat: usize) -> Self { Self { l: vec![0.0; lat + 1], r: vec![0.0; lat + 1], w: 0, lat } }
    }
    impl AudioEffect for Delay {
        fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
            let m = self.lat + 1;
            for (a, b) in l.iter_mut().zip(r.iter_mut()) {
                self.l[self.w] = *a;
                self.r[self.w] = *b;
                let rd = (self.w + m - self.lat) % m;
                *a = self.l[rd];
                *b = self.r[rd];
                self.w = (self.w + 1) % m;
            }
        }
        fn latency_samples(&self) -> u32 { self.lat as u32 }
    }

    /// STREAM L/R and the L/R of buses 1 and 2, per sample.
    #[derive(Default)]
    struct Out { sl: Vec<f32>, sr: Vec<f32>, ml: Vec<f32>, mr: Vec<f32>, bl: Vec<f32>, br: Vec<f32> }

    fn run_all(r: &mut Rig, blocks: usize) -> Out {
        let mut o = Out::default();
        for _ in 0..blocks {
            r.st.process(&r.shared);
            o.sl.extend_from_slice(&r.st.mix_l);
            o.sr.extend_from_slice(&r.st.mix_r);
            o.ml.extend_from_slice(&r.st.buses[1].bed_l);
            o.mr.extend_from_slice(&r.st.buses[1].bed_r);
            o.bl.extend_from_slice(&r.st.buses[2].bed_l);
            o.br.extend_from_slice(&r.st.buses[2].bed_r);
        }
        o
    }

    fn bits_eq(a: &[f32], b: &[f32], from: usize, what: &str) {
        assert_eq!(a.len(), b.len());
        for i in from..a.len() {
            assert_eq!(a[i].to_bits(), b[i].to_bits(), "{what}: sample {i}: {} vs {}", a[i], b[i]);
        }
    }

    fn add_plain(r: &mut Rig, id: u32, fx: Box<dyn AudioEffect>) -> (ChannelId, Arc<ChannelShared>) {
        let id = ChannelId(id);
        let sh = Arc::new(ChannelShared::default());
        r.cmd(Command::AddChannel(Box::new(Channel::new(id, sh.clone()))));
        r.cmd(Command::InsertEffect(id, 0, fx));
        (id, sh)
    }

    /// Mic + bed + duck-off channel, ducker engaged by the mic.
    fn three(r: &mut Rig) -> (ChannelId, ChannelId, ChannelId) {
        let mic = r.tone(1, MIC_F, MIC_A, 1.0);
        r.cmd(Command::SetMic(mic, true));
        let bed = r.tone(2, BED_F, BED_A, 0.8);
        r.cmd(Command::SetPan(bed, -0.4));
        let dir = r.tone(3, 2500.0, 0.1, 1.0);
        r.cmd(Command::SetDuck(dir, false));
        (mic, bed, dir)
    }

    /// Defaults: STREAM ducked and running, the other buses off and not ducked, in-place solo.
    #[test]
    fn bus_defaults() {
        let r = rig();
        assert_eq!(r.st.solo_mode, SoloMode::InPlace);
        assert!(r.st.buses[0].ducked && r.st.buses[0].duck_amt == 1.0);
        for b in 1..MAX_BUSES {
            assert!(!r.st.buses[b].enabled && !r.st.buses[b].ducked && !r.st.buses[b].running());
        }
        let s = SendState::default();
        assert_eq!((s.gain, s.mute, s.tap), (1.0, false, SendTap::PostFader));
    }

    /// A post-fader send at 0 dB to an un-ducked bus equals STREAM with its ducking off
    /// (bit for bit), while the ducker is engaged (and still ducks... nothing).
    #[test]
    fn bus_postfader_send_0db_unducked_equals_stream_bed_plus_direct() {
        let mut r = rig();
        three(&mut r);
        r.cmd(Command::SetBusDucked(BusId::STREAM, false));
        r.cmd(Command::SetBusActive(MON, true));
        let o = run_all(&mut r, 200);
        assert!(r.gr() > 8.0, "ducker engaged: {}", r.gr());
        // block 0: the bus fades in and its sends ramp up; STREAM's duck amount ramps out over
        // two blocks (the ducker's attack takes longer than that anyway)
        bits_eq(&o.ml, &o.sl, 3 * BLOCK_FRAMES, "monitor L vs stream L");
        bits_eq(&o.mr, &o.sr, 3 * BLOCK_FRAMES, "monitor R vs stream R");
        // and STREAM is really un-ducked: the bed tone at its fader level x pan
        let (pl, _) = pan_gains(-0.4);
        let a = amp(last_second(&o.sl), BED_F);
        assert!((db(a / (BED_A * 0.8 * pl) as f64)).abs() < 0.01, "stream bed {a} vs {}", BED_A * 0.8 * pl);
    }

    /// A pre-fader send ignores the STREAM fader (pan and mute still apply).
    #[test]
    fn bus_prefader_send_ignores_stream_fader() {
        let mut r = rig();
        let ch = r.tone(1, BED_F, 0.3, 0.1);
        r.cmd(Command::SetPan(ch, 0.5));
        r.cmd(Command::SetBusActive(MON, true));
        r.cmd(Command::SetSend { ch, bus: MON, gain: 1.0, mute: false, tap: SendTap::PreFader });
        let o = run_all(&mut r, 20);
        let (pl, pr) = pan_gains(0.5);
        for i in 2 * BLOCK_FRAMES..o.ml.len() {
            let s = sig(BED_F, 0.3, i as u64);
            assert!((o.ml[i] - s * pl).abs() < 1e-6 && (o.mr[i] - s * pr).abs() < 1e-6, "monitor at {i}: {} {}", o.ml[i], o.mr[i]);
            assert!((o.sl[i] - s * 0.1 * pl).abs() < 1e-6, "stream at {i}");
        }
        // channel mute silences pre-fader sends too
        r.cmd(Command::SetMute(ch, true));
        let o = run_all(&mut r, 3);
        assert!(o.ml[BLOCK_FRAMES..].iter().chain(&o.mr[BLOCK_FRAMES..]).all(|v| *v == 0.0));
    }

    /// An input-tap send takes the signal before the inserts.
    #[test]
    fn bus_input_send_skips_inserts() {
        let mut r = rig();
        let (ch, _) = add_plain(&mut r, 1, Box::new(Kill));
        let (mut prod, cons) = tapehand_core::stereo_ring(BLOCK_FRAMES * 8);
        let push = |p: &mut SampleProducer, frames: usize| {
            let v: Vec<f32> = (0..frames).flat_map(|_| [0.5f32, -0.25]).collect();
            tapehand_core::push_interleaved(p, &v);
        };
        push(&mut prod, BLOCK_FRAMES * 3);
        r.cmd(Command::SetInput(ch, Some(cons)));
        r.cmd(Command::SetBusActive(MON, true));
        r.cmd(Command::SetSend { ch, bus: MON, gain: 1.0, mute: false, tap: SendTap::Input });
        let mut o = Out::default();
        for _ in 0..30 {
            push(&mut prod, BLOCK_FRAMES);
            let b = run_all(&mut r, 1);
            o.sl.extend(b.sl);
            o.ml.extend(b.ml);
            o.mr.extend(b.mr);
        }
        let (pl, pr) = pan_gains(0.0);
        assert!(o.sl.iter().all(|v| *v == 0.0), "the inserts kill the stream");
        for i in 3 * BLOCK_FRAMES..o.ml.len() {
            assert!((o.ml[i] - 0.5 * pl).abs() < 1e-6 && (o.mr[i] + 0.25 * pr).abs() < 1e-6, "monitor at {i}: {} {}", o.ml[i], o.mr[i]);
        }
    }

    /// Cue: STREAM is bit-identical with and without a cue; MONITOR plays exactly the cued
    /// channel (post-fader) while the cue is held, and returns to its own mix after.
    #[test]
    fn cue_never_touches_stream_and_monitor_plays_cue() {
        let mk = || {
            let mut r = rig();
            let (_, bed, _) = three(&mut r);
            r.cmd(Command::SetSoloMode(SoloMode::Cue));
            r.cmd(Command::SetBusActive(MON, true));
            (r, bed)
        };
        let (mut a, _) = mk();
        let (mut b, bed) = mk();
        let oa = run_all(&mut a, 10);
        let ob = run_all(&mut b, 10);
        b.cmd(Command::SetSolo(bed, true));
        let oa2 = run_all(&mut a, 50);
        let ob2 = run_all(&mut b, 50);
        b.cmd(Command::SetSolo(bed, false));
        let oa3 = run_all(&mut a, 20);
        let ob3 = run_all(&mut b, 20);
        for (x, y) in [(&oa, &ob), (&oa2, &ob2), (&oa3, &ob3)] {
            bits_eq(&x.sl, &y.sl, 0, "stream L with/without cue");
            bits_eq(&x.sr, &y.sr, 0, "stream R with/without cue");
        }
        // cue fade = 2 blocks; afterwards MONITOR = the bed channel post-fader (0.8 x pan)
        let (pl, pr) = pan_gains(-0.4);
        let t = [0.8 * pl, 0.8 * pr];
        for i in 2 * BLOCK_FRAMES..ob2.ml.len() {
            let s = sig(BED_F, BED_A, (10 * BLOCK_FRAMES + i) as u64);
            assert_eq!(ob2.ml[i].to_bits(), (s * t[0]).to_bits(), "cue L at {i}");
            assert_eq!(ob2.mr[i].to_bits(), (s * t[1]).to_bits(), "cue R at {i}");
        }
        // after the cue: back to the un-ducked own mix (equal to the run that never cued)
        bits_eq(&ob3.ml, &oa3.ml, 2 * BLOCK_FRAMES, "monitor after cue");

        // two cued channels: MONITOR = their post-fader sum, in channel order
        let (mut c, bed) = mk();
        let dir = ChannelId(3);
        c.cmd(Command::SetSolo(bed, true));
        c.cmd(Command::SetSolo(dir, true));
        let oc = run_all(&mut c, 20);
        for i in 2 * BLOCK_FRAMES..oc.ml.len() {
            let s = sig(BED_F, BED_A, i as u64);
            let d = sig(2500.0, 0.1, i as u64);
            let (dl, dr) = pan_gains(0.0);
            assert_eq!(oc.ml[i].to_bits(), ((0.0 + s * t[0]) + d * dl).to_bits(), "two cues L at {i}");
            assert_eq!(oc.mr[i].to_bits(), ((0.0 + s * t[1]) + d * dr).to_bits(), "two cues R at {i}");
        }
        // releasing the cue doesn't dip: MONITOR's level (RMS per 120 samples) stays within
        // 1 dB of the lower of the cue's and the own mix's
        c.cmd(Command::SetSolo(bed, false));
        c.cmd(Command::SetSolo(dir, false));
        let rel = run_all(&mut c, 4);
        let rms = |x: &[f32]| (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt();
        let floor = rms(&oc.ml[oc.ml.len() - BLOCK_FRAMES..]).min(rms(&rel.ml[3 * BLOCK_FRAMES..]));
        for w in rel.ml[..3 * BLOCK_FRAMES].chunks(120) {
            assert!(db(rms(w) / floor) > -1.0, "dip on cue release: {:.2} dB", db(rms(w) / floor));
        }
    }

    /// A strip restored with a bypassed insert (insert + bypass before its first block) never
    /// runs the insert.
    #[test]
    fn bypass_on_a_fresh_strip_snaps() {
        let mut r = rig();
        let id = r.tone(1, BED_F, 0.5, 1.0);
        r.cmd(Command::InsertEffect(id, 1, Box::new(Kill)));
        r.cmd(Command::SetEffectBypass(id, 1, true));
        assert_eq!(r.st.channels[0].inserts[1].mix, 0.0);
        let (l, _) = r.run(2);
        let (pl, _) = pan_gains(0.0);
        for i in BLOCK_FRAMES..l.len() {
            assert_eq!(l[i].to_bits(), (sig(BED_F, 0.5, i as u64) * pl).to_bits());
        }
    }

    /// A setter and a glide drained in the same tick: the glide starts without a step.
    #[test]
    fn glide_after_setter_has_no_step() {
        let mut r = rig();
        let (id, _) = add_plain(&mut r, 1, Box::new(Dc(0.5, 0.5)));
        r.cmd(Command::SetBusActive(MON, true));
        run_all(&mut r, 3);
        r.cmd(Command::SetGain(id, 0.2));
        r.cmd(Command::Glide { ch: id, bus: BusId::STREAM, param: GlideParam::Gain, target: 1.0, frames: 2000 });
        r.cmd(Command::SetSend { ch: id, bus: MON, gain: 0.2, mute: false, tap: SendTap::PostFader });
        r.cmd(Command::Glide { ch: id, bus: MON, param: GlideParam::Gain, target: 1.0, frames: 2000 });
        r.cmd(Command::SetBusGain(MON, 0.2));
        r.cmd(Command::BusGlide { bus: MON, target: 1.0, frames: 2000 });
        let prev = (r.st.mix_l[BLOCK_FRAMES - 1], r.st.buses[1].bed_l[BLOCK_FRAMES - 1]);
        let o = run_all(&mut r, 6);
        assert!(max_step(prev.0, &o.sl) < 0.5 * 0.8 / 400.0, "stream step {}", max_step(prev.0, &o.sl));
        // MONITOR: send and bus fader both ramp 1 -> 0.2 over the block (a product of two
        // one-block ramps); unsmoothed this would be a single step of 0.5 x (1 - 0.04) = 0.48
        assert!(max_step(prev.1, &o.ml) < 0.005, "monitor step {}", max_step(prev.1, &o.ml));
        let (pl, _) = pan_gains(0.0);
        assert_eq!(o.sl.last().unwrap().to_bits(), (0.5 * (1.0 * pl)).to_bits());
    }

    /// Two ducked buses fed the same bed duck identically; a bus with ducking off is
    /// bit-identical to the un-ducked bed (the same bus with the ducker disabled).
    #[test]
    fn duck_per_bus() {
        let mk = |enabled: bool| {
            let mut r = rig();
            three(&mut r);
            if !enabled { r.params.set(dp::ENABLED, 0.0); }
            r.cmd(Command::SetBusActive(MON, true));
            r.cmd(Command::SetBusActive(B2, true));
            (r, enabled)
        };
        // two ducked buses
        let (mut r, _) = mk(true);
        r.cmd(Command::SetBusDucked(MON, true));
        r.cmd(Command::SetBusDucked(B2, true));
        let o = run_all(&mut r, 150);
        bits_eq(&o.ml, &o.bl, 0, "monitor L vs bus 2 L");
        bits_eq(&o.mr, &o.br, 0, "monitor R vs bus 2 R");
        // the ducker cuts the MID only: measure (L + R) / 2 of the panned bed
        let (pl, pr) = pan_gains(-0.4);
        let mid: Vec<f32> = o.ml.iter().zip(&o.mr).map(|(a, b)| 0.5 * (a + b)).collect();
        let ducked = db(amp(last_second(&mid), BED_F) / (BED_A * 0.8 * 0.5 * (pl + pr)) as f64);
        assert!((ducked + 9.0).abs() < 1.0, "monitor bed ducked by {ducked:.2} dB");
        // ducking off (default) vs the ducker disabled: bit-identical
        let (mut a, _) = mk(true);
        let (mut b, _) = mk(false);
        let oa = run_all(&mut a, 150);
        let ob = run_all(&mut b, 150);
        assert!(a.gr() > 8.0 && b.gr() == 0.0);
        bits_eq(&oa.ml, &ob.ml, 0, "un-ducked monitor L");
        bits_eq(&oa.mr, &ob.mr, 0, "un-ducked monitor R");
        assert!(oa.sl.iter().zip(&ob.sl).any(|(x, y)| x != y), "stream is ducked in one of them");
    }

    /// The toggle helper for click tests: mic + bed at the routing tests' worst-case phases,
    /// MONITOR running (not ducked) on its own mix, 100 blocks, then `toggle` and `post` blocks.
    /// Returns (rig, last pre-toggle MONITOR L sample, post-toggle MONITOR L).
    fn mon_toggle(setup: impl Fn(&mut Rig, ChannelId, ChannelId), toggle: impl Fn(&mut Rig, ChannelId, ChannelId), post: usize) -> (Rig, f32, Vec<f32>) {
        let mut r = rig();
        let mic = tone_at(&mut r, 1, MIC_F, MIC_A, MIC_N0);
        r.cmd(Command::SetMic(mic, true));
        let bed = tone_at(&mut r, 2, BED_F, BED_A, BED_N0);
        r.cmd(Command::SetBusActive(MON, true));
        setup(&mut r, mic, bed);
        let pre = run_all(&mut r, 100);
        assert!(r.gr() > 8.5, "ducker engaged: gr:mid {}", r.gr());
        toggle(&mut r, mic, bed);
        let o = run_all(&mut r, post);
        (r, *pre.ml.last().unwrap(), o.ml)
    }

    fn assert_click_free(what: &str, prev: f32, x: &[f32], clean: f32) {
        let step = max_step(prev, x);
        eprintln!("{what}: max step {step:.5} (clean {clean:.5}, ratio {:.3})", step / clean);
        assert!(step <= STEP_TOL * clean + STEP_EPS, "{what}: step {step} vs clean {clean}");
    }

    #[test]
    fn bus_toggles_are_click_free() {
        let clean = clean_max_step(&[(MIC_F, MIC_A, MIC_N0), (BED_F, BED_A, BED_N0)]);
        let none = |_: &mut Rig, _: ChannelId, _: ChannelId| {};
        // send mute: the bed leaves MONITOR
        let (_, prev, l) = mon_toggle(none, |r, _, bed| r.cmd(Command::SetSend { ch: bed, bus: MON, gain: 1.0, mute: true, tap: SendTap::PostFader }), 120);
        assert_click_free("send mute", prev, &l, clean);
        assert!(amp(last_second(&l), BED_F) < 1e-6, "bed gone from monitor");
        // send tap change post -> pre (fade out, switch, fade in)
        let (_, prev, l) = mon_toggle(none, |r, _, bed| r.cmd(Command::SetSend { ch: bed, bus: MON, gain: 1.0, mute: false, tap: SendTap::PreFader }), 120);
        assert_click_free("send tap", prev, &l, clean);
        // per-bus duck on while the ducker is engaged
        let (r, prev, l) = mon_toggle(none, |r, _, _| r.cmd(Command::SetBusDucked(MON, true)), 120);
        assert_click_free("bus duck on", prev, &l, clean);
        assert_eq!(r.st.buses[1].duck_amt, 1.0);
        // and off again
        let (_, prev, l) = mon_toggle(|r, _, _| r.cmd(Command::SetBusDucked(MON, true)), |r, _, _| r.cmd(Command::SetBusDucked(MON, false)), 120);
        assert_click_free("bus duck off", prev, &l, clean);
        // cue on (MONITOR goes from the full mix to the bed alone) and off
        let (_, prev, l) = mon_toggle(|r, _, _| r.cmd(Command::SetSoloMode(SoloMode::Cue)), |r, _, bed| r.cmd(Command::SetSolo(bed, true)), 120);
        assert_click_free("cue on", prev, &l, clean);
        assert!(amp(last_second(&l), MIC_F) < 1e-6, "only the cue plays");
        let (_, prev, l) = mon_toggle(
            |r, _, bed| { r.cmd(Command::SetSoloMode(SoloMode::Cue)); r.cmd(Command::SetSolo(bed, true)); },
            |r, _, bed| r.cmd(Command::SetSolo(bed, false)), 120);
        assert_click_free("cue off", prev, &l, clean);
        // bus mute
        let (_, prev, l) = mon_toggle(none, |r, _, _| r.cmd(Command::SetBusMute(MON, true)), 5);
        assert_click_free("bus mute", prev, &l, clean);
        // listen to STREAM (ducked) and back
        let (_, prev, l) = mon_toggle(none, |r, _, _| r.cmd(Command::SetListen(MON, Listen::Bus(BusId::STREAM))), 120);
        assert_click_free("listen stream", prev, &l, clean);
    }

    /// Bypassing a latent insert keeps the latency (the output doesn't move in time: it is the
    /// same signal, bit for bit, as with the insert running) and is click-free both ways.
    /// Toggling a zero-latency insert crossfades over one block.
    #[test]
    fn bypass_keeps_latency_and_is_click_free() {
        let mk = || {
            let mut r = rig();
            let id = tone_at(&mut r, 1, BED_F, 0.5, BED_N0);
            r.cmd(Command::InsertEffect(id, 1, Box::new(Delay::new(480 + 37))));
            (r, id)
        };
        let (mut a, id) = mk();
        let (mut b, _) = mk();
        let ref_out = run_all(&mut a, 120).sl;
        let mut out = run_all(&mut b, 30).sl;
        b.cmd(Command::SetEffectBypass(id, 1, true));
        out.extend(run_all(&mut b, 40).sl);
        b.cmd(Command::SetEffectBypass(id, 1, false));
        out.extend(run_all(&mut b, 50).sl);
        assert_eq!(b.st.channels[0].inserts[1].mix, 1.0);
        let clean = clean_max_step(&[(BED_F, 0.5, BED_N0)]);
        // (from block 2: the delayed tone itself starts with a step at sample 517)
        assert_click_free("latent bypass", out[2 * BLOCK_FRAMES - 1], &out[2 * BLOCK_FRAMES..], clean);
        // steady bypassed and after re-engage: identical to never bypassed
        bits_eq(&out[32 * BLOCK_FRAMES..70 * BLOCK_FRAMES], &ref_out[32 * BLOCK_FRAMES..70 * BLOCK_FRAMES], 0, "bypassed = running (time-aligned)");
        bits_eq(&out[75 * BLOCK_FRAMES..], &ref_out[75 * BLOCK_FRAMES..], 0, "after re-engage");

        // negative control: the pre-bus behaviour (bypass skips the insert at once, no delay
        // line, no crossfade) jumps in time
        let (mut c, _) = mk();
        let mut nc = run_all(&mut c, 30).sl;
        let s = &mut c.st.channels[0].inserts[1];
        (s.line, s.bypass, s.mix) = (None, true, 0.0);
        nc.extend(run_all(&mut c, 5).sl);
        let step = max_step(nc[2 * BLOCK_FRAMES - 1], &nc[2 * BLOCK_FRAMES..]);
        assert!(step > STEP_TOL * clean + STEP_EPS, "negative control: {step}");

        // a zero-latency gain insert: one-block crossfade, then exactly the dry signal
        let mut r = rig();
        let id = tone_at(&mut r, 1, BED_F, 0.5, BED_N0);
        r.cmd(Command::InsertEffect(id, 1, Box::new(Gain(0.25))));
        let pre = run_all(&mut r, 20).sl;
        r.cmd(Command::SetEffectBypass(id, 1, true));
        let post = run_all(&mut r, 20).sl;
        assert_click_free("gain bypass", *pre.last().unwrap(), &post, clean);
        let (pl, _) = pan_gains(0.0);
        for i in BLOCK_FRAMES..post.len() {
            let s = sig(BED_F, 0.5, (20 * BLOCK_FRAMES + i) as u64 + BED_N0);
            assert_eq!(post[i].to_bits(), (s * pl).to_bits(), "dry at {i}");
        }
    }

    /// The channel publishes the sum of its inserts' latencies (bypassed included).
    #[test]
    fn latency_sum_published() {
        let mut r = rig();
        let (id, sh) = add_plain(&mut r, 1, Box::new(Delay::new(480)));
        r.cmd(Command::InsertEffect(id, 1, Box::new(Delay::new(128))));
        r.cmd(Command::InsertEffect(id, 2, Box::new(Gain(0.5))));
        r.cmd(Command::SetEffectBypass(id, 1, true));
        r.run(1);
        assert_eq!(sh.latency.load(Ordering::Relaxed), 608);
        assert!(matches!(r.st.apply(Command::RemoveEffect(id, 0)), Some(Garbage::Effect(..))));
        r.run(1);
        assert_eq!(sh.latency.load(Ordering::Relaxed), 128);
    }

    fn monotonic(x: &[f32], up: bool) -> bool {
        x.windows(2).all(|w| if up { w[1] >= w[0] } else { w[1] <= w[0] })
    }

    /// Glides: per sample, along dB, over several blocks, monotonic, landing exactly; the plain
    /// fader takes over without a step.
    #[test]
    fn glide_lands_exactly_and_is_monotonic() {
        let mut r = rig();
        let (id, _) = add_plain(&mut r, 1, Box::new(Dc(0.5, 0.5)));
        r.run(2);
        let frames = 1000u32; // 2.08 blocks
        r.cmd(Command::Glide { ch: id, bus: BusId::STREAM, param: GlideParam::Gain, target: 0.1, frames });
        let (l, _) = r.run(4);
        let (pl, _) = pan_gains(0.0);
        let g: Vec<f32> = l.iter().map(|v| v / (0.5 * pl)).collect();
        assert!(monotonic(&l, false), "down glide not monotonic");
        let f = frames as usize;
        assert_eq!(l[f - 1].to_bits(), (0.5 * (0.1 * pl)).to_bits(), "lands exactly");
        assert!(l[f - 1..].iter().all(|v| v.to_bits() == (0.5 * (0.1 * pl)).to_bits()), "and stays");
        assert!(l[f - 2] > l[f - 1], "still moving just before the end");
        // along dB: half-way in time is half-way in dB (-10 dB)
        let mid = 20.0 * g[f / 2 - 1].log10();
        assert!((mid + 10.0).abs() < 0.05, "mid {mid} dB");
        assert_eq!(r.st.channels[0].gain, 0.1);
        // up from silence
        r.cmd(Command::SetGain(id, 0.0));
        r.run(2);
        r.cmd(Command::Glide { ch: id, bus: BusId::STREAM, param: GlideParam::Gain, target: 1.0, frames: 2400 });
        let (l, _) = r.run(6);
        assert!(monotonic(&l, true), "up glide not monotonic");
        assert_eq!(l[2399].to_bits(), (0.5 * (1.0 * pl)).to_bits());
        // pan glide
        r.cmd(Command::Glide { ch: id, bus: BusId::STREAM, param: GlideParam::Pan, target: 1.0, frames: 700 });
        let (l, rr) = r.run(3);
        assert!(monotonic(&l, false) && monotonic(&rr, true));
        assert_eq!(l[699].to_bits(), (0.5 * (1.0 * pan_gains(1.0).0)).to_bits());
        assert_eq!(r.st.channels[0].pan, 1.0);

        // send glide on MONITOR and the MONITOR / STREAM bus faders
        let mut r = rig();
        let (id, _) = add_plain(&mut r, 1, Box::new(Dc(0.5, 0.5)));
        r.cmd(Command::SetBusActive(MON, true));
        run_all(&mut r, 2);
        r.cmd(Command::Glide { ch: id, bus: MON, param: GlideParam::Gain, target: 0.25, frames: 1234 });
        let o = run_all(&mut r, 4);
        assert!(monotonic(&o.ml, false));
        assert_eq!(o.ml[1233].to_bits(), (0.5 * (0.25 * pl)).to_bits());
        assert!(o.sl.iter().all(|v| v.to_bits() == (0.5 * pl).to_bits()), "stream untouched");
        r.cmd(Command::BusGlide { bus: MON, target: 2.0, frames: 999 });
        r.cmd(Command::BusGlide { bus: BusId::STREAM, target: 0.5, frames: 1500 });
        let o = run_all(&mut r, 4);
        assert!(monotonic(&o.ml, true) && monotonic(&o.sl, false));
        assert_eq!(o.ml[998].to_bits(), ((0.5 * (0.25 * pl)) * 2.0).to_bits());
        assert_eq!(o.sl[1499].to_bits(), ((0.5 * pl) * 0.5).to_bits());
        assert_eq!((r.st.buses[1].gain, r.st.master_gain), (2.0, 0.5));
    }

    /// MONITOR listening to STREAM is STREAM, bit for bit (also with the soft clip working).
    #[test]
    fn listen_to_stream_equals_stream() {
        let mut r = rig();
        let (_, bed, _) = three(&mut r);
        let hot = r.tone(4, 700.0, 0.9, 1.0); // hot and not ducked: the stream clips
        r.cmd(Command::SetDuck(hot, false));
        r.cmd(Command::SetBusActive(MON, true));
        r.cmd(Command::SetSend { ch: bed, bus: MON, gain: 0.5, mute: false, tap: SendTap::PreFader });
        r.cmd(Command::SetListen(MON, Listen::Bus(BusId::STREAM)));
        let o = run_all(&mut r, 60);
        assert!(r.shared.clipped_samples.load(Ordering::Relaxed) > 0, "peak {}", o.sl.iter().fold(0.0f32, |m, v| m.max(v.abs())));
        bits_eq(&o.ml, &o.sl, 2 * BLOCK_FRAMES, "listen L");
        bits_eq(&o.mr, &o.sr, 2 * BLOCK_FRAMES, "listen R");
        // back to its own mix
        r.cmd(Command::SetListen(MON, Listen::Own));
        let o = run_all(&mut r, 5);
        assert!(o.ml[2 * BLOCK_FRAMES..].iter().zip(&o.sl[2 * BLOCK_FRAMES..]).any(|(a, b)| a != b));
    }

    /// Outputs push their own bus; moving one crossfades over one block, then follows the new bus.
    #[test]
    fn outputs_follow_their_bus() {
        let mut r = rig();
        let (_, bed, _) = three(&mut r);
        r.cmd(Command::SetBusActive(MON, true));
        r.cmd(Command::SetSend { ch: bed, bus: MON, gain: 1.0, mute: true, tap: SendTap::PostFader });
        let mut cons = Vec::new();
        for (k, bus) in [BusId::STREAM, MON, B2].into_iter().enumerate() {
            let (p, c) = tapehand_core::stereo_ring(BLOCK_FRAMES * 4);
            let o = Output { id: OutputId(k as u32), producer: p, shared: Arc::new(OutputShared::default()), bus, prev_bus: None, scratch: vec![0.0; BLOCK_FRAMES * CHANNELS] };
            r.cmd(Command::AddOutput(Box::new(o)));
            cons.push(c);
        }
        let read = |c: &mut SampleConsumer| -> Vec<f32> {
            let n = c.slots();
            let ch = c.read_chunk(n).unwrap();
            let (a, b) = ch.as_slices();
            let v: Vec<f32> = a.iter().chain(b).copied().collect();
            ch.commit_all();
            v
        };
        for _ in 0..5 {
            r.st.process(&r.shared);
            assert_eq!(read(&mut cons[0]), r.st.interleaved);
            assert_eq!(read(&mut cons[1]), r.st.buses[1].interleaved);
            assert!(read(&mut cons[2]).iter().all(|v| *v == 0.0), "inactive bus: silence");
        }
        assert_ne!(r.st.interleaved, r.st.buses[1].interleaved);
        r.cmd(Command::SetOutputBus(OutputId(1), BusId::STREAM));
        r.st.process(&r.shared);
        let x = read(&mut cons[1]);
        let (s, m) = (&r.st.interleaved, &r.st.buses[1].interleaved);
        assert_eq!(x[x.len() - 2..], s[s.len() - 2..], "lands on the new bus");
        assert!((x[0] - (m[0] * (1.0 - 1.0 / 480.0) + s[0] / 480.0)).abs() < 1e-6, "starts from the old bus");
        r.st.process(&r.shared);
        assert_eq!(read(&mut cons[1]), r.st.interleaved);
    }

    /// Nothing in process (nor in applying the realtime commands) allocates or frees, with every
    /// bus feature running and toggling.
    #[test]
    fn process_does_not_allocate() {
        let mut r = rig();
        let (mic, bed, dir) = three(&mut r);
        r.cmd(Command::InsertEffect(bed, 1, Box::new(Delay::new(600))));
        r.cmd(Command::SetSoloMode(SoloMode::Cue));
        for b in [MON, B2, BusId(3)] { r.cmd(Command::SetBusActive(b, true)); }
        r.cmd(Command::SetBusDucked(MON, true));
        r.cmd(Command::SetSend { ch: bed, bus: MON, gain: 0.5, mute: false, tap: SendTap::PreFader });
        r.cmd(Command::SetSend { ch: dir, bus: B2, gain: 0.7, mute: false, tap: SendTap::Input });
        r.cmd(Command::SetListen(BusId(3), Listen::Bus(MON)));
        // Voice Clean on a mono (mic: L == R, one RNNoise state) and a stereo strip (bed: R
        // scaled ahead of it, so L != R and both states run), the STREAM limiter and auto-ride on;
        // the meter runs anyway. Voice Clean needs its per-thread warm-up (the engine thread does
        // it before its loop).
        struct SkewR;
        impl AudioEffect for SkewR {
            fn process(&mut self, _l: &mut [f32], r: &mut [f32]) { for v in r.iter_mut() { *v *= 0.7; } }
        }
        crate::denoise::warm_up_thread();
        use crate::denoise::{p as dnp, VoiceClean, DENOISE_METERS, DENOISE_PARAMS};
        use crate::loudness::p as lp;
        let vcp = ParamBank::new(&DENOISE_PARAMS);
        r.cmd(Command::InsertEffect(mic, 1, Box::new(VoiceClean::new(vcp.clone(), MeterBank::new(&DENOISE_METERS)))));
        r.cmd(Command::InsertEffect(bed, 2, Box::new(SkewR)));
        r.cmd(Command::InsertEffect(bed, 3, Box::new(VoiceClean::new(vcp.clone(), MeterBank::new(&DENOISE_METERS)))));
        let lpb = r.st.loudness.params().clone();
        lpb.set(lp::LIM_ON, 1.0);
        lpb.set(lp::RIDE_ON, 1.0);
        let lctl = r.st.loud_meter.as_ref().unwrap().control().clone();
        let (p0, mut c0) = tapehand_core::stereo_ring(BLOCK_FRAMES * 4);
        let (p1, mut c1) = tapehand_core::stereo_ring(BLOCK_FRAMES * 4);
        r.cmd(Command::AddOutput(Box::new(Output { id: OutputId(1), producer: p0, shared: Arc::new(OutputShared::default()), bus: BusId::STREAM, prev_bus: None, scratch: vec![0.0; BLOCK_FRAMES * CHANNELS] })));
        r.cmd(Command::AddOutput(Box::new(Output { id: OutputId(2), producer: p1, shared: Arc::new(OutputShared::default()), bus: MON, prev_bus: None, scratch: vec![0.0; BLOCK_FRAMES * CHANNELS] })));
        // a ring-fed strip (L only, 1 kHz: whole periods per block) for the capture boost guard
        // and the mono hint, which only see real input (the generator strips above have none)
        let fed = ChannelId(9);
        let fed_sh = Arc::new(ChannelShared::default());
        r.cmd(Command::AddChannel(Box::new(Channel::new(fed, fed_sh.clone()))));
        let (mut fed_p, fed_c) = tapehand_core::stereo_ring(BLOCK_FRAMES * 8);
        let frame: Vec<f32> = (0..BLOCK_FRAMES).flat_map(|i| [sig(1000.0, 0.5, i as u64), 0.0]).collect();
        for _ in 0..2 { tapehand_core::push_interleaved(&mut fed_p, &frame); }
        r.cmd(Command::SetInput(fed, Some(fed_c)));
        for _ in 0..5 { tapehand_core::push_interleaved(&mut fed_p, &frame); r.st.process(&r.shared); }
        let drain = |c: &mut SampleConsumer| { let n = c.slots(); if let Ok(ch) = c.read_chunk(n) { ch.commit_all(); } };
        drain(&mut c0);
        drain(&mut c1);
        let (allocs, _) = alloc_count::count(|| {
            for k in 0..300usize {
                let ops: [Command; 2] = match k % 15 {
                    0 => [Command::SetSolo(bed, true), Command::SetEffectBypass(bed, 1, true)],
                    1 => [Command::SetSend { ch: mic, bus: MON, gain: 0.3, mute: false, tap: SendTap::Input }, Command::SetBusDucked(B2, true)],
                    2 => [Command::Glide { ch: bed, bus: BusId::STREAM, param: GlideParam::Gain, target: 0.3, frames: 2000 }, Command::Glide { ch: mic, bus: MON, param: GlideParam::Gain, target: 0.2, frames: 900 }],
                    3 => [Command::SetOutputBus(OutputId(2), BusId(3)), Command::SetListen(MON, Listen::Bus(BusId::STREAM))],
                    5 => [Command::SetSolo(bed, false), Command::SetEffectBypass(bed, 1, false)],
                    6 => [Command::BusGlide { bus: MON, target: 0.5, frames: 3000 }, Command::SetMic(dir, true)],
                    7 => [Command::SetBusMute(B2, true), Command::SetSoloMode(SoloMode::InPlace)],
                    9 => [Command::SetSolo(dir, true), Command::SetSend { ch: bed, bus: MON, gain: 0.5, mute: false, tap: SendTap::PostFader }],
                    10 => [Command::SetBusActive(B2, false), Command::SetListen(MON, Listen::Own)],
                    11 => [Command::SetSolo(dir, false), Command::SetMic(dir, false)],
                    12 => [Command::SetBusActive(B2, true), Command::SetSoloMode(SoloMode::Cue)],
                    13 => [Command::SetOutputBus(OutputId(2), MON), Command::Glide { ch: dir, bus: BusId::STREAM, param: GlideParam::Pan, target: -0.5, frames: 1500 }],
                    _ => [Command::SetBusMute(B2, false), Command::SetBusDucked(BusId::STREAM, k % 30 < 15)],
                };
                for c in ops { let _ = r.st.apply(c); }
                // input modes (crossfades), capture boost (ramps, a guard trip on the fed strip) and
                // the mono hint (accumulating, publishing)
                if k == 10 { let _ = r.st.apply(Command::SetCaptureBoost(fed, db_to_gain(60.0))); }
                if k == 40 { let _ = r.st.apply(Command::SetInputMode(fed, InputMode::Left)); }
                tapehand_core::push_interleaved(&mut fed_p, &frame);
                match k % 7 {
                    1 => { let _ = r.st.apply(Command::SetInputMode(bed, InputMode::MonoSum)); }
                    3 => { let _ = r.st.apply(Command::SetInputMode(mic, InputMode::Left)); let _ = r.st.apply(Command::SetInputMode(dir, InputMode::Right)); }
                    5 => { let _ = r.st.apply(Command::SetInputMode(bed, InputMode::Stereo)); let _ = r.st.apply(Command::SetInputMode(mic, InputMode::Right)); }
                    // capture boost on generator strips: ramps up / down (their input is silent)
                    2 => { let _ = r.st.apply(Command::SetCaptureBoost(bed, db_to_gain(6.0))); let _ = r.st.apply(Command::SetCaptureBoost(mic, db_to_gain(60.0))); }
                    6 => { let _ = r.st.apply(Command::SetCaptureBoost(bed, 1.0)); }
                    _ => {}
                }
                for c in r.st.channels.iter() { c.shared.hint_want.store(true, Ordering::Relaxed); }
                match k % 40 {
                    4 => lpb.set(lp::LIM_ON, 0.0),
                    8 => lpb.set(lp::RIDE_ON, 0.0),
                    14 => lpb.set(lp::LIM_ON, 1.0),
                    20 => lpb.set(lp::RIDE_ON, 1.0),
                    24 => vcp.set(dnp::ENABLE, 0.0),
                    26 => lpb.set(lp::LIM_CEILING, -3.0),
                    28 => { let _ = r.st.apply(Command::SetEffectBypass(mic, 1, true)); }
                    30 => vcp.set(dnp::ENABLE, 1.0),
                    32 => { let _ = r.st.apply(Command::SetEffectBypass(mic, 1, false)); }
                    36 => vcp.set(dnp::LIMIT, if k % 80 < 40 { 12.0 } else { 41.0 }),
                    _ => {}
                }
                // meter reset / stand-by once, late: the 1 s histogram rescan (100 sub-slices
                // after a reset) has run inside the count by then
                match k {
                    250 => lctl.request_reset(),
                    252 => lctl.set_running(false),
                    256 => lctl.set_running(true),
                    _ => {}
                }
                r.st.process(&r.shared);
                drain(&mut c0);
                drain(&mut c1);
            }
        });
        assert_eq!(allocs, 0, "allocations on the engine path");
        // the fed strip really exercised the guard and the hint inside the count
        assert!(fed_sh.boost_guard.load(Ordering::Relaxed), "boost guard tripped");
        assert_eq!(InputMode::from_code(fed_sh.hint.load(Ordering::Relaxed)), Some(InputMode::Left), "hint published");
        // the counter works
        let (n, v) = alloc_count::count(|| vec![1u8; 10]);
        assert!(n > 0 && v.len() == 10);
    }

    /// The offline renderer's variable block sizes (1..=BLOCK_FRAMES) through the same busy path
    /// (buses, sends, cue, listen, ducker, latent insert, Voice Clean, limiter and auto-ride,
    /// glides, outputs) allocate nothing either.
    #[test]
    fn process_frames_of_any_size_does_not_allocate() {
        let mut r = rig();
        let (mic, bed, dir) = three(&mut r);
        r.cmd(Command::InsertEffect(bed, 1, Box::new(Delay::new(600))));
        r.cmd(Command::SetSoloMode(SoloMode::Cue));
        for b in [MON, B2, BusId(3)] { r.cmd(Command::SetBusActive(b, true)); }
        r.cmd(Command::SetSend { ch: bed, bus: MON, gain: 0.5, mute: false, tap: SendTap::PreFader });
        r.cmd(Command::SetSend { ch: dir, bus: B2, gain: 0.7, mute: false, tap: SendTap::Input });
        r.cmd(Command::SetListen(BusId(3), Listen::Bus(MON)));
        crate::denoise::warm_up_thread();
        use crate::denoise::{VoiceClean, DENOISE_METERS, DENOISE_PARAMS};
        use crate::loudness::p as lp;
        r.cmd(Command::InsertEffect(mic, 1, Box::new(VoiceClean::new(ParamBank::new(&DENOISE_PARAMS), MeterBank::new(&DENOISE_METERS)))));
        let lpb = r.st.loudness.params().clone();
        lpb.set(lp::LIM_ON, 1.0);
        lpb.set(lp::RIDE_ON, 1.0);
        let (p0, mut c0) = tapehand_core::stereo_ring(BLOCK_FRAMES * 4);
        r.cmd(Command::AddOutput(Box::new(Output { id: OutputId(1), producer: p0, shared: Arc::new(OutputShared::default()), bus: MON, prev_bus: None, scratch: vec![0.0; BLOCK_FRAMES * CHANNELS] })));
        let drain = |c: &mut SampleConsumer| { let n = c.slots(); if let Ok(ch) = c.read_chunk(n) { ch.commit_all(); } };
        for _ in 0..5 { r.st.process(&r.shared); drain(&mut c0); }
        let sizes = [1usize, 479, 7, 473, 480, 240, 240, 100, 13, 367, 2];
        let (allocs, _) = alloc_count::count(|| {
            for k in 0..400usize {
                match k % 10 {
                    0 => { let _ = r.st.apply(Command::SetSolo(bed, true)); }
                    1 => { let _ = r.st.apply(Command::Glide { ch: bed, bus: BusId::STREAM, param: GlideParam::Gain, target: 0.3, frames: 2000 }); }
                    3 => { let _ = r.st.apply(Command::SetMic(dir, k % 20 < 10)); }
                    5 => { let _ = r.st.apply(Command::SetSolo(bed, false)); }
                    6 => { let _ = r.st.apply(Command::SetOutputBus(OutputId(1), if k % 20 < 10 { BusId(3) } else { MON })); }
                    7 => { let _ = r.st.apply(Command::SetInputMode(bed, if k % 20 < 10 { InputMode::MonoSum } else { InputMode::Stereo })); }
                    8 => { let _ = r.st.apply(Command::SetEffectBypass(bed, 1, k % 20 < 10)); }
                    _ => {}
                }
                r.st.process_frames(&r.shared, sizes[k % sizes.len()]);
                drain(&mut c0);
            }
        });
        assert_eq!(allocs, 0, "allocations on the variable-block engine path");
    }
}

#[cfg(test)]
mod input_mode_tests {
    //! Per-strip input mode (stereo / mono sum / input 1 / input 2) and the mono hint. Unlike the
    //! routing / bus tests these feed real input rings: a generator insert would overwrite the
    //! input after the mode stage.
    use super::routing_tests::*;
    use super::*;
    use InputMode::*;

    type Wave = Box<dyn FnMut(u64) -> (f32, f32)>;

    /// A strip fed through its input ring.
    struct Fed { id: ChannelId, sh: Arc<ChannelShared>, prod: SampleProducer, wave: Wave, n: u64 }
    impl Fed {
        fn push(&mut self, frames: usize) {
            let mut v = Vec::with_capacity(frames * CHANNELS);
            for _ in 0..frames {
                let (l, r) = (self.wave)(self.n);
                self.n += 1;
                v.push(l);
                v.push(r);
            }
            assert_eq!(tapehand_core::push_interleaved(&mut self.prod, &v), v.len(), "ring full");
        }
    }

    fn fed(r: &mut Rig, id: u32, wave: Wave) -> Fed {
        let id = ChannelId(id);
        let sh = Arc::new(ChannelShared::default());
        r.cmd(Command::AddChannel(Box::new(Channel::new(id, sh.clone()))));
        let (prod, cons) = tapehand_core::stereo_ring(BLOCK_FRAMES * 8);
        let mut f = Fed { id, sh, prod, wave, n: 0 };
        f.push(BLOCK_FRAMES * 2);
        r.cmd(Command::SetInput(id, Some(cons)));
        f
    }

    /// Feed every source one block, process one block; returns STREAM L/R and MONITOR bed L/R.
    fn step(r: &mut Rig, srcs: &mut [&mut Fed]) -> [Vec<f32>; 4] {
        for f in srcs.iter_mut() { f.push(BLOCK_FRAMES); }
        r.st.process(&r.shared);
        [r.st.mix_l.clone(), r.st.mix_r.clone(), r.st.buses[1].bed_l.clone(), r.st.buses[1].bed_r.clone()]
    }

    fn sine(f: f64, a: f32) -> impl Fn(u64) -> f32 { move |n| sig(f, a, n) }

    /// Each mode sets L / R before everything: STREAM, an input-tap send and the pre-fader meter
    /// all see the mode's signal.
    #[test]
    fn modes_set_left_right_at_the_top_of_the_strip() {
        for (mode, (wl, wr)) in [(Stereo, (0.5, -0.25)), (MonoSum, (0.125, 0.125)), (Left, (0.5, 0.5)), (Right, (-0.25, -0.25))] {
            let mut r = rig();
            let mut f = fed(&mut r, 1, Box::new(|_| (0.5, -0.25)));
            r.cmd(Command::SetBusActive(BusId::MONITOR, true));
            r.cmd(Command::SetSend { ch: f.id, bus: BusId::MONITOR, gain: 1.0, mute: false, tap: SendTap::Input });
            r.cmd(Command::SetInputMode(f.id, mode));
            for _ in 0..5 { step(&mut r, &mut [&mut f]); }
            let _ = f.sh.meters.read();
            let [sl, sr, ml, mr] = step(&mut r, &mut [&mut f]);
            let m = f.sh.meters.read();
            for i in 0..BLOCK_FRAMES {
                assert!((sl[i] - wl).abs() < 1e-6 && (sr[i] - wr).abs() < 1e-6, "{mode:?} stream [{i}]: {} {}", sl[i], sr[i]);
                assert!((ml[i] - wl).abs() < 1e-6 && (mr[i] - wr).abs() < 1e-6, "{mode:?} input tap [{i}]: {} {}", ml[i], mr[i]);
            }
            assert!((m.peak_pre[0] - wl.abs()).abs() < 1e-6 && (m.peak_pre[1] - wr.abs()).abs() < 1e-6, "{mode:?} meters {m:?}");
            if mode.is_mono() { assert_eq!(m.peak[0], m.peak[1], "{mode:?}: one meter's worth"); }
        }
    }

    /// A mode change crossfades over exactly one block: no step anywhere (DC input, so any
    /// sample-to-sample change is the fade itself), and the block after is the new mode exactly.
    #[test]
    fn mode_change_crossfades_over_one_block() {
        let mut r = rig();
        let mut f = fed(&mut r, 1, Box::new(|_| (0.5, 0.0)));
        let (mut l, mut rr) = (Vec::new(), Vec::new());
        let mut run = |r: &mut Rig, f: &mut Fed, blocks: usize| {
            for _ in 0..blocks {
                let [a, b, _, _] = step(r, &mut [f]);
                l.extend(a);
                rr.extend(b);
            }
        };
        run(&mut r, &mut f, 5);
        let id = f.id;
        let seq = [Right, Left, MonoSum, Stereo, Left, Stereo];
        for m in seq {
            r.cmd(Command::SetInputMode(id, m));
            run(&mut r, &mut f, 3);
        }
        // skip the first two blocks (input fade-in, fader fade-in)
        let max_step = |x: &[f32]| x.windows(2).skip(2 * BLOCK_FRAMES).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        let limit = 0.5 / BLOCK_FRAMES as f32 + 1e-6;
        assert!(max_step(&l) <= limit && max_step(&rr) <= limit, "steps {} {} > {limit}", max_step(&l), max_step(&rr));
        // each change lands in one block: the block after it is exactly the new mode's level
        let want = |m: InputMode| m.map(0.5, 0.0);
        for (k, m) in seq.iter().enumerate() {
            let at = (5 + 3 * k + 1) * BLOCK_FRAMES; // the block after the switch block
            let (wl, wr) = want(*m);
            for i in at..at + 2 * BLOCK_FRAMES {
                assert!((l[i] - wl).abs() < 1e-6 && (rr[i] - wr).abs() < 1e-6, "{m:?} at {i}: {} {}", l[i], rr[i]);
            }
            // and the switch block itself moves (it really is a fade, not a step at its end)
            let mid = at - BLOCK_FRAMES / 2;
            let (pl, pr) = want(if k == 0 { Stereo } else { seq[k - 1] });
            if (pl, pr) != (wl, wr) {
                assert!((l[mid] - (pl + wl) / 2.0).abs() < 0.01 && (rr[mid] - (pr + wr) / 2.0).abs() < 0.01, "{m:?} mid-fade {} {}", l[mid], rr[mid]);
            }
        }
    }

    /// xorshift64*
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn f(&mut self) -> f32 { (self.next() >> 40) as f32 / (1u64 << 24) as f32 }
        fn below(&mut self, n: usize) -> usize { (self.next() % n as u64) as usize }
    }

    /// The boost stage on its own: exact gain once landed, a dB-linear 20 ms ramp that lands
    /// exactly, back to 0 dB = untouched again.
    #[test]
    fn capture_boost_math_is_exact() {
        let mut ch = Channel::new(ChannelId(1), Arc::new(ChannelShared::default()));
        let x: Vec<f32> = (0..BLOCK_FRAMES).map(|i| 1e-4 * ((i as f32) * 0.37).sin()).collect();
        let g = db_to_gain(40.0);
        ch.boost = g;
        let mut gains = Vec::new();
        for _ in 0..3 {
            ch.left.copy_from_slice(&x);
            ch.right.copy_from_slice(&x);
            ch.apply_boost();
            gains.push(ch.boost_cur);
        }
        assert_eq!(ch.boost_cur.to_bits(), g.to_bits(), "lands exactly on the target");
        assert_eq!(ch.boost_left, 0);
        assert!(gains[0] > 1.0 && gains[0] < g && gains[1] == g, "two blocks of ramp: {gains:?}");
        for i in 0..BLOCK_FRAMES {
            assert_eq!(ch.left[i].to_bits(), (x[i] * g).to_bits(), "steady boost exact at {i}");
            assert_eq!(ch.right[i].to_bits(), (x[i] * g).to_bits());
        }
        // the ramp: constant per-sample ratio (dB-linear), BOOST_RAMP_FRAMES long, no overshoot
        let mut c = Channel::new(ChannelId(3), Arc::new(ChannelShared::default()));
        c.boost = g;
        let mut seen = Vec::new();
        for _ in 0..3 {
            c.left.fill(1e-4);
            c.right.fill(1e-4);
            c.apply_boost();
            seen.extend(c.left.iter().map(|v| v / 1e-4));
        }
        let k = seen[1] / seen[0];
        for i in 1..BOOST_RAMP_FRAMES as usize - 1 {
            assert!(seen[i] >= seen[i - 1] && seen[i] <= g * 1.0001, "monotonic, no overshoot at {i}");
            assert!((seen[i] / seen[i - 1] / k - 1.0).abs() < 1e-3, "dB-linear at {i}");
        }
        assert!((seen[BOOST_RAMP_FRAMES as usize - 1] - g).abs() < 1e-3 && seen[BOOST_RAMP_FRAMES as usize..].iter().all(|v| (v - g).abs() < 1e-3));
        // back to 0 dB: lands on exactly 1.0, then the stage is a no-op (bit-identical)
        c.boost = 1.0;
        for _ in 0..2 { c.left.fill(1e-4); c.right.fill(1e-4); c.apply_boost(); }
        assert_eq!(c.boost_cur, 1.0);
        c.left.copy_from_slice(&x);
        c.right.copy_from_slice(&x);
        c.apply_boost();
        assert!(c.left.iter().zip(&x).all(|(a, b)| a.to_bits() == b.to_bits()));
        assert!(!c.shared.boost_guard.load(Ordering::Relaxed), "a quiet input never trips the guard");
    }

    /// The guard: an app compensated by +60 dB whose Windows volume is restored behind our back.
    /// At most one block above 0 dBFS gets through, the boost is back at 0 dB, the flag latches
    /// once; the ramp up itself never trips it.
    #[test]
    fn boost_guard_trips_on_a_sudden_loud_input() {
        let mut r = rig();
        let jump = 20 * BLOCK_FRAMES as u64 + 200; // mid-block
        let s = sine(1000.0, 1.0);
        let mut f = fed(&mut r, 1, Box::new(move |n| { let a = if n < jump { 0.0005 } else { 0.5 }; (a * s(n), a * s(n)) }));
        r.cmd(Command::SetCaptureBoost(f.id, db_to_gain(60.0)));
        let mut hot = Vec::new();
        let mut trips = 0;
        for blk in 0..40 {
            step(&mut r, &mut [&mut f]);
            let m = f.sh.meters.read();
            let pk = m.peak_pre[0].max(m.peak_pre[1]);
            if pk > 1.0 { hot.push(blk); }
            if f.sh.boost_guard.swap(false, Ordering::Relaxed) { trips += 1; assert!(blk >= 20, "tripped early at block {blk}"); }
            if (5..20).contains(&blk) { assert!((pk - 0.5).abs() < 0.01, "compensated level at block {blk}: {pk}"); }
            if blk >= 22 { assert!((pk - 0.5).abs() < 0.01, "plain level after the trip at block {blk}: {pk}"); }
        }
        assert_eq!(trips, 1, "latched once");
        assert!(hot.len() <= 1, "blocks above 0 dBFS: {hot:?}");
        assert_eq!(r.st.channels[0].boost_cur, 1.0);
        assert_eq!(r.st.channels[0].boost, 1.0);
    }

    /// Property: Stereo is untouched. Two engines on the same stereo inputs (L != R); one gets
    /// random mode changes (several per tick at times) and then returns to Stereo. STREAM is bit
    /// identical before the first change and from the block after the return on; in between the
    /// modes really changed it.
    #[test]
    fn toggling_modes_and_back_to_stereo_is_bit_identical() {
        for seed in 0..6u64 {
            let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ (seed * 0x1000_0001));
            let (mut a, mut b) = (rig(), rig());
            let n_ch = 1 + rng.below(4);
            let mut fa = Vec::new();
            let mut fb = Vec::new();
            for i in 0..n_ch {
                let (f1, f2) = (100.0 + 3000.0 * rng.f() as f64, 100.0 + 3000.0 * rng.f() as f64);
                let (a1, a2) = (0.4 * rng.f(), 0.4 * rng.f());
                let (gain, pan) = (2.0 * rng.f(), 2.0 * rng.f() - 1.0);
                let wave = move || -> Wave { let (s1, s2) = (sine(f1, a1), sine(f2, a2)); Box::new(move |n| (s1(n), s2(n) + 0.2 * s1(n))) };
                for (r, v) in [(&mut a, &mut fa), (&mut b, &mut fb)] {
                    let f = fed(r, i as u32 + 1, wave());
                    r.cmd(Command::SetGain(f.id, gain));
                    r.cmd(Command::SetPan(f.id, pan));
                    if i == 1 { r.cmd(Command::SetDuck(f.id, false)); }
                    v.push(f);
                }
            }
            let (first, back) = (10 + rng.below(20), 60 + rng.below(30));
            let mut differed = false;
            for blk in 0..back + 40 {
                if blk >= first && blk < back && rng.f() < 0.3 {
                    for _ in 0..1 + rng.below(3) {
                        let ch = fb[rng.below(n_ch)].id;
                        if rng.f() < 0.7 {
                            b.cmd(Command::SetInputMode(ch, [Stereo, MonoSum, Left, Right][rng.below(4)]));
                        } else {
                            // capture boost (sometimes enough to trip the guard)
                            b.cmd(Command::SetCaptureBoost(ch, db_to_gain(20.0 * rng.f())));
                        }
                    }
                }
                if blk == back {
                    for f in &fb {
                        b.cmd(Command::SetInputMode(f.id, Stereo));
                        b.cmd(Command::SetCaptureBoost(f.id, 1.0));
                    }
                }
                let oa = step(&mut a, &mut fa.iter_mut().collect::<Vec<_>>());
                let ob = step(&mut b, &mut fb.iter_mut().collect::<Vec<_>>());
                let same = (0..BLOCK_FRAMES).all(|i| oa[0][i].to_bits() == ob[0][i].to_bits() && oa[1][i].to_bits() == ob[1][i].to_bits())
                    && a.st.interleaved.iter().zip(&b.st.interleaved).all(|(x, y)| x.to_bits() == y.to_bits());
                // (the boost ramp back to 0 dB takes two blocks)
                if blk < first || blk > back + 1 {
                    assert!(same, "seed {seed} block {blk} (first change {first}, back to stereo {back}) differs");
                } else if !same {
                    differed = true;
                }
            }
            assert!(differed, "seed {seed}: the modes never changed anything");
        }
    }

    /// Mono and the pan law: with L == R, every mono mode at centre is bit-identical to Stereo
    /// (centre unchanged); off centre a mono strip is panned by [pan_gains] (near side 0 dB).
    #[test]
    fn mono_strip_pans_with_the_existing_law() {
        let w = || -> Wave { let s = sine(440.0, 0.3); Box::new(move |n| (s(n), s(n))) };
        for mode in [MonoSum, Left, Right] {
            let (mut a, mut b) = (rig(), rig());
            let mut fa = fed(&mut a, 1, w());
            let mut fb = fed(&mut b, 1, w());
            b.cmd(Command::SetInputMode(fb.id, mode));
            for blk in 0..30 {
                let oa = step(&mut a, &mut [&mut fa]);
                let ob = step(&mut b, &mut [&mut fb]);
                for i in 0..BLOCK_FRAMES {
                    assert!(oa[0][i].to_bits() == ob[0][i].to_bits() && oa[1][i].to_bits() == ob[1][i].to_bits(), "{mode:?} block {blk} [{i}]");
                }
            }
        }
        for pan in [-1.0f32, -0.5, 0.3, 1.0] {
            let mut r = rig();
            let mut f = fed(&mut r, 1, Box::new(|_| (0.4, 0.2)));
            r.cmd(Command::SetInputMode(f.id, MonoSum));
            r.cmd(Command::SetPan(f.id, pan));
            for _ in 0..5 { step(&mut r, &mut [&mut f]); }
            let [l, rr, _, _] = step(&mut r, &mut [&mut f]);
            let (gl, gr) = pan_gains(pan);
            assert!((l[100] - 0.3 * gl).abs() < 1e-6 && (rr[100] - 0.3 * gr).abs() < 1e-6, "pan {pan}: {} {}", l[100], rr[100]);
            assert!(gl.max(gr) == 1.0, "near side at 0 dB");
        }
        let (cl, cr) = pan_gains(0.0);
        assert!(cl == cr && (cl - 1.0).abs() < 1e-6, "centre: both sides 0 dB (to 1 ulp): {cl} {cr}");
    }

    /// The pure detector on synthetic signals.
    #[test]
    fn mono_hint_detects_mono_inputs() {
        let n = 48_000;
        let s = |f: f64, a: f32| (0..n).map(|i| sig(f, a, i as u64)).collect::<Vec<f32>>();
        let noise = |a: f32, seed: u64| { let mut g = Rng(seed); (0..n).map(|_| a * (2.0 * g.f() - 1.0)).collect::<Vec<f32>>() };
        let zero = vec![0.0f32; n];
        let voice = s(220.0, 0.3);
        let hint = |l: &[f32], r: &[f32]| mono_hint(&InputStats::measure(l, r));
        assert_eq!(hint(&voice, &zero), Some(Left), "input 2 silent");
        assert_eq!(hint(&zero, &voice), Some(Right), "input 1 silent");
        assert_eq!(hint(&voice, &noise(0.0003, 7)), Some(Left), "input 2 at -70 dBFS noise counts as silent");
        assert_eq!(hint(&voice, &voice), Some(MonoSum), "same signal both sides");
        let quieter: Vec<f32> = voice.iter().map(|v| v * 0.97).collect(); // -0.26 dB
        assert_eq!(hint(&voice, &quieter), Some(MonoSum), "within 0.5 dB");
        // the main case: one signal on both inputs through two converters (own noise floors at
        // -60 dBFS, a 0.2 dB gain mismatch)
        let a: Vec<f32> = voice.iter().zip(noise(0.001, 11)).map(|(v, x)| v + x).collect();
        let b: Vec<f32> = voice.iter().zip(noise(0.001, 12)).map(|(v, x)| v * 0.977 + x).collect();
        assert_eq!(hint(&a, &b), Some(MonoSum), "near-identical L/R");
        let quiet: Vec<f32> = voice.iter().map(|v| v * 0.05).collect(); // a quiet mic, -36 dBFS peaks
        assert_eq!(hint(&quiet, &quiet), Some(MonoSum), "quiet but identical");
        let much: Vec<f32> = voice.iter().map(|v| v * 0.8).collect(); // -1.9 dB
        assert_eq!(hint(&voice, &much), None, "level differs: stereo");
        let n1 = noise(0.3, 1);
        assert_eq!(hint(&n1, &noise(0.3, 2)), None, "uncorrelated, same level: stereo");
        let mix: Vec<f32> = voice.iter().zip(noise(0.1, 3)).map(|(v, x)| v + x).collect();
        assert_eq!(hint(&voice, &mix), None, "correlated but not the same: stereo");
        assert_eq!(hint(&s(220.0, 0.3), &s(330.0, 0.3)), None, "two sources");
        assert_eq!(hint(&zero, &zero), None, "silence says nothing");
        assert!(!InputStats::measure(&zero, &noise(0.002, 4)).has_signal(), "-54 dBFS noise: no signal");
        assert_eq!(hint(&voice, &noise(0.003, 5)), None, "input 2 at -50 dBFS is not silent");
    }

    /// The hint through a strip: measured on the raw input (before the mode), only while asked
    /// for, kept through silent windows, reset by a new input.
    #[test]
    fn mono_hint_through_the_strip() {
        let measure = |w: Wave, mode: InputMode| -> Option<InputMode> {
            let mut r = rig();
            let mut f = fed(&mut r, 1, w);
            r.cmd(Command::SetInputMode(f.id, mode));
            assert_eq!(f.sh.mono_hint(), None);
            for _ in 0..HINT_WINDOW_BLOCKS + 2 { step(&mut r, &mut [&mut f]); }
            f.sh.mono_hint()
        };
        let v = || sine(220.0, 0.3);
        assert_eq!(measure({ let s = v(); Box::new(move |n| (s(n), 0.0)) }, Stereo), Some(Left));
        assert_eq!(measure({ let s = v(); Box::new(move |n| (0.0, s(n))) }, Stereo), Some(Right));
        assert_eq!(measure({ let s = v(); Box::new(move |n| (s(n), s(n))) }, Stereo), Some(MonoSum));
        assert_eq!(measure({ let (s, t) = (v(), sine(330.0, 0.2)); Box::new(move |n| (s(n), t(n))) }, Stereo), None);
        // the raw input, not what the mode makes of it
        assert_eq!(measure({ let s = v(); Box::new(move |n| (s(n), 0.0)) }, MonoSum), Some(Left));

        // nothing is measured while nobody asks
        let mut r = rig();
        let gate = Arc::new(AtomicBool::new(true));
        let g2 = gate.clone();
        let s = v();
        let mut f = fed(&mut r, 1, Box::new(move |n| if g2.load(Ordering::Relaxed) { (s(n), 0.0) } else { (0.0, 0.0) }));
        for _ in 0..300 { step(&mut r, &mut [&mut f]); }
        assert_eq!(r.st.channels[0].hint.blocks, 0, "not asked: no accumulation");
        assert_eq!(f.sh.hint.load(Ordering::Relaxed), 0);
        assert_eq!(f.sh.mono_hint(), None, "asks now");
        for _ in 0..HINT_WINDOW_BLOCKS { step(&mut r, &mut [&mut f]); }
        assert_eq!(f.sh.mono_hint(), Some(Left));
        // a silent window doesn't overwrite the verdict
        gate.store(false, Ordering::Relaxed);
        for _ in 0..3 * HINT_WINDOW_BLOCKS { f.sh.mono_hint(); step(&mut r, &mut [&mut f]); }
        assert_eq!(f.sh.mono_hint(), Some(Left), "kept through silence");
        // one window after the last ask, measuring stops
        for _ in 0..2 * HINT_WINDOW_BLOCKS { step(&mut r, &mut [&mut f]); }
        assert_eq!(r.st.channels[0].hint.blocks, 0);
        // a new input starts over
        assert!(matches!(r.st.apply(Command::SetInput(f.id, None)), Some(Garbage::Input(_))));
        assert_eq!(f.sh.mono_hint(), None, "reset by a new input");
    }
}

#[cfg(test)]
mod loudness_wiring_tests {
    //! The STREAM loudness master / meter and Voice Clean, driven through EngineState (apply +
    //! process, no thread) like the routing and bus tests. Allocation: see
    //! bus_tests::process_does_not_allocate (loudness and Voice Clean active there).
    use super::routing_tests::*;
    use super::*;
    use crate::denoise::{p as dnp, VoiceClean, DENOISE_METERS, DENOISE_PARAMS};
    use crate::loudness::{m as lm, p as lp, LIM_LATENCY};
    use crate::truepeak::{to_dbtp, StereoTruePeak};

    /// The rig with its loudness modules rebuilt on banks the test can see.
    fn loud_rig() -> (Rig, Arc<ParamBank>, Arc<MeterBank>) {
        let mut r = rig();
        let p = ParamBank::new(&LOUDNESS_PARAMS);
        let mb = MeterBank::new(&LOUDNESS_METERS);
        r.st.loudness = Box::new(LoudnessMaster::new(p.clone(), Some(mb.clone())));
        r.st.loud_meter = Some(Box::new(LoudnessMeter::new(Some(mb.clone()))));
        (r, p, mb)
    }

    fn near(got: f64, want: f64, tol: f64, what: &str) {
        assert!((got - want).abs() <= tol, "{what}: {got:.3}, want {want:.3} +- {tol}");
    }

    fn stream_latency(r: &Rig) -> u32 { r.shared.bus_latency[0].load(Ordering::Relaxed) }

    /// Five channels of band-limited tones (997 Hz .. 17 kHz), panned apart (L != R); their peaks
    /// sum to about +10.6 dBFS: far into the soft clip without a limiter.
    fn hot_mix(r: &mut Rig) {
        let tones = [(997.0, 0.9, 0.0), (3001.0, 0.8, -0.5), (7013.0, 0.7, 0.6), (12007.0, 0.6, -0.2), (17011.0, 0.4, 0.3)];
        for (i, (f, a, pan)) in tones.into_iter().enumerate() {
            let id = r.tone(i as u32 + 1, f, a, 1.0);
            r.cmd(Command::SetPan(id, pan));
        }
    }

    /// True peak (dBTP, BS.1770 4x, crate::truepeak) of samples `from..` (the detector sees
    /// everything before too, so a measurement window's start is not a step from silence).
    fn true_peak_dbtp(l: &[f32], r: &[f32], from: usize) -> f32 {
        let mut tp = StereoTruePeak::new();
        let mut m = 0.0f32;
        for i in 0..l.len() {
            let v = tp.push(l[i], r[i]);
            if i >= from { m = m.max(v); }
        }
        to_dbtp(m)
    }

    /// Limiter engaged through the engine: STREAM's true peak stays under the ceiling on a hot
    /// multi-channel mix, the soft clip never engages, and STREAM latency reads 96.
    /// Negative control: the same mix without the limiter clips.
    #[test]
    fn loudness_limiter_holds_true_peak_ceiling_through_engine() {
        let (mut r, _, _) = loud_rig();
        hot_mix(&mut r);
        let (l, rr) = r.run(100);
        assert!(r.shared.clipped_samples.load(Ordering::Relaxed) > 1000, "negative control: the hot mix clips");
        assert!(peak(&l).max(peak(&rr)) > 0.95);

        for ceiling in [-1.0f32, -3.0, -6.0] {
            let (mut r, p, mb) = loud_rig();
            hot_mix(&mut r);
            p.set(lp::LIM_CEILING, ceiling);
            p.set(lp::LIM_ON, 1.0);
            // block 0: the channels fade in and the limiter engages (5 ms out, switch, 5 ms in)
            let (mut l, mut rr) = r.run(2);
            assert!(!r.st.loudness.is_switching() && r.st.loudness.engaged() == (false, true));
            let c0 = r.shared.clipped_samples.load(Ordering::Relaxed);
            let (l2, r2) = r.run(500);
            l.extend_from_slice(&l2);
            rr.extend_from_slice(&r2);
            assert_eq!(r.shared.clipped_samples.load(Ordering::Relaxed), c0, "ceiling {ceiling}: soft clip engaged");
            let tp = true_peak_dbtp(&l, &rr, 2 * BLOCK_FRAMES);
            assert!(tp <= ceiling, "ceiling {ceiling} dBTP: STREAM true peak {tp:.3} dBTP");
            assert!(tp > ceiling - 1.0, "ceiling {ceiling}: limited, not attenuated ({tp:.3} dBTP)");
            assert!(mb.load(lm::GR_LIM) > 5.0, "gr:lim {}", mb.load(lm::GR_LIM));
            assert_eq!(stream_latency(&r), LIM_LATENCY as u32);
        }
    }

    /// The meter, through the engine (post clip), reads a -23 LUFS 1 kHz stereo sine (EBU Tech 3341
    /// case 1: -23 dBFS peak in both channels; BS.1770: a 0 dBFS 1 kHz sine reads -3.01 LUFS in
    /// ONE channel, so about 0.0 LUFS in two) within 0.1 LU; libebur128 on the captured STREAM
    /// output agrees within 0.05 LU.
    #[test]
    fn loudness_meter_reads_minus23_lufs_through_engine() {
        let (mut r, _, mb) = loud_rig();
        let a = 10f64.powf(-23.0 / 20.0) as f32;
        r.tone(1, 1000.0, a, 1.0);
        let (l, rr) = r.run(1000);
        let m = r.st.loud_meter.as_mut().unwrap();
        m.refresh();
        near(m.integrated() as f64, -23.0, 0.1, "I");
        near(m.momentary() as f64, -23.0, 0.1, "M");
        near(m.short_term() as f64, -23.0, 0.1, "S");
        near(m.true_peak_max_dbtp() as f64, -23.0, 0.2, "true-peak max");
        near(mb.load(lm::LUFS_I) as f64, -23.0, 0.1, "lufs:i");
        near(mb.load(lm::LUFS_M) as f64, -23.0, 0.1, "lufs:m");
        near(mb.load(lm::LUFS_S) as f64, -23.0, 0.1, "lufs:s");
        assert_eq!(mb.load(lm::LED_RUNNING), 1.0);
        assert_eq!(mb.load(lm::GR_LIM), 0.0);
        let mut e = ebur128::EbuR128::new(2, SAMPLE_RATE, ebur128::Mode::I).unwrap();
        e.add_frames_planar_f32(&[&l, &rr]).unwrap();
        let ei = e.loudness_global().unwrap();
        near(ei, -23.0, 0.1, "libebur128 I");
        near(m.integrated() as f64, ei, 0.05, "meter vs libebur128");
    }

    /// STREAM latency: 0 by default and with the auto-ride alone, LIM_LATENCY (96) within the
    /// block the limiter engages in, 0 again after it disengages. The other buses report 0.
    #[test]
    fn loudness_bus_latency_follows_limiter() {
        let (mut r, p, _) = loud_rig();
        r.tone(1, 997.0, 0.3, 1.0);
        r.shared.bus_latency[0].store(12345, Ordering::Relaxed);
        r.run(1);
        assert_eq!(stream_latency(&r), 0, "republished every block");
        p.set(lp::RIDE_ON, 1.0);
        r.run(3);
        assert_eq!(stream_latency(&r), 0, "the ride adds no latency");
        p.set(lp::LIM_ON, 1.0);
        r.run(1);
        assert_eq!(stream_latency(&r), 96);
        assert_eq!(LIM_LATENCY, 96);
        r.run(10);
        assert_eq!(stream_latency(&r), 96);
        p.set(lp::LIM_ON, 0.0);
        r.run(1);
        assert_eq!(stream_latency(&r), 0);
        assert!(r.shared.bus_latency[1..].iter().all(|l| l.load(Ordering::Relaxed) == 0), "other buses: 0");
    }

    /// Pure delay that reports it (the time reference for Voice Clean's 480 samples).
    struct Delay { l: Vec<f32>, r: Vec<f32>, w: usize, lat: usize }
    impl Delay {
        fn new(lat: usize) -> Self { Self { l: vec![0.0; lat + 1], r: vec![0.0; lat + 1], w: 0, lat } }
    }
    impl AudioEffect for Delay {
        fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
            let m = self.lat + 1;
            for (a, b) in l.iter_mut().zip(r.iter_mut()) {
                self.l[self.w] = *a;
                self.r[self.w] = *b;
                let rd = (self.w + m - self.lat) % m;
                *a = self.l[rd];
                *b = self.r[rd];
                self.w = (self.w + 1) % m;
            }
        }
        fn latency_samples(&self) -> u32 { self.lat as u32 }
    }

    /// A 1050 Hz tone (10.5 cycles per 480 samples: a 10 ms slip inverts it) into `fx`.
    fn vc_chain(fx: Option<Box<dyn AudioEffect>>) -> (Rig, ChannelId, Arc<ChannelShared>) {
        let mut r = rig();
        let id = ChannelId(1);
        let sh = Arc::new(ChannelShared::default());
        r.cmd(Command::AddChannel(Box::new(Channel::new(id, sh.clone()))));
        r.cmd(Command::InsertEffect(id, 0, Box::new(Gen { f: 1050.0, a: 0.5, n: 0 })));
        if let Some(fx) = fx { r.cmd(Command::InsertEffect(id, 1, fx)); }
        (r, id, sh)
    }

    fn voice_clean(enable: bool) -> Box<VoiceClean> {
        let p = ParamBank::new(&DENOISE_PARAMS);
        p.set(dnp::ENABLE, if enable { 1.0 } else { 0.0 });
        Box::new(VoiceClean::new(p, MeterBank::new(&DENOISE_METERS)))
    }

    /// Runs 30 blocks, bypass on for 40, off for 50; checks the published channel latency every block.
    fn vc_toggle_run(r: &mut Rig, id: ChannelId, sh: &ChannelShared) -> Vec<f32> {
        let mut out = Vec::new();
        for k in 0..120 {
            if k == 30 { r.cmd(Command::SetEffectBypass(id, 1, true)); }
            if k == 70 { r.cmd(Command::SetEffectBypass(id, 1, false)); }
            out.extend(r.run(1).0);
            assert_eq!(sh.latency.load(Ordering::Relaxed), 480, "block {k}: channel latency");
        }
        out
    }

    /// Voice Clean as a channel insert: bypass (the engine's delay-line bypass) keeps the 480-sample
    /// latency, so the channel doesn't move in time. With ENABLE off Voice Clean is exactly the
    /// 480-delayed dry signal, so running, bypassed and re-engaged all equal a pure 480-sample
    /// delay (crossfades within float rounding); with ENABLE on, the steady bypassed stretch is
    /// still exactly that delay. Negative control: the un-delayed tone differs.
    #[test]
    fn voice_clean_bypass_keeps_latency_through_engine() {
        let (mut a, _, _) = vc_chain(Some(Box::new(Delay::new(480))));
        let reference = a.run(120).0;
        let (mut d, _, _) = vc_chain(None);
        let undelayed = d.run(120).0;
        let b = BLOCK_FRAMES;

        // ENABLE off (it starts on and fades off over 20 ms: compare from block 3)
        let (mut r, id, sh) = vc_chain(Some(voice_clean(false)));
        let out = vc_toggle_run(&mut r, id, &sh);
        for i in 3 * b..out.len() {
            assert!((out[i] - reference[i]).abs() <= 1e-6, "ENABLE off: sample {i}: {} vs {}", out[i], reference[i]);
        }
        for (lo, hi) in [(3, 30), (32, 70), (73, 120)] {
            for i in lo * b..hi * b {
                assert!(out[i] == reference[i], "ENABLE off, steady blocks {lo}..{hi}: sample {i}: {} vs {}", out[i], reference[i]);
            }
        }

        // ENABLE on: the steady bypassed stretch is the 480-delayed dry signal
        let (mut r, id, sh) = vc_chain(Some(voice_clean(true)));
        let out = vc_toggle_run(&mut r, id, &sh);
        for i in 32 * b..70 * b {
            assert!(out[i] == reference[i], "ENABLE on, bypassed: sample {i}: {} vs {}", out[i], reference[i]);
        }
        let slip = (32 * b..70 * b).map(|i| (out[i] - undelayed[i]).abs()).fold(0.0f32, f32::max);
        assert!(slip > 0.9, "negative control: bypassed == un-delayed ({slip})");
        assert!(r.st.channels[0].inserts[1].mix == 1.0 && !r.st.channels[0].inserts[1].bypass);
    }
}
