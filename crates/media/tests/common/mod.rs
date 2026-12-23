//! The signal the files in `tests/data` were made from (see `make.sh` there).

/// Where the sound starts, in seconds; before it is digital silence.
pub const ONSET_S: f64 = 0.25;
/// The whole length, in seconds.
pub const LENGTH_S: f64 = 1.0;

/// Interleaved: a sweep from 200 Hz up to 4 kHz on the left (or mono), one from 4 kHz down to
/// 200 Hz, quieter, on the right. A sweep matches itself at one offset only. Rounded to `bits`.
pub fn signal(rate: u32, channels: usize, bits: u32) -> Vec<f32> {
    let (n, onset) = ((LENGTH_S * rate as f64) as usize, (ONSET_S * rate as f64) as usize);
    let len = LENGTH_S - ONSET_S;
    let scale = (1u32 << (bits - 1)) as f64;
    (0..n * channels).map(|i| {
        let (frame, right) = (i / channels, i % channels == 1);
        if frame < onset { return 0.0; }
        let t = (frame - onset) as f64 / rate as f64;
        let (from, to, level) = if right { (4000.0, 200.0, 0.3) } else { (200.0, 4000.0, 0.5) };
        let phase = std::f64::consts::TAU * (from * t + (to - from) * t * t / (2.0 * len));
        // starts at full level, so the first sample of the sound is easy to find
        ((level * phase.cos() * scale).round() / scale) as f32
    }).collect()
}
