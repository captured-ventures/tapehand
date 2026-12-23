//! Writes a two-track demo project for trying `tapeh render`, generated from code (no binary
//! fixtures in the repo):
//!
//! ```sh
//! cargo run -p tapehand-cli --example make_demo -- demo
//! cargo run -p tapehand-cli -- render demo/demo.tapeh.json -o out.wav --json   # demo/out.wav
//! ```
//!
//! `<dir>/audio/tone.wav`: 1 kHz sine at -6 dBFS peak, mono PCM 16-bit, 2 s.
//! `<dir>/audio/bed.wav`: 220 Hz sine at -12 dBFS peak, stereo float, 3 s.
//! `<dir>/demo.tapeh.json`: the tone at gain -6 dB, pan -0.5; the bed at 0 dB, pan 0.5.

use std::path::PathBuf;

use tapehand_wavio::{SampleFormat, WavSpec, SAMPLE_RATE};

fn sine(f: f64, peak_db: f64, seconds: f64) -> Vec<f32> {
    let a = 10f64.powf(peak_db / 20.0);
    let n = (seconds * SAMPLE_RATE as f64) as usize;
    (0..n).map(|i| (a * (2.0 * std::f64::consts::PI * f * i as f64 / SAMPLE_RATE as f64).sin()) as f32).collect()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "demo".into()));
    std::fs::create_dir_all(dir.join("audio"))?;
    let tone = sine(1000.0, -6.0, 2.0);
    tapehand_wavio::write_file(dir.join("audio/tone.wav"), &WavSpec { channels: 1, sample_rate: SAMPLE_RATE, format: SampleFormat::Pcm16 }, &tone)?;
    let bed: Vec<f32> = sine(220.0, -12.0, 3.0).into_iter().flat_map(|v| [v, v]).collect();
    tapehand_wavio::write_file(dir.join("audio/bed.wav"), &WavSpec { channels: 2, sample_rate: SAMPLE_RATE, format: SampleFormat::F32 }, &bed)?;
    let project = r#"{
  "version": 1,
  "sample_rate": 48000,
  "tracks": [
    { "id": "tone", "file": "audio/tone.wav", "gain_db": -6.0, "pan": -0.5, "mute": false },
    { "id": "bed", "file": "audio/bed.wav", "gain_db": 0.0, "pan": 0.5, "mute": false }
  ]
}
"#;
    std::fs::write(dir.join("demo.tapeh.json"), project)?;
    println!("{}", dir.join("demo.tapeh.json").display());
    Ok(())
}
