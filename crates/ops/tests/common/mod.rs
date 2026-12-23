//! Shared fixtures: a scratch project directory with generated WAVs.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use tapehand_ops::{apply, Ctx};
use tapehand_project::Project;
use tapehand_wavio::{SampleFormat, WavSpec, SAMPLE_RATE};
use serde_json::{json, Value};

pub struct Scratch {
    pub root: PathBuf,
}

impl Scratch {
    pub fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("tapeh-ops-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("proj/audio")).unwrap();
        Self { root }
    }
    pub fn proj(&self) -> PathBuf { self.root.join("proj") }
    pub fn file(&self) -> PathBuf { self.proj().join("demo.tapeh.json") }
    pub fn ctx(&self) -> Ctx { Ctx::for_file(&self.file()) }
    /// Write a WAV under proj/audio.
    pub fn wav(&self, name: &str, channels: u16, samples: &[f32]) {
        write_wav(&self.proj().join("audio").join(name), channels, samples);
    }
}

impl Drop for Scratch {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.root); }
}

pub fn write_wav(path: &Path, channels: u16, samples: &[f32]) {
    let spec = WavSpec { channels, sample_rate: SAMPLE_RATE, format: SampleFormat::F32 };
    tapehand_wavio::write_file(path, &spec, samples).unwrap();
}

pub fn sine(f: f64, peak_db: f64, frames: usize) -> Vec<f32> {
    let a = 10f64.powf(peak_db / 20.0);
    (0..frames).map(|i| (a * (2.0 * std::f64::consts::PI * f * i as f64 / SAMPLE_RATE as f64).sin()) as f32).collect()
}

pub fn interleave(l: &[f32], r: &[f32]) -> Vec<f32> { l.iter().zip(r).flat_map(|(a, b)| [*a, *b]).collect() }

/// Apply an op in memory; panics on error. Returns the new project (or the old one for a read).
pub fn step(ctx: &Ctx, p: &Project, op: &str, args: Value) -> Project {
    match apply(ctx, p, op, args.clone()) {
        Ok(a) => a.project.unwrap_or_else(|| p.clone()),
        Err(e) => panic!("{op} {args}: {e:?}"),
    }
}

/// A podcast-like project: host (mono voice), guest (stereo voice), bed (stereo music), all
/// 2 s; a bus with a send, inserts on the voices, the bed ducked, a cut and an automation entry.
pub fn podcast(s: &Scratch) -> Project {
    let n = 2 * SAMPLE_RATE as usize;
    s.wav("host.wav", 1, &sine(220.0, -12.0, n));
    s.wav("guest.wav", 2, &interleave(&sine(330.0, -12.0, n), &sine(331.0, -14.0, n)));
    s.wav("bed.wav", 2, &interleave(&sine(440.0, -20.0, n), &sine(440.0, -20.0, n)));
    let ctx = s.ctx();
    let mut p = Project::new();
    for (f, role) in [("audio/host.wav", "voice"), ("audio/guest.wav", "voice"), ("audio/bed.wav", "music")] {
        p = step(&ctx, &p, "add-track", json!({ "file": f, "role": role }));
    }
    p = step(&ctx, &p, "set", json!({ "target": "ch/bed/main/gain", "value": -6.5 }));
    p = step(&ctx, &p, "insert", json!({ "action": "add", "track": "host", "kind": "voice_clean" }));
    p = step(&ctx, &p, "insert", json!({ "action": "add", "track": "host", "kind": "broadcast", "id": "bc1", "params": { "drive": 4.0 } }));
    p = step(&ctx, &p, "bus", json!({ "action": "add", "id": "fx" }));
    p = step(&ctx, &p, "send", json!({ "track": "guest", "bus": "fx", "level_db": -12.0 }));
    p = step(&ctx, &p, "duck", json!({ "track": "bed", "by": ["host", "guest"] }));
    p = step(&ctx, &p, "edit", json!({ "action": "cut", "start": "0.5s", "end": "0.75s", "reason": "silence" }));
    p = step(&ctx, &p, "set", json!({ "target": "mix/main/gain", "value": -1.0, "at": "1s", "glide_ms": 100 }));
    p
}
