//! Writes the WAV files that `tests/data/make.sh` encodes: `<dir>/stereo48.wav` (16-bit) and
//! `<dir>/mono441.wav` (24-bit).

#[path = "../tests/common/mod.rs"]
mod common;

use tapehand_wavio::{encode, SampleFormat, WavSpec};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).ok_or("usage: make_test_wavs <dir>")?);
    std::fs::write(dir.join("stereo48.wav"), encode(&WavSpec { channels: 2, sample_rate: 48_000, format: SampleFormat::Pcm16 }, &common::signal(48_000, 2, 16))?)?;
    // the writer takes 48 kHz only: patch the rate and the byte rate
    let mut b = encode(&WavSpec { channels: 1, sample_rate: 48_000, format: SampleFormat::Pcm24 }, &common::signal(44_100, 1, 24))?;
    b[24..28].copy_from_slice(&44_100u32.to_le_bytes());
    b[28..32].copy_from_slice(&(44_100u32 * 3).to_le_bytes());
    std::fs::write(dir.join("mono441.wav"), b)?;
    Ok(())
}
