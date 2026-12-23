//! Offline rendering: the engine driven synchronously, block by block, from in-memory sources.
//!
//! [Renderer] owns an `EngineState` (the same state the live engine thread owns) and calls its
//! `process` directly: no timer thread, no MMCSS, no command queue, no input or output rings.
//! Tracks are [BufferSource]s that feed each strip at the very top (where a ring would deliver),
//! so the adaptive-rate reader, drift trimming, rebuffering and the edge fades of the live input
//! stage never run. Everything after that point (capture boost, input mode, inserts, fader / pan /
//! mute / solo, routing, ducker, master, loudness master, soft clip) is the live code, unchanged.
//! Nothing reads a clock, spawns a thread or draws a random number, so a render is a pure
//! function of its sources and commands: the same inputs give bit-identical output on the same
//! build and platform.
//!
//! # Default processing state
//!
//! A fresh [Renderer] has the live engine's defaults:
//! - Tracks: 0 dB, centre pan (unity on both sides, see [pan_gains]), unmuted, Stereo input mode,
//!   no inserts, routed to the bed (duck on, not a mic).
//! - Ducker: present but inert. It only acts on a key from mic channels, and there are none
//!   unless a caller sends [Command::SetMic]. With a silent key the bed passes bit-exactly.
//! - Master (STREAM) gain 1.0, unmuted: no multiply at all.
//! - Loudness master (auto-ride and true-peak limiter): **off**, so the buffer is not touched.
//! - Soft clip: **always on** (it is part of `process`). Exactly linear for |x| <= [SOFT_CLIP_KNEE]
//!   (0.9, about -0.92 dBFS), so it only shapes samples that would otherwise reach full scale.
//!   [Renderer::clipped_samples] counts the samples it touched.
//! - The live EBU loudness meter and UI peak/RMS meters are off (nothing reads them offline).
//! - The non-Stream buses are inactive and outputs are not used; the render is the STREAM mix.
//!   A return bus ([Command::SetBusReturn]) is part of it.
//!
//! With those defaults and peaks below the knee the path is linear: a track at gain `g` and pan
//! `p` renders as `x * (g * pan_gains(p))`, and several tracks render as the f32 sum of those in
//! track order, bit-exact. The pan gains are computed with the platform's f32 `sin` / `cos`, so
//! they can miss their documented exact values by an ulp: on the reference platform (Windows
//! x86-64) the centre gain is 0.99999994 per side (-5e-7 dB, so even a 0 dB, centred track is not
//! bit-identical to its source), and hard right leaves L at -6.2e-8 (about -144 dB, inverted)
//! rather than exact silence. Hard left gives R exactly 0.
//!
//! # Start of a render
//!
//! Commands applied before the first block take effect from sample 0: at the first block the
//! renderer snaps every ramp the live engine would run (fader / pan / mute fade-in from silence,
//! routing, input mode, capture boost, master) to its target. The live engine fades a new strip
//! in over its first block on purpose (no click on a running stream); an offline render starts
//! from silence anyway and must be sample-exact.
//!
//! # Scheduled commands: sample-accurate automation (spec §6.2)
//!
//! [Renderer::schedule] queues a command at an output frame. The engine's `process` takes a
//! frame count (the live engine always passes [BLOCK_FRAMES]); the render loop takes
//! `n = min(frames to the next BLOCK_FRAMES grid line, frames to the next due command, frames
//! left)`, processes `n` frames, applies every command due at the new position, and repeats. So
//! a block ends exactly where a command lands, and without commands the blocks are exactly the
//! unsplit 480-frame grid: a command splits only the block it falls in, and the block plan is a
//! function of the command list alone (deterministic).
//!
//! After applying due commands the renderer snaps the per-block ramps as at the start, so a
//! scheduled `SetGain` / `SetPan` / `SetMute` / `SetSolo`, routing (`SetMic` / `SetDuck`), input
//! mode, capture boost or master gain / mute is a **step at exactly its frame**: a mute at N is
//! silent from sample N on, and the samples before N are bit-identical to a render without it.
//! Smooth moves are [Command::Glide] / [Command::BusGlide]: per-sample, starting at the frame and
//! landing exactly on the target on their last (`frames`-th) step, independent of block size.
//! The same goes for a return bus's fader, mute and sends, since they are part of the STREAM mix.
//! Ramps the renderer does not snap (another bus's send levels and taps, on / off and listen,
//! insert bypass crossfades, output moves) last one block, i.e. as long as the (possibly split) block;
//! they stay deterministic but depend on where commands fall. [Renderer::apply] between blocks
//! keeps the live engine's behaviour (next block boundary, one-block ramps).
//!
//! What block splitting does to the DSP: everything per sample (gains, glides, pan, the ducker's
//! detector and shelves, the limiter's gain path, the loudness meter, soft clip) gives the same
//! output whatever the split (a test renders through a stateful insert and the keyed ducker with
//! and without splits, bit-identical). The limiter's AUTO-release average advances per
//! [BLOCK_FRAMES] frames, not per call, so it is split-invariant too (tested with the limiter on,
//! bit-identical). Per-block bookkeeping that only feeds meters (RMS smoothing, gain-reduction
//! readouts) and denormal flushing sees the split blocks. An insert's un-bypass pre-roll is
//! counted in frames (its full latency, split or not). Without scheduled commands every block,
//! the last one included, is a whole [BLOCK_FRAMES] block (only the part inside the render is
//! returned).
//!
//! Inserts are told blocks may be split ([AudioEffect::set_variable_blocks], called when the
//! renderer applies `InsertEffect`). **Voice Clean**, which processes 480-sample frames, then
//! runs at a constant 960-sample latency (one frame more than live) and reports it, so the
//! renderer compensates it and a split never moves it: a Voice Clean track renders bit-identical
//! with and without splits (tested).
//!
//! # Latency compensation (spec §6.2)
//!
//! At the first block the renderer sums the delay of each track's insert chain: a running
//! insert's [AudioEffect::latency_samples], and for a bypassed one what its bypass delay line
//! delays (the live engine keeps a bypassed latent insert's timing with a line of up to
//! [MAX_BYPASS_DELAY] samples, so a bypassed insert reporting more counts that much). Let `L` be the
//! largest sum. Every track is pre-delayed by `L - its own sum` (silent lead-in frames in its
//! [BufferSource]), so all tracks reach the fader `L` frames late and in line with each other.
//! The loudness master's true-peak limiter, when on ([Renderer::enable_limiter], engaged from
//! sample 0), adds [crate::loudness::LIM_LATENCY] after the master fader. The renderer processes
//! `frames + L + limiter` frames and drops the first `L + limiter`, so output sample `i` is
//! source sample `i` and nothing at the end is cut: the render is still exactly as long as the
//! longest source (plus the tail). Scheduled commands are applied at engine frame `at + L`, which
//! is where the audio that ends up at output frame `at` passes the faders; commands that act
//! before the inserts (input mode, capture boost, insert bypass) therefore land on output frame
//! `at + that track's own latency`. Latency is fixed at the first block: an insert added or a
//! latency that changes mid-render is not re-compensated (and a command whose `at + L` no longer
//! fits in `usize` once a later insert raised `L` is never applied).
//!
//! A bus's inserts are not compensated, so one that reports a latency is refused
//! ([RenderError::BusLatency]): on a return bus it would come back late. A send taken before a
//! track's own latent insert ([SendTap::Input]) is early by that insert's latency.
//!
//! # Tail
//!
//! [Renderer::set_tail] renders that many frames past the longest source (default 0), for
//! effects that ring on (reverb, delay, limiter release). With latency compensated, a reported
//! latency never needs a tail.
//!
//! # Edits
//!
//! Cuts (spec §6.2) are applied to the sources before any DSP (`tapehand-timeline`), so they
//! arrive here as edited [BufferSource]s, not as commands. Scheduled frames are output (post-edit)
//! frames.

use std::collections::VecDeque;

use super::*;

/// The delay a track's insert chain puts on its audio: each running insert's reported latency,
/// and for a bypassed one what its bypass line delays (the latency up to [MAX_BYPASS_DELAY], or
/// nothing if the line pool ran dry).
fn chain_latency(c: &Channel) -> usize {
    c.inserts.iter().fold(0usize, |a, s| {
        let lat = s.fx.latency_samples() as usize;
        let d = if !s.bypass { lat } else if s.line.is_some() { lat.min(MAX_BYPASS_DELAY) } else { 0 };
        a.saturating_add(d)
    })
}

/// An in-memory track: planar stereo f32 at 48 kHz, played once from the start. A mono track
/// shares its single buffer across both channels (`r: None`), matching the engine's mono contract
/// (centre plays it at 0 dB on both sides) without duplicating memory or cloning across passes.
pub struct BufferSource {
    l: Arc<[f32]>,
    r: Option<Arc<[f32]>>,
    /// Declared frame length (equals `l.len()` unless built with [BufferSource::silent]).
    len: usize,
    pos: usize,
    /// Silent frames played before the first sample (latency compensation; set at the start).
    lead: usize,
}

impl BufferSource {
    /// A stereo source. `left` and `right` must have the same length.
    pub fn stereo(left: Vec<f32>, right: Vec<f32>) -> Result<Self, RenderError> {
        if left.len() != right.len() {
            return Err(RenderError::LengthMismatch { left: left.len(), right: right.len() });
        }
        let len = left.len();
        Ok(Self { l: Arc::from(left), r: Some(Arc::from(right)), len, pos: 0, lead: 0 })
    }

    /// A mono source (played as L == R without duplicating the buffer).
    pub fn mono(x: Vec<f32>) -> Self {
        let len = x.len();
        Self { l: Arc::from(x), r: None, len, pos: 0, lead: 0 }
    }

    /// A silent source of `frames` frames with zero sample storage (preserves render length for
    /// statically muted tracks without allocating or copying audio).
    pub fn silent(frames: usize) -> Self {
        Self { l: Arc::from([]), r: None, len: frames, pos: 0, lead: 0 }
    }

    /// Zero-copy constructor from shared planar buffers (`right: None` for mono).
    pub fn from_planes(left: Arc<[f32]>, right: Option<Arc<[f32]>>) -> Result<Self, RenderError> {
        if let Some(r) = &right {
            if left.len() != r.len() {
                return Err(RenderError::LengthMismatch { left: left.len(), right: r.len() });
            }
        }
        let len = left.len();
        Ok(Self { l: left, r: right, len, pos: 0, lead: 0 })
    }

    /// From interleaved samples with 1 or 2 channels (a partial trailing frame is an error).
    pub fn from_interleaved(samples: &[f32], channels: usize) -> Result<Self, RenderError> {
        match channels {
            1 => Ok(Self::mono(samples.to_vec())),
            2 => {
                if samples.len() % 2 != 0 {
                    return Err(RenderError::LengthMismatch { left: samples.len().div_ceil(2), right: samples.len() / 2 });
                }
                let frames = samples.len() / 2;
                let mut left = Vec::with_capacity(frames);
                let mut right = Vec::with_capacity(frames);
                for f in samples.chunks_exact(2) {
                    left.push(f[0]);
                    right.push(f[1]);
                }
                Self::stereo(left, right)
            }
            n => Err(RenderError::UnsupportedChannels(n)),
        }
    }

    /// Length in frames.
    pub fn frames(&self) -> usize { self.len }

    /// Write the next frames into `l` / `r` (up to their length): first the remaining lead-in
    /// silence, then samples. Returns how many frames were written. Past the end it writes
    /// nothing (the strip zero-fills the rest). No allocation.
    pub(crate) fn read_block(&mut self, l: &mut [f32], r: &mut [f32]) -> usize {
        if self.l.is_empty() { return 0; }
        let want = l.len().min(r.len());
        let z = want.min(self.lead);
        l[..z].fill(0.0);
        r[..z].fill(0.0);
        self.lead -= z;
        let n = (want - z).min(self.l.len().saturating_sub(self.pos));
        l[z..z + n].copy_from_slice(&self.l[self.pos..self.pos + n]);
        let r_src = self.r.as_deref().unwrap_or(&self.l);
        r[z..z + n].copy_from_slice(&r_src[self.pos..self.pos + n]);
        self.pos += n;
        z + n
    }
}

/// Errors from building or driving an offline render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    /// More than [MAX_CHANNELS] tracks.
    TooManyTracks,
    /// The channel id is not a track of this renderer.
    UnknownChannel,
    /// The engine handed the command's payload back (e.g. an insert chain is full).
    Rejected,
    /// Stereo planes of different lengths (or a partial interleaved frame).
    LengthMismatch { left: usize, right: usize },
    /// Only mono and stereo sources are supported.
    UnsupportedChannels(usize),
    /// [Renderer::add_track] after the first block was rendered.
    AlreadyStarted,
    /// [Command::SetInput]: offline tracks are buffer sources and never take a ring input.
    RingInput,
    /// [Renderer::schedule] at a frame the render has already passed.
    InThePast,
    /// [Renderer::schedule] of a command that adds a track or an output.
    NotSchedulable,
    /// [Renderer::schedule] at a frame so large that adding the latency overflows `usize`.
    OutOfRange,
    /// [Renderer::set_output_bus] with an id that names no bus.
    UnknownBus,
    /// [Command::InsertBusEffect] with an effect that reports a latency.
    BusLatency,
}
impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RenderError::TooManyTracks => write!(f, "too many tracks (max {MAX_CHANNELS})"),
            RenderError::UnknownChannel => write!(f, "unknown channel"),
            RenderError::Rejected => write!(f, "the engine rejected the command"),
            RenderError::LengthMismatch { left, right } => write!(f, "left and right lengths differ ({left} vs {right} frames)"),
            RenderError::UnsupportedChannels(n) => write!(f, "{n} channels (only mono and stereo are supported)"),
            RenderError::AlreadyStarted => write!(f, "tracks can only be added before rendering starts"),
            RenderError::RingInput => write!(f, "offline tracks are buffer sources and take no ring input"),
            RenderError::InThePast => write!(f, "the render is already past that frame"),
            RenderError::OutOfRange => write!(f, "the frame is out of range"),
            RenderError::UnknownBus => write!(f, "no such bus (valid ids are below {MAX_BUSES})"),
            RenderError::BusLatency => write!(f, "an insert with latency can't go on a bus (it isn't compensated there)"),
            RenderError::NotSchedulable => write!(f, "tracks and outputs cannot be scheduled (add them before rendering)"),
        }
    }
}
impl std::error::Error for RenderError {}

/// A finished render: planar STREAM output, exactly [Renderer::frames] long.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rendered {
    pub left: Vec<f32>,
    pub right: Vec<f32>,
}
impl Rendered {
    pub fn frames(&self) -> usize { self.left.len() }
    /// L, R, L, R, ...
    pub fn interleaved(&self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.left.len() * 2);
        for (&l, &r) in self.left.iter().zip(&self.right) {
            out.push(l);
            out.push(r);
        }
        out
    }
}

/// Synchronous offline renderer. See the [module docs](self) for the default processing state,
/// scheduling and latency compensation.
///
/// ```
/// use tapehand_engine::offline::{BufferSource, Renderer};
/// let mut r = Renderer::new();
/// let ch = r.add_track(BufferSource::mono(vec![0.25; 1000])).unwrap();
/// r.set_gain_db(ch, -6.0).unwrap();
/// r.schedule(600, tapehand_engine::Command::SetMute(ch, true)).unwrap();
/// let out = r.render();
/// assert_eq!(out.frames(), 1000);
/// assert!(out.left[600..].iter().all(|v| *v == 0.0) && out.left[599] != 0.0);
/// ```
pub struct Renderer {
    st: EngineState,
    shared: EngineShared,
    /// The voice ducker's parameters (the detector polls them once per block).
    ducker_params: Arc<ParamBank>,
    /// Which mix [Renderer::render_block] returns: STREAM (default) or a non-Stream bus.
    out_bus: BusId,
    next_id: u32,
    /// Render (output) length: the longest source plus the tail.
    frames: usize,
    /// Output frames delivered so far.
    pos: usize,
    /// Frames the engine has processed (output frames + the latency trimmed from the head).
    proc_pos: usize,
    started: bool,
    /// Extra frames rendered after the longest source ends (see [Renderer::set_tail]).
    tail: usize,
    /// Fixed at the first block: the longest insert-chain latency over the tracks (every track
    /// is pre-delayed to it), and that plus the loudness master's latency (trimmed from the head).
    min_track_latency: usize,
    track_latency: usize,
    latency: usize,
    /// Scheduled commands: (output frame, command), sorted by frame, ties in scheduling order.
    queue: VecDeque<(usize, Command)>,
}

/// Captured pre-master STREAM audio (after tracks, inserts, ducker and return buses; before
/// master gain / mute / glide, loudness master / limiter and soft clip), plus the fixed track
/// latency and render length from that pass. Replaying it through [PreMaster::render_master]
/// skips all track and bus DSP while remaining bit-identical to a full render.
pub struct PreMaster {
    left: Vec<f32>,
    right: Vec<f32>,
    track_latency: usize,
    frames: usize,
}

impl PreMaster {
    pub fn frames(&self) -> usize { self.frames }
    pub fn track_latency(&self) -> usize { self.track_latency }

    /// Replay the captured pre-master stream through only the STREAM master stage (master gain,
    /// mute, `mix/main/*` automation commands, optional true-peak limiter and soft clip), returning
    /// `(rendered, clipped_samples, total_latency_frames)`.
    pub fn render_master(
        &self,
        master_gain: f32,
        master_mute: bool,
        limiter: Option<f32>,
        master_cmds: Vec<(usize, Command)>,
    ) -> (Rendered, u64, usize) {
        if self.frames == 0 {
            return (Rendered::default(), 0, 0);
        }
        let mut queue: VecDeque<(usize, Command)> = VecDeque::with_capacity(master_cmds.len());
        for (at, cmd) in master_cmds {
            let i = queue.partition_point(|(f, _)| *f <= at);
            queue.insert(i, (at, cmd));
        }
        let mut gain = master_gain.max(0.0);
        let mut mute = master_mute;
        let mut glide = Glide::default();
        let mut loudness = limiter.map(|ceiling| {
            let params = ParamBank::new(&LOUDNESS_PARAMS);
            params.set(loudness::p::LIM_ON, 1.0);
            params.set(loudness::p::LIM_CEILING, ceiling);
            let mut master = LoudnessMaster::new(params, None);
            master.set_offline();
            master
        });
        let latency = self.track_latency.saturating_add(loudness.as_ref().map_or(0, |l| l.latency()));
        let mut cur = if mute { 0.0 } else { gain };
        let mut gate = if mute { 0.0 } else { 1.0 };

        let mut out = Rendered { left: Vec::with_capacity(self.frames), right: Vec::with_capacity(self.frames) };
        let mut blk_l = [0.0f32; BLOCK_FRAMES];
        let mut blk_r = [0.0f32; BLOCK_FRAMES];
        let mut pos = 0usize;
        let mut proc_pos = 0usize;
        let mut clipped = 0u64;

        while pos < self.frames {
            let mut any = false;
            while let Some((at, _)) = queue.front() {
                if at.checked_add(self.track_latency).is_none_or(|due| due > proc_pos) { break; }
                let (_, cmd) = queue.pop_front().expect("front exists");
                match cmd {
                    Command::MasterGain(g) => { gain = g.max(0.0); glide = Glide::default(); }
                    Command::MasterMute(m) => { mute = m; }
                    Command::SetBusGain(BusId::STREAM, g) => {
                        gain = if g.is_finite() { g.max(0.0) } else { 0.0 };
                        glide = Glide::default();
                    }
                    Command::SetBusMute(BusId::STREAM, m) => { mute = m; }
                    Command::BusGlide { bus: BusId::STREAM, target, frames } if target.is_finite() => {
                        let t = target.max(0.0);
                        if frames == 0 {
                            glide = Glide::default();
                            gain = t;
                        } else {
                            glide = Glide::gain(gain, t, frames);
                        }
                    }
                    _ => {}
                }
                any = true;
            }
            if any {
                cur = if mute { 0.0 } else { gain };
                gate = if mute { 0.0 } else { 1.0 };
            }

            let mut n = BLOCK_FRAMES - proc_pos % BLOCK_FRAMES;
            if let Some(due) = queue.front().and_then(|(at, _)| at.checked_add(self.track_latency)) {
                n = n.min(due - proc_pos);
            }
            let avail = self.left.len().saturating_sub(proc_pos).min(n);
            if avail > 0 {
                blk_l[..avail].copy_from_slice(&self.left[proc_pos..proc_pos + avail]);
                blk_r[..avail].copy_from_slice(&self.right[proc_pos..proc_pos + avail]);
            }
            if avail < n {
                blk_l[avail..n].fill(0.0);
                blk_r[avail..n].fill(0.0);
            }

            let mt = if mute { 0.0 } else { gain };
            let gate1 = if mute { 0.0 } else { 1.0 };
            if glide.active() {
                let start = if gate == 1.0 { gain } else { gain * gate };
                let (g, v) = glide_fader(&mut blk_l[..n], &mut blk_r[..n], &mut glide, gate, gate1, cur - start);
                gain = g;
                cur = v;
            } else {
                apply_ramp(&mut blk_l[..n], cur, mt);
                apply_ramp(&mut blk_r[..n], cur, mt);
                cur = mt;
            }
            gate = gate1;

            if let Some(loud) = loudness.as_mut() {
                loud.process(&mut blk_l[..n], &mut blk_r[..n]);
            }
            if blk_l[..n].iter().chain(&blk_r[..n]).any(|&x| !(x.abs() <= SOFT_CLIP_KNEE)) {
                for i in 0..n {
                    let (l, cl) = soft_clip(blk_l[i]);
                    let (r, cr) = soft_clip(blk_r[i]);
                    clipped += cl as u64 + cr as u64;
                    blk_l[i] = l;
                    blk_r[i] = r;
                }
            }

            let first = proc_pos;
            proc_pos += n;
            let skip = latency.saturating_sub(first).min(n);
            let take = (n - skip).min(self.frames - pos);
            if take > 0 {
                pos += take;
                out.left.extend_from_slice(&blk_l[skip..skip + take]);
                out.right.extend_from_slice(&blk_r[skip..skip + take]);
            }
        }
        (out, clipped, latency)
    }
}

impl Default for Renderer {
    fn default() -> Self { Self::new() }
}

/// The channel a command addresses, if any.
fn command_channel(cmd: &Command) -> Option<ChannelId> {
    match cmd {
        Command::RemoveChannel(c) | Command::SetInput(c, _) | Command::SetInputMode(c, _) | Command::SetCaptureBoost(c, _)
        | Command::SetGain(c, _) | Command::SetPan(c, _) | Command::SetMute(c, _) | Command::SetSolo(c, _)
        | Command::SetMic(c, _) | Command::SetDuck(c, _) | Command::InsertEffect(c, ..) | Command::RemoveEffect(c, _)
        | Command::MoveEffect(c, ..) | Command::SetEffectBypass(c, ..) => Some(*c),
        Command::SetSend { ch, .. } | Command::Glide { ch, .. } => Some(*ch),
        _ => None,
    }
}

impl Renderer {
    /// A renderer with no tracks and the live engine's defaults (see the module docs).
    pub fn new() -> Self {
        let ducker_params = ParamBank::new(&DUCKER_PARAMS);
        let ducker = MsDucker::new(ducker_params.clone(), MeterBank::new(&DUCKER_METERS));
        let mut loudness = Box::new(LoudnessMaster::new(ParamBank::new(&LOUDNESS_PARAMS), None));
        loudness.set_offline();
        Self {
            st: EngineState::offline(ducker, loudness),
            shared: EngineShared::default(),
            ducker_params,
            out_bus: BusId::STREAM,
            next_id: 1,
            frames: 0,
            pos: 0,
            proc_pos: 0,
            started: false,
            tail: 0,
            min_track_latency: 0,
            track_latency: 0,
            latency: 0,
            queue: VecDeque::new(),
        }
    }

    /// Add a track playing `src` from sample 0 (0 dB, centre, unmuted). The render is as long as
    /// the longest track; shorter ones are followed by silence. Only before the first block
    /// ([RenderError::AlreadyStarted] afterwards).
    pub fn add_track(&mut self, src: BufferSource) -> Result<ChannelId, RenderError> {
        if self.started { return Err(RenderError::AlreadyStarted); }
        if self.st.channels.len() >= MAX_CHANNELS { return Err(RenderError::TooManyTracks); }
        let id = ChannelId(self.next_id);
        let len = src.frames();
        let mut ch = Box::new(Channel::new_offline(id, Arc::new(ChannelShared::default())));
        ch.buffer = Some(src);
        if self.st.apply(Command::AddChannel(ch)).is_some() { return Err(RenderError::TooManyTracks); }
        self.next_id += 1;
        self.frames = self.frames.max(len + self.tail);
        Ok(id)
    }

    /// Frames rendered after the longest source ends, so effects can ring out (reverb, delay,
    /// release). Default 0: the render ends with the longest source (latency compensation never
    /// cuts anything either way, see the module docs). Only before the first block.
    pub fn set_tail(&mut self, frames: usize) -> Result<(), RenderError> {
        if self.started { return Err(RenderError::AlreadyStarted); }
        self.frames = self.frames - self.tail + frames;
        self.tail = frames;
        Ok(())
    }
    /// See [Renderer::set_tail].
    pub fn tail(&self) -> usize { self.tail }

    /// Ensure latency compensation uses at least `frames` of track insert latency (for statically
    /// muted tracks whose latent inserts were skipped). Only before the first block.
    pub fn min_track_latency(&mut self, frames: usize) -> Result<(), RenderError> {
        if self.started { return Err(RenderError::AlreadyStarted); }
        self.min_track_latency = self.min_track_latency.max(frames);
        Ok(())
    }

    /// Switch the loudness master's true-peak limiter on at `ceiling_dbtp` (clamped to the
    /// parameter's range), engaged from sample 0 with no switch fade. Its latency
    /// ([crate::loudness::LIM_LATENCY]) is compensated like an insert's. Only before the first
    /// block.
    pub fn enable_limiter(&mut self, ceiling_dbtp: f32) -> Result<(), RenderError> {
        if self.started { return Err(RenderError::AlreadyStarted); }
        let params = self.st.loudness.params().clone();
        params.set(loudness::p::LIM_ON, 1.0);
        params.set(loudness::p::LIM_CEILING, ceiling_dbtp);
        // Built in the configured state (no engage fade), so it limits from the first sample.
        let mut master = LoudnessMaster::new(params, None);
        master.set_offline();
        *self.st.loudness = master;
        Ok(())
    }

    /// The voice ducker's parameter bank ([crate::ducker::DUCKER_PARAMS]; set values with
    /// [ParamBank::set] before rendering). The ducker acts once a track is a key
    /// ([Command::SetMic]) and ducks the tracks left on the bed (the default; [Command::SetDuck]
    /// false takes a track off it).
    pub fn ducker_params(&self) -> &Arc<ParamBank> { &self.ducker_params }

    /// Render a non-Stream bus's output instead of STREAM (the master). A bus is its own mix of
    /// the tracks' sends ([Command::SetSend]; turn it on with [Command::SetBusActive]): it has
    /// its fader, mute and soft clip but no loudness master, so only the insert latency is
    /// trimmed from its head. Only before the first block; [RenderError::UnknownBus] for an
    /// invalid id.
    pub fn set_output_bus(&mut self, bus: BusId) -> Result<(), RenderError> {
        if self.started { return Err(RenderError::AlreadyStarted); }
        if !bus.is_valid() { return Err(RenderError::UnknownBus); }
        self.out_bus = bus;
        Ok(())
    }

    /// Apply an engine command at the current position (before the first block: from sample 0;
    /// later: on the next block boundary, with the live engine's one-block ramps). For changes at
    /// an exact sample use [Renderer::schedule].
    ///
    /// The removal commands (`RemoveChannel`, `RemoveEffect`, `RemoveOutput`) hand what they
    /// removed back; that is success and it is dropped here. Any other command that hands its
    /// payload back was rejected (e.g. a full insert chain). `SetInput` is an error: offline
    /// tracks are buffer sources ([RenderError::UnknownChannel] for an unknown id,
    /// [RenderError::RingInput] otherwise). Removing a track recomputes the render length from
    /// the remaining tracks (never below what is already rendered).
    pub fn apply(&mut self, cmd: Command) -> Result<(), RenderError> {
        if let Command::SetInput(ch, _) = &cmd {
            self.check(*ch)?;
            return Err(RenderError::RingInput);
        }
        let mut cmd = cmd;
        // Scheduled commands split blocks: frame-based inserts must keep their latency then.
        if let Command::InsertEffect(_, _, fx) | Command::InsertBusEffect(_, _, fx) = &mut cmd { fx.set_variable_blocks(); }
        if let Command::InsertBusEffect(_, _, fx) = &cmd {
            if fx.latency_samples() > 0 { return Err(RenderError::BusLatency); }
        }
        if let Command::SetEffectBypass(ch, idx, _) = &cmd { self.ensure_bypass_line(*ch, *idx); }
        let removal = matches!(cmd, Command::RemoveChannel(_) | Command::RemoveEffect(..) | Command::RemoveOutput(_));
        let removes_track = matches!(cmd, Command::RemoveChannel(_));
        let res = match self.st.apply(cmd) {
            None => Ok(()),
            Some(_removed) if removal => Ok(()),
            Some(_payload) => Err(RenderError::Rejected),
        };
        if removes_track {
            let longest = self.st.channels.iter().filter_map(|c| c.buffer.as_ref().map(|b| b.frames())).max().unwrap_or(0);
            self.frames = (longest + self.tail).max(self.pos);
        }
        res
    }

    /// Schedule `cmd` at output frame `at`: it takes effect exactly at that sample of the
    /// rendered output. The render splits its blocks there, and the fader / pan / mute / solo,
    /// routing, input-mode, capture-boost and master changes it makes are steps at `at` (the
    /// per-block ramps [Renderer::apply] would run are snapped). For a smooth move schedule a
    /// [Command::Glide] or [Command::BusGlide]: its first step is at `at` and it lands exactly on
    /// its target at `at + frames - 1`. Several commands at one frame apply in scheduling order.
    ///
    /// Frames are output frames: with latency compensation (module docs) the command is applied
    /// where the audio that ends up at output frame `at` passes the fader. Errors:
    /// [RenderError::InThePast] if the renderer is already past `at`, [RenderError::UnknownChannel]
    /// for a channel command naming no track, [RenderError::RingInput] for `SetInput`, and
    /// [RenderError::NotSchedulable] for commands that add things (`AddChannel`: use
    /// [Renderer::add_track]; `AddOutput`), and [RenderError::OutOfRange] if `at` plus the latency
    /// (before the first block: of the inserts so far) overflows `usize`.
    pub fn schedule(&mut self, at: usize, cmd: Command) -> Result<(), RenderError> {
        match &cmd {
            Command::SetInput(ch, _) => {
                self.check(*ch)?;
                return Err(RenderError::RingInput);
            }
            Command::AddChannel(_) | Command::AddOutput(_) => return Err(RenderError::NotSchedulable),
            _ => {}
        }
        if let Some(ch) = command_channel(&cmd) { self.check(ch)?; }
        // Before the first block the latency is not fixed yet: check against the inserts so far.
        let lat = if self.started {
            self.track_latency
        } else {
            self.st.channels.iter().map(|c| chain_latency(c)).max().unwrap_or(0).max(self.min_track_latency)
        };
        let due = at.checked_add(lat).ok_or(RenderError::OutOfRange)?;
        if self.started && due < self.proc_pos { return Err(RenderError::InThePast); }
        let i = self.queue.partition_point(|(f, _)| *f <= at);
        self.queue.insert(i, (at, cmd));
        Ok(())
    }

    fn check(&self, ch: ChannelId) -> Result<(), RenderError> {
        if self.st.channels.iter().any(|c| c.id == ch) { Ok(()) } else { Err(RenderError::UnknownChannel) }
    }

    /// Track fader in dB ([db_to_gain]: -96 dB and below is silence).
    pub fn set_gain_db(&mut self, ch: ChannelId, db: f32) -> Result<(), RenderError> {
        self.check(ch)?;
        self.apply(Command::SetGain(ch, db_to_gain(db)))
    }
    /// Track pan, -1 (left) ..= 1 (right); see [pan_gains].
    pub fn set_pan(&mut self, ch: ChannelId, pan: f32) -> Result<(), RenderError> {
        self.check(ch)?;
        self.apply(Command::SetPan(ch, pan))
    }
    pub fn set_mute(&mut self, ch: ChannelId, mute: bool) -> Result<(), RenderError> {
        self.check(ch)?;
        self.apply(Command::SetMute(ch, mute))
    }

    /// Render length in frames: the longest track plus the tail.
    pub fn frames(&self) -> usize { self.frames }
    /// Frames rendered (delivered) so far.
    pub fn position(&self) -> usize { self.pos }
    /// Latency compensated so far: the longest insert chain plus the loudness master's latency.
    /// Fixed when the first block is rendered (0 before).
    pub fn latency(&self) -> usize { self.latency }
    /// STREAM samples (L and R counted separately) the soft clip has shaped so far.
    pub fn clipped_samples(&self) -> u64 { self.shared.clipped_samples.load(Ordering::Relaxed) }

    /// Snap the ramps the live engine would run on the next block to their targets, so that
    /// state set up before the render applies from sample 0 and scheduled changes land exactly.
    fn settle(&mut self) {
        let st = &mut self.st;
        let solo_gate = st.channels.iter().any(|c| c.solo) && st.solo_mode != SoloMode::Cue;
        for ch in st.channels.iter_mut() {
            let audible = !ch.mute && (!solo_gate || ch.solo);
            let (pl, pr) = pan_gains(ch.pan);
            ch.cur_g = if audible { [ch.gain * pl, ch.gain * pr] } else { [0.0, 0.0] };
            ch.gate = if audible { 1.0 } else { 0.0 };
            ch.snap_route();
            ch.mode_cur = ch.input_mode;
            ch.boost_cur = ch.boost;
            ch.boost_to = ch.boost;
            ch.boost_left = 0;
            for (s, _) in ch.sends.iter_mut().zip(&st.buses).filter(|(_, b)| b.returns) {
                s.cur_tap = s.tap;
                s.g = s.gain;
                s.k = s.target(audible, ch.pan);
            }
        }
        for b in st.buses.iter_mut().filter(|b| b.returns) {
            b.gate = if b.enabled && !b.mute { 1.0 } else { 0.0 };
            b.cur = b.gate * b.gain;
            b.duck_amt = if b.ducked { 1.0 } else { 0.0 };
        }
        st.master_cur = if st.master_mute { 0.0 } else { st.master_gain };
        st.buses[0].gate = if st.master_mute { 0.0 } else { 1.0 };
    }

    /// Allocate a bypass delay line for an offline latent insert only when bypass is actually used.
    fn ensure_bypass_line(&mut self, ch: ChannelId, idx: usize) {
        if let Some(c) = self.st.ch_mut(ch) {
            if let Some(s) = c.inserts.get_mut(idx) {
                if s.line.is_none() && s.fx.latency_samples() > 0 { s.line = Some(BypassLine::new()); }
            }
        }
    }

    /// First block: latency compensation is fixed here (module docs).
    fn start(&mut self) {
        self.started = true;
        // Warm thread-local caches (e.g. Voice Clean's FFT plans) only when such an insert exists
        // or is scheduled, so renders without one don't run a throwaway RNNoise state.
        for ch in &self.st.channels {
            for s in &ch.inserts { s.fx.warm_up(); }
        }
        for b in &self.st.buses {
            for s in &b.inserts { s.fx.warm_up(); }
        }
        for (_, cmd) in &self.queue {
            match cmd {
                Command::InsertEffect(_, _, fx) | Command::InsertBusEffect(_, _, fx) => fx.warm_up(),
                Command::SetMic(_, true) => self.st.ducker_warm = true,
                Command::SetEffectBypass(ch, _, _) => {
                    if let Some(c) = self.st.ch_mut(*ch) {
                        for s in &mut c.inserts {
                            if s.line.is_none() && s.fx.latency_samples() > 0 { s.line = Some(BypassLine::new()); }
                        }
                    }
                }
                _ => {}
            }
        }
        if self.st.channels.iter().any(|c| c.mic || c.key_frac != 0.0) { self.st.ducker_warm = true; }
        self.track_latency = self.st.channels.iter().map(|c| chain_latency(c)).max().unwrap_or(0).max(self.min_track_latency);
        for ch in self.st.channels.iter_mut() {
            let l = chain_latency(ch);
            if let Some(b) = ch.buffer.as_mut() { b.lead = self.track_latency - l; }
        }
        // a non-Stream bus has no loudness master
        self.latency = if self.out_bus == BusId::STREAM { self.track_latency.saturating_add(self.st.loudness.latency()) } else { self.track_latency };
        self.settle();
    }

    /// Apply every scheduled command due at the current engine position. Returns whether any was.
    fn apply_due(&mut self) -> bool {
        let mut any = false;
        while let Some((at, _)) = self.queue.front() {
            // (None: an insert added after scheduling raised the latency past usize: never due)
            if at.checked_add(self.track_latency).is_none_or(|due| due > self.proc_pos) { break; }
            let (_, cmd) = self.queue.pop_front().expect("front exists");
            // Validated when scheduled; a payload handed back (e.g. a full insert chain) is
            // dropped like the live engine's garbage.
            let _ = self.apply(cmd);
            any = true;
        }
        any
    }

    /// Render the next block. Returns the STREAM output (planar, post soft clip) for the frames
    /// of the next block that fall inside the render (at most [BLOCK_FRAMES]: fewer where a
    /// scheduled command splits a block, after the trimmed latency and at the end), or None once
    /// the render is complete.
    pub fn render_block(&mut self) -> Option<(&[f32], &[f32])> {
        if self.pos >= self.frames { return None; }
        if !self.started { self.start(); }
        loop {
            if self.apply_due() { self.settle(); }
            // (a scheduled RemoveChannel can shorten the render)
            if self.pos >= self.frames { return None; }
            // Blocks stay on the BLOCK_FRAMES grid and only split where a command is due. The
            // last block is processed whole too (only what falls inside the render is returned),
            // so frame-based inserts see whole blocks when nothing is scheduled.
            let mut n = BLOCK_FRAMES - self.proc_pos % BLOCK_FRAMES;
            if let Some(due) = self.queue.front().and_then(|(at, _)| at.checked_add(self.track_latency)) {
                n = n.min(due - self.proc_pos);
            }
            self.st.process_frames(&self.shared, n);
            let first = self.proc_pos;
            self.proc_pos += n;
            // the part of this block past the trimmed head and before the end
            let skip = self.latency.saturating_sub(first).min(n);
            let take = (n - skip).min(self.frames - self.pos);
            if take > 0 {
                self.pos += take;
                if self.out_bus != BusId::STREAM {
                    let b = &self.st.buses[self.out_bus.index()];
                    return Some((&b.bed_l[skip..skip + take], &b.bed_r[skip..skip + take]));
                }
                return Some((&self.st.mix_l[skip..skip + take], &self.st.mix_r[skip..skip + take]));
            }
        }
    }

    /// Render from the current position to the end.
    pub fn render(&mut self) -> Rendered {
        let left_frames = self.frames - self.pos;
        let mut out = Rendered { left: Vec::with_capacity(left_frames), right: Vec::with_capacity(left_frames) };
        while let Some((l, r)) = self.render_block() {
            out.left.extend_from_slice(l);
            out.right.extend_from_slice(r);
        }
        out
    }

    /// Render the STREAM mix from the start, streaming output blocks into `on_stream`, while
    /// optionally capturing:
    /// - the pre-master stereo stream (plus `extra_pre_master` trailing frames, e.g. `LIM_LATENCY`,
    ///   so a subsequent limiter pass can replay only the master stage bit-identically), and
    /// - any non-Stream buses' post-soft-clip outputs (`capture_buses`) at their own latency
    ///   (`track_latency`, without the master limiter delay).
    pub fn render_with_captures(
        &mut self,
        capture_pre_master: bool,
        extra_pre_master: usize,
        capture_buses: &[BusId],
        mut on_stream: impl FnMut(&[f32], &[f32]),
    ) -> (Option<PreMaster>, Vec<Rendered>) {
        if self.pos >= self.frames {
            let pre = capture_pre_master.then(|| PreMaster { left: Vec::new(), right: Vec::new(), track_latency: 0, frames: self.frames });
            return (pre, capture_buses.iter().map(|_| Rendered::default()).collect());
        }
        if !self.started { self.start(); }
        let want_pre_end = if capture_pre_master {
            self.track_latency.saturating_add(self.frames).saturating_add(extra_pre_master)
        } else {
            0
        };
        let mut pre_l = if capture_pre_master { Vec::with_capacity(want_pre_end + BLOCK_FRAMES) } else { Vec::new() };
        let mut pre_r = if capture_pre_master { Vec::with_capacity(want_pre_end + BLOCK_FRAMES) } else { Vec::new() };
        let mut bus_outs: Vec<Rendered> = capture_buses
            .iter()
            .map(|_| Rendered { left: Vec::with_capacity(self.frames), right: Vec::with_capacity(self.frames) })
            .collect();
        let mut bus_pos: Vec<usize> = vec![0; capture_buses.len()];

        while self.pos < self.frames
            || (capture_pre_master && self.proc_pos < want_pre_end)
            || bus_pos.iter().any(|&p| p < self.frames)
        {
            if self.apply_due() { self.settle(); }
            if self.pos >= self.frames && (!capture_pre_master || self.proc_pos >= want_pre_end) && bus_pos.iter().all(|&p| p >= self.frames) {
                break;
            }
            let mut n = BLOCK_FRAMES - self.proc_pos % BLOCK_FRAMES;
            if let Some(due) = self.queue.front().and_then(|(at, _)| at.checked_add(self.track_latency)) {
                n = n.min(due - self.proc_pos);
            }
            let (run, any_direct, cue_on, any_cue) = self.st.process_tracks_and_ducker(&self.shared, n);
            self.st.process_return_buses(n, &run, any_direct);
            if capture_pre_master {
                pre_l.extend_from_slice(&self.st.mix_l[..n]);
                pre_r.extend_from_slice(&self.st.mix_r[..n]);
            }
            self.st.process_master_stage(&self.shared, n);
            self.st.process_non_stream_buses_and_outputs(&self.shared, n, &run, any_direct, cue_on, any_cue);

            let first = self.proc_pos;
            self.proc_pos += n;
            if self.pos < self.frames {
                let skip = self.latency.saturating_sub(first).min(n);
                let take = (n - skip).min(self.frames - self.pos);
                if take > 0 {
                    self.pos += take;
                    on_stream(&self.st.mix_l[skip..skip + take], &self.st.mix_r[skip..skip + take]);
                }
            }
            if !capture_buses.is_empty() {
                let bskip = self.track_latency.saturating_sub(first).min(n);
                for ((&bus, out), pos) in capture_buses.iter().zip(bus_outs.iter_mut()).zip(bus_pos.iter_mut()) {
                    if *pos >= self.frames || !bus.is_valid() { continue; }
                    let btake = (n - bskip).min(self.frames - *pos);
                    if btake > 0 {
                        *pos += btake;
                        let b = &self.st.buses[bus.index()];
                        out.left.extend_from_slice(&b.bed_l[bskip..bskip + btake]);
                        out.right.extend_from_slice(&b.bed_r[bskip..bskip + btake]);
                    }
                }
            }
        }
        let pre = capture_pre_master.then(|| PreMaster { left: pre_l, right: pre_r, track_latency: self.track_latency, frames: self.frames });
        (pre, bus_outs)
    }

    /// Render the STREAM mix both without return buses (`dry`) and with them (`wet`) in a single
    /// pass. Requires static master gain/mute and no loudness master (matches `buses::wet_lu`),
    /// producing bit-identical buffers to two separate passes (return buses muted vs unmuted).
    pub fn render_dry_and_wet(&mut self) -> (Rendered, Rendered) {
        if self.pos >= self.frames { return (Rendered::default(), Rendered::default()); }
        if !self.started { self.start(); }
        let left_frames = self.frames - self.pos;
        let mut dry = Rendered { left: Vec::with_capacity(left_frames), right: Vec::with_capacity(left_frames) };
        let mut wet = Rendered { left: Vec::with_capacity(left_frames), right: Vec::with_capacity(left_frames) };
        let mut dry_l = [0.0f32; BLOCK_FRAMES];
        let mut dry_r = [0.0f32; BLOCK_FRAMES];
        while self.pos < self.frames {
            if self.apply_due() { self.settle(); }
            if self.pos >= self.frames { break; }
            let mut n = BLOCK_FRAMES - self.proc_pos % BLOCK_FRAMES;
            if let Some(due) = self.queue.front().and_then(|(at, _)| at.checked_add(self.track_latency)) {
                n = n.min(due - self.proc_pos);
            }
            let (run, any_direct, cue_on, any_cue) = self.st.process_tracks_and_ducker(&self.shared, n);
            dry_l[..n].copy_from_slice(&self.st.mix_l[..n]);
            dry_r[..n].copy_from_slice(&self.st.mix_r[..n]);
            let mt = if self.st.master_mute { 0.0 } else { self.st.master_gain };
            self.st.process_return_buses(n, &run, any_direct);
            self.st.process_master_stage(&self.shared, n);
            self.st.process_non_stream_buses_and_outputs(&self.shared, n, &run, any_direct, cue_on, any_cue);

            let first = self.proc_pos;
            self.proc_pos += n;
            let skip = self.latency.saturating_sub(first).min(n);
            let take = (n - skip).min(self.frames - self.pos);
            if take > 0 {
                self.pos += take;
                wet.left.extend_from_slice(&self.st.mix_l[skip..skip + take]);
                wet.right.extend_from_slice(&self.st.mix_r[skip..skip + take]);
                let dl = &mut dry_l[skip..skip + take];
                let dr = &mut dry_r[skip..skip + take];
                if mt != 1.0 {
                    for v in dl.iter_mut() { *v *= mt; }
                    for v in dr.iter_mut() { *v *= mt; }
                }
                if dl.iter().chain(dr.iter()).any(|&x| !(x.abs() <= SOFT_CLIP_KNEE)) {
                    for i in 0..take {
                        dl[i] = soft_clip(dl[i]).0;
                        dr[i] = soft_clip(dr[i]).0;
                    }
                }
                dry.left.extend_from_slice(dl);
                dry.right.extend_from_slice(dr);
            }
        }
        (dry, wet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// After the first block (which fixes the latency and warms the thread), rendering blocks
    /// split by scheduled commands, with latency compensation and the limiter on, allocates
    /// nothing: the scheduled commands were built (and queued) before the render.
    #[test]
    fn render_blocks_do_not_allocate() {
        struct Lat;
        impl AudioEffect for Lat {
            fn process(&mut self, _l: &mut [f32], _r: &mut [f32]) {}
            fn latency_samples(&self) -> u32 { 77 }
        }
        let x: Vec<f32> = (0..48_000).map(|i| ((i as f32) * 0.05).sin() * 0.5).collect();
        let mut r = Renderer::new();
        let a = r.add_track(BufferSource::mono(x.clone())).unwrap();
        let b = r.add_track(BufferSource::mono(x)).unwrap();
        r.apply(Command::InsertEffect(a, 0, Box::new(Lat))).unwrap();
        r.enable_limiter(-1.0).unwrap();
        r.set_tail(300).unwrap();
        for k in 0..60usize {
            r.schedule(k * 731 + 5, Command::SetMute(b, k % 2 == 0)).unwrap();
            r.schedule(k * 733 + 1, Command::Glide { ch: a, bus: BusId::STREAM, param: GlideParam::Gain, target: 0.5 + (k % 3) as f32 * 0.2, frames: 300 }).unwrap();
            r.schedule(k * 701 + 9, Command::SetPan(a, (k % 5) as f32 * 0.4 - 0.8)).unwrap();
        }
        let mut frames = r.render_block().map(|(l, _)| l.len()).unwrap();
        let (allocs, blocks) = crate::alloc_count::count(|| {
            let mut n = 0usize;
            while let Some((l, _)) = r.render_block() { frames += l.len(); n += 1; }
            n
        });
        assert_eq!(allocs, 0, "allocations while rendering blocks");
        assert!(blocks > 101 + 150, "split blocks were rendered ({blocks}; 101 unsplit)");
        assert_eq!(frames, 48_300);
    }

    /// The built-in effects, on a track and on a return bus, allocate only when they are made.
    #[test]
    fn effects_and_returns_do_not_allocate() {
        use crate::{compressor, delay, eq, reverb};
        let chain = || -> Vec<Box<dyn AudioEffect>> {
            let (e, c) = (ParamBank::new(&eq::EQ_PARAMS), ParamBank::new(&compressor::COMPRESSOR_PARAMS));
            e.set(eq::p::BELL1_GAIN, 6.0);
            c.set(compressor::p::THRESHOLD, -40.0);
            vec![
                Box::new(eq::Eq::new(e)),
                Box::new(compressor::Compressor::new(c, MeterBank::new(&compressor::COMPRESSOR_METERS))),
                Box::new(delay::Delay::new(ParamBank::new(&delay::DELAY_PARAMS))),
                Box::new(reverb::Reverb::new(ParamBank::new(&reverb::REVERB_PARAMS))),
            ]
        };
        let bus = BusId(3);
        let mut r = Renderer::new();
        let a = r.add_track(BufferSource::mono((0..24_000).map(|i| ((i as f32) * 0.05).sin() * 0.5).collect())).unwrap();
        for (i, fx) in chain().into_iter().enumerate() { r.apply(Command::InsertEffect(a, i, fx)).unwrap(); }
        for (i, fx) in chain().into_iter().enumerate() { r.apply(Command::InsertBusEffect(bus, i, fx)).unwrap(); }
        r.apply(Command::SetBusActive(bus, true)).unwrap();
        r.apply(Command::SetBusReturn(bus, true)).unwrap();
        r.schedule(12_345, Command::SetMute(a, true)).unwrap();
        r.render_block();
        let (allocs, blocks) = crate::alloc_count::count(|| {
            let mut n = 0;
            while r.render_block().is_some() { n += 1; }
            n
        });
        assert_eq!((allocs, blocks), (0, 50));
    }

    /// PreMaster replay (with limiter, master gain automation, master glide, master mute, track
    /// latency, ducker, return bus and tail) must match a full Renderer pass bit-for-bit.
    #[test]
    fn pre_master_replay_and_captures_are_bit_identical() {
        use crate::{compressor, reverb};
        struct Lat(u32);
        impl AudioEffect for Lat {
            fn process(&mut self, _l: &mut [f32], _r: &mut [f32]) {}
            fn latency_samples(&self) -> u32 { self.0 }
        }
        let n = 24_000usize;
        let voice: Vec<f32> = (0..n).map(|i| ((i as f32) * 0.043).sin() * 0.4).collect();
        let music: Vec<f32> = (0..n).map(|i| ((i as f32) * 0.019).cos() * 0.35).collect();
        let build = |master_gain: f32, limiter: Option<f32>, mute_ret: bool| {
            let mut r = Renderer::new();
            let a = r.add_track(BufferSource::mono(voice.clone())).unwrap();
            let b = r.add_track(BufferSource::mono(music.clone())).unwrap();
            r.apply(Command::InsertEffect(a, 0, Box::new(Lat(960)))).unwrap();
            let c = ParamBank::new(&compressor::COMPRESSOR_PARAMS);
            c.set(compressor::p::THRESHOLD, -24.0);
            r.apply(Command::InsertEffect(a, 1, Box::new(compressor::Compressor::new(c, MeterBank::new(&compressor::COMPRESSOR_METERS))))).unwrap();
            r.apply(Command::SetMic(a, true)).unwrap();
            let ret = BusId(1);
            let aux = BusId(2);
            r.apply(Command::SetBusActive(ret, true)).unwrap();
            r.apply(Command::SetBusReturn(ret, true)).unwrap();
            r.apply(Command::SetBusMute(ret, mute_ret)).unwrap();
            r.apply(Command::InsertBusEffect(ret, 0, Box::new(reverb::Reverb::new(ParamBank::new(&reverb::REVERB_PARAMS))))).unwrap();
            r.apply(Command::SetBusActive(aux, true)).unwrap();
            r.apply(Command::SetSend { ch: a, bus: ret, gain: 0.3, mute: false, tap: SendTap::PostFader }).unwrap();
            r.apply(Command::SetSend { ch: b, bus: aux, gain: 0.7, mute: false, tap: SendTap::PostFader }).unwrap();
            r.apply(Command::MasterGain(master_gain)).unwrap();
            if let Some(ceil) = limiter { r.enable_limiter(ceil).unwrap(); }
            r.set_tail(600).unwrap();
            r.schedule(3_111, Command::Glide { ch: b, bus: BusId::STREAM, param: GlideParam::Gain, target: 0.5, frames: 900 }).unwrap();
            r.schedule(5_007, Command::MasterGain(master_gain * 1.4)).unwrap();
            r.schedule(9_001, Command::BusGlide { bus: BusId::STREAM, target: master_gain * 0.8, frames: 1200 }).unwrap();
            r.schedule(15_003, Command::MasterMute(true)).unwrap();
            r.schedule(17_005, Command::MasterMute(false)).unwrap();
            r
        };

        // Pass 1 capture (no limiter, 1.0 gain) + bus captures, then replay Pass 2 (gain 2.5, limiter -1.5 dBTP)
        let mut r1 = build(1.0, None, false);
        let mut p1_l = Vec::new();
        let mut p1_r = Vec::new();
        let (pre, bus_outs) = r1.render_with_captures(true, loudness::LIM_LATENCY, &[BusId(1), BusId(2)], |l, r| {
            p1_l.extend_from_slice(l);
            p1_r.extend_from_slice(r);
        });
        let pre = pre.unwrap();

        let gain2 = 2.5f32;
        let master_cmds2 = vec![
            (5_007, Command::MasterGain(gain2 * 1.4)),
            (9_001, Command::BusGlide { bus: BusId::STREAM, target: gain2 * 0.8, frames: 1200 }),
            (15_003, Command::MasterMute(true)),
            (17_005, Command::MasterMute(false)),
        ];
        let (replayed, rep_clipped, rep_lat) = pre.render_master(gain2, false, Some(-1.5), master_cmds2);
        let mut r2 = build(gain2, Some(-1.5), false);
        let full2 = r2.render();
        assert_eq!(replayed.left.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), full2.left.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
        assert_eq!(replayed.right.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), full2.right.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
        assert_eq!((rep_clipped, rep_lat), (r2.clipped_samples(), r2.latency()));

        // Captured non-Stream bus outputs match separate set_output_bus renders bit-for-bit.
        for (idx, bus) in [BusId(1), BusId(2)].into_iter().enumerate() {
            let mut rb = build(1.0, None, false);
            rb.set_output_bus(bus).unwrap();
            let want = rb.render();
            assert_eq!(bus_outs[idx].left.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), want.left.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
            assert_eq!(bus_outs[idx].right.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), want.right.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
        }

        // Single-pass render_dry_and_wet matches separate muted vs unmuted return passes bit-for-bit.
        let build_static = |mute_ret: bool| {
            let mut r = Renderer::new();
            let a = r.add_track(BufferSource::mono(voice.clone())).unwrap();
            r.apply(Command::InsertEffect(a, 0, Box::new(Lat(960)))).unwrap();
            let ret = BusId(1);
            r.apply(Command::SetBusActive(ret, true)).unwrap();
            r.apply(Command::SetBusReturn(ret, true)).unwrap();
            r.apply(Command::SetBusMute(ret, mute_ret)).unwrap();
            r.apply(Command::InsertBusEffect(ret, 0, Box::new(reverb::Reverb::new(ParamBank::new(&reverb::REVERB_PARAMS))))).unwrap();
            r.apply(Command::SetSend { ch: a, bus: ret, gain: 0.4, mute: false, tap: SendTap::PostFader }).unwrap();
            r.apply(Command::MasterGain(db_to_gain(-24.0))).unwrap();
            r
        };
        let (dry, wet) = build_static(false).render_dry_and_wet();
        let want_dry = build_static(true).render();
        let want_wet = build_static(false).render();
        assert_eq!(dry.left.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), want_dry.left.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
        assert_eq!(dry.right.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), want_dry.right.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
        assert_eq!(wet.left.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), want_wet.left.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
        assert_eq!(wet.right.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), want_wet.right.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
    }
}
