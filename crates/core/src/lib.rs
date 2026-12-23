//! tapehand-core: the FROZEN contract shared by every tapehand crate.
//! Do not change signatures here without coordinating; add new items instead.
//!
//! Audio format everywhere at crate boundaries: 48 kHz, stereo, f32, INTERLEAVED (L,R,L,R...)
//! in rings, PLANAR (separate L/R slices) inside effect processing.
//!
//! Clocking: the engine is the single master clock. Sources push into a ring at their own
//! pace; the engine pulls BLOCK_FRAMES per tick and treats an underrun as silence (it never
//! waits on a source). Sinks (device out, NDI send) are fed by the engine through rings.
//! I/O crates are responsible for converting their native format/rate to/from the engine
//! format (prefer letting WASAPI AUTOCONVERTPCM / NDI framesync do it).

pub use rtrb;
use serde::{Deserialize, Serialize};

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// Engine block size in frames (10 ms at 48 kHz).
pub const BLOCK_FRAMES: usize = 480;
/// Max frames an AudioEffect::process call will ever receive.
pub const MAX_BLOCK_FRAMES: usize = 1024;

/// Interleaved stereo f32 producer (writer side).
pub type SampleProducer = rtrb::Producer<f32>;
/// Interleaved stereo f32 consumer (reader side).
pub type SampleConsumer = rtrb::Consumer<f32>;

/// Create an interleaved stereo ring holding `capacity_frames` frames.
pub fn stereo_ring(capacity_frames: usize) -> (SampleProducer, SampleConsumer) {
    rtrb::RingBuffer::new(capacity_frames * CHANNELS)
}

/// Push interleaved samples, dropping whatever doesn't fit (never blocks). Returns samples written.
pub fn push_interleaved(p: &mut SampleProducer, data: &[f32]) -> usize {
    let n = p.slots().min(data.len());
    let n = n - (n % CHANNELS);
    if n == 0 { return 0; }
    if let Ok(mut chunk) = p.write_chunk_uninit(n) {
        let (a, b) = chunk.as_mut_slices();
        let (da, db) = data[..n].split_at(a.len());
        for (s, v) in a.iter_mut().zip(da) { s.write(*v); }
        for (s, v) in b.iter_mut().zip(db) { s.write(*v); }
        unsafe { chunk.commit_all(); }
    }
    n
}

/// A running I/O stream (capture, render, NDI send/recv). Owns its worker thread.
/// Dropping it must stop the stream and join the thread.
pub trait AudioStream: Send {
    fn name(&self) -> &str;
    fn is_running(&self) -> bool;
    /// Last fatal error, if the stream died (device unplugged, process exited, ...).
    fn last_error(&self) -> Option<String>;
}

/// An insert effect processed on the engine audio thread. Implemented by the VST3 host.
/// Called with planar stereo buffers, in-place, frames <= MAX_BLOCK_FRAMES.
pub trait AudioEffect: Send {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]);
    /// Reported processing latency in samples (0 if unknown).
    fn latency_samples(&self) -> u32 { 0 }
    /// The host will pass blocks of any size (the offline renderer splits blocks where a
    /// scheduled command lands). Called before the first `process`. An effect that processes
    /// fixed frames and meets its latency only when each call ends on a frame boundary switches
    /// to a constant latency that holds for any split, and reports it from then on. Default:
    /// nothing to do (sample-based effects don't care how blocks are cut).
    fn set_variable_blocks(&mut self) {}
    /// Populate any thread-local caches this effect needs on the processing thread before blocks
    /// run, so steady-state `process` allocates nothing. Default: nothing to do.
    fn warm_up(&self) {}
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// Stable endpoint id string (WASAPI endpoint id).
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub pid: u32,
    /// Executable name, e.g. "Discord.exe".
    pub exe: String,
    /// Main window title if any (for display).
    pub title: Option<String>,
}

/// What a mixer channel listens to. Persisted in the user's config.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SourceSpec {
    None,
    TestTone { freq_hz: f32 },
    InputDevice { id: String },
    OutputLoopback { id: String },
    /// Per-app capture. Matched by exe name so it survives restarts; pid resolved at start.
    Process { exe: String, include_tree: bool },
    Ndi { source_name: String },
}

/// Register the current thread with MMCSS "Pro Audio". Call at the top of every audio/I-O thread.
/// Returns false if registration failed (non-fatal).
pub fn set_pro_audio_thread() -> bool {
    #[cfg(windows)]
    unsafe {
        #[link(name = "avrt")]
        extern "system" {
            fn AvSetMmThreadCharacteristicsW(task: *const u16, index: *mut u32) -> isize;
        }
        let name: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
        let mut idx = 0u32;
        let h = AvSetMmThreadCharacteristicsW(name.as_ptr(), &mut idx);
        if h == 0 { return false; }
        let _ = windows_sys::Win32::System::Threading::SetThreadPriority(
            windows_sys::Win32::System::Threading::GetCurrentThread(),
            windows_sys::Win32::System::Threading::THREAD_PRIORITY_TIME_CRITICAL,
        );
        true
    }
    #[cfg(not(windows))]
    { false }
}

#[inline]
pub fn db_to_gain(db: f32) -> f32 { if db <= -96.0 { 0.0 } else { 10f32.powf(db / 20.0) } }
#[inline]
pub fn gain_to_db(g: f32) -> f32 { if g <= 1e-6 { -120.0 } else { 20.0 * g.log10() } }
