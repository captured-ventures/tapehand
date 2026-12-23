//! Test-tone source: an [AudioStream] that keeps a ring topped up with a sine wave.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use tapehand_core::{AudioStream, SampleProducer, BLOCK_FRAMES, CHANNELS, SAMPLE_RATE};

/// Sine generator thread. It is paced by the ring fill level (keeps ~2 blocks buffered), so it is
/// slaved to the engine clock and never drifts or underruns while the engine runs.
pub struct ToneStream {
    name: String,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ToneStream {
    /// `amplitude` is linear peak (0.25 = -12 dBFS). Same signal on L and R.
    pub fn start(freq_hz: f32, amplitude: f32, mut producer: SampleProducer) -> Self {
        let running = Arc::new(AtomicBool::new(true));
        let run = running.clone();
        let thread = std::thread::Builder::new()
            .name(format!("tone-{freq_hz}"))
            .spawn(move || {
                tapehand_core::set_pro_audio_thread();
                let cap_frames = producer.buffer().capacity() / CHANNELS;
                let target = (2 * BLOCK_FRAMES).min(cap_frames);
                let inc = freq_hz as f64 / SAMPLE_RATE as f64;
                let mut phase = 0.0f64;
                let mut buf = [0.0f32; 256 * CHANNELS];
                while run.load(Ordering::Acquire) {
                    loop {
                        let buffered = cap_frames - producer.slots() / CHANNELS;
                        if buffered >= target { break; }
                        let frames = (target - buffered).min(256);
                        for f in 0..frames {
                            let v = (phase * std::f64::consts::TAU).sin() as f32 * amplitude;
                            phase += inc;
                            if phase >= 1.0 { phase -= 1.0; }
                            buf[f * 2] = v;
                            buf[f * 2 + 1] = v;
                        }
                        tapehand_core::push_interleaved(&mut producer, &buf[..frames * CHANNELS]);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            })
            .expect("spawn tone thread");
        Self { name: format!("Test tone {freq_hz} Hz"), running, thread: Some(thread) }
    }
}

impl AudioStream for ToneStream {
    fn name(&self) -> &str { &self.name }
    fn is_running(&self) -> bool { self.thread.as_ref().is_some_and(|t| !t.is_finished()) }
    fn last_error(&self) -> Option<String> { None }
}

impl Drop for ToneStream {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(t) = self.thread.take() { let _ = t.join(); }
    }
}
