//! tapehand-corpus: the conformance corpus v1 (spec §8).
//!
//! - `corpus/projects/<case>.tapeh.json`: the cases. Their tracks reference `inputs/<name>`
//!   (project paths can't contain `..`, so the inputs live under the projects directory).
//! - The inputs are **generated**, never committed ([generate_inputs]; `cargo run -p
//!   tapehand-corpus -- generate` writes them to `corpus/projects/inputs/`, git-ignored). The
//!   generators use only IEEE basic arithmetic (a polynomial sine, xorshift noise, multiplicative
//!   decays: no libm), so the inputs are bit-identical on every platform; their SHA-256 is part of
//!   the expected metrics and checked everywhere. The compressed ones are copies of committed files
//!   ([encoded_inputs]).
//! - `corpus/expected/<case>.json`: the reference render's metrics ([Metrics]): frames, SHA-256
//!   of the f32 render, integrated LUFS, true-peak, sample peaks and the loudness normalization
//!   result. Written by `cargo run -p tapehand-corpus -- bless` (or the test with
//!   `TAPEHAND_CORPUS_BLESS=1`) on the reference platform, Windows x86-64.
//!
//! The check ([check]): every case renders twice to the same bytes (run-to-run identity, every
//! platform; given a `tapeh` program, the second time with that, so a packaged binary is checked); frames and input hashes match exactly; integrated LUFS within
//! [LUFS_TOLERANCE] and true-peak within [TRUE_PEAK_TOLERANCE_DB] of the reference (spec §8);
//! the loudness pass / fail matches; and **on the reference platform only** the render's SHA-256
//! matches (libm `sin` / `tanh` / `exp` differ between platforms, so other platforms aren't
//! bit-identical to it).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tapehand_analysis::{self as an, Signal};
use tapehand_wavio::{SampleFormat, WavSpec};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

pub const SR: usize = 48_000;
/// Integrated loudness tolerance against the reference, LU (spec §8).
pub const LUFS_TOLERANCE: f64 = 0.05;
/// True-peak tolerance against the reference, dB (spec §8).
pub const TRUE_PEAK_TOLERANCE_DB: f64 = 0.1;
/// The platform whose render hashes are the reference: Windows x86-64 built with MSVC, as CI does
/// (a GNU build there has another libm, so other hashes).
pub const REFERENCE_PLATFORM: &str = "windows-x86_64";

/// This build's platform, as in [Metrics::platform].
pub fn platform() -> String { format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH) }
/// Whether this is the reference platform (render hashes are compared).
pub fn is_reference_platform() -> bool { platform() == REFERENCE_PLATFORM && cfg!(target_env = "msvc") }

/// The repo's `corpus/` directory.
pub fn corpus_dir() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus") }

// ---------------------------------------------------------------------------------------------
// Deterministic generators

/// sin(x) with basic IEEE operations only (range reduction, then the Taylor series to x^17 on
/// [-π/2, π/2], error < 1e-13): the same bits on every platform.
pub fn det_sin(x: f64) -> f64 {
    use std::f64::consts::{FRAC_PI_2, PI, TAU};
    let k = (x / TAU).round();
    let mut y = x - k * TAU;
    if y > FRAC_PI_2 { y = PI - y; } else if y < -FRAC_PI_2 { y = -PI - y; }
    let y2 = y * y;
    let (mut term, mut sum) = (y, y);
    for n in 1..=8u32 {
        term *= -y2 / ((2 * n) * (2 * n + 1)) as f64;
        sum += term;
    }
    sum
}

/// 10^(db/20) for the few constant levels the generators use, without libm: exact table values
/// are not needed, only determinism (computed by repeated multiplication of 10^(1/20)).
fn level(db: i32) -> f64 {
    const STEP: f64 = 1.122_018_454_301_963_3; // 10^(1/20)
    let mut g = 1.0f64;
    for _ in 0..db.unsigned_abs() { g *= STEP; }
    if db < 0 { 1.0 / g } else { g }
}

/// xorshift32 noise in [-1, 1).
struct Noise(u32);
impl Noise {
    fn next(&mut self) -> f64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x as f64 / u32::MAX as f64 * 2.0 - 1.0
    }
}

fn tone(f: f64, i: usize) -> f64 { det_sin(std::f64::consts::TAU * f * i as f64 / SR as f64) }

/// Speech-like: noise with a 4 Hz syllable envelope inside `on` (seconds, as sample ranges), a
/// room-noise floor at `floor_db`.
fn speech(seed: u32, frames: usize, on: &[(f64, f64)], db: i32, floor_db: i32) -> Vec<f64> {
    let mut nz = Noise(seed);
    let (a, fl) = (level(db), level(floor_db));
    (0..frames)
        .map(|i| {
            let t = i as f64 / SR as f64;
            let env = if on.iter().any(|(s, e)| t >= *s && t < *e) { 0.55 + 0.45 * tone(4.0, i) } else { 0.0 };
            nz.next() * (a * env + fl)
        })
        .collect()
}

/// The input files: name, channels, format, interleaved samples.
pub fn inputs() -> Vec<(&'static str, u16, SampleFormat, Vec<f32>)> {
    let n4 = 4 * SR;
    let n8 = 8 * SR;
    let f = |v: Vec<f64>| v.into_iter().map(|x| x as f32).collect::<Vec<f32>>();
    let inter = |l: &[f64], r: &[f64]| l.iter().zip(r).flat_map(|(a, b)| [*a as f32, *b as f32]).collect::<Vec<f32>>();

    let tone220: Vec<f64> = (0..n4).map(|i| level(-12) * tone(220.0, i)).collect();
    let mut nl = Noise(101);
    let mut nr = Noise(202);
    let (noise_l, noise_r): (Vec<f64>, Vec<f64>) = (0..n4).map(|_| (level(-20) * nl.next(), level(-20) * nr.next())).unzip();
    // two voices taking turns, each mic hearing the other 20 dB down
    let a = speech(11, n8, &[(0.25, 2.0), (4.0, 5.5), (6.6, 7.6)], -16, -66);
    let b = speech(12, n8, &[(2.3, 3.8), (5.6, 6.4), (7.2, 7.8)], -18, -64);
    let host: Vec<f64> = a.iter().zip(&b).map(|(x, y)| x + 0.1 * y).collect();
    let guest: Vec<f64> = b.iter().zip(&a).map(|(y, x)| y + 0.1 * x).collect();
    // music: a chord, a decaying kick every 500 ms, a little noise
    let mut nm = Noise(303);
    let mut kick = 0.0f64;
    let (ml, mr): (Vec<f64>, Vec<f64>) = (0..n8)
        .map(|i| {
            if i % (SR / 2) == 0 { kick = 1.0; } else { kick *= 0.9995; }
            let chord = 0.25 * (tone(220.0, i) + tone(277.18, i) + tone(329.63, i));
            let k = kick * tone(55.0, i);
            let l = level(-8) * (0.45 * k + 0.4 * chord + 0.05 * nm.next());
            let r = level(-8) * (0.45 * k + 0.35 * chord + 0.05 * nm.next());
            (l, r)
        })
        .unzip();
    // clicks every 500 ms (alignment)
    let clicks: Vec<f64> = (0..n4).map(|i| if i % (SR / 2) == 1000 { 0.5 } else { 0.0 }).collect();
    vec![
        ("tone220.wav", 1, SampleFormat::F32, f(tone220)),
        ("noise.wav", 2, SampleFormat::Pcm24, inter(&noise_l, &noise_r)),
        ("host.wav", 1, SampleFormat::Pcm24, f(host)),
        ("guest.wav", 1, SampleFormat::Pcm24, f(guest)),
        ("music.wav", 2, SampleFormat::F32, inter(&ml, &mr)),
        ("clicks.wav", 1, SampleFormat::Pcm16, f(clicks)),
    ]
}

/// Input files that aren't generated: encoders aren't deterministic across versions, so these are
/// the encoded files the tests of `tapehand-media` use (its `tests/data/make.sh` made them).
pub fn encoded_inputs() -> [(&'static str, &'static [u8]); 3] {
    [
        ("sweep.mp3", include_bytes!("../../media/tests/data/stereo48.mp3")),
        ("sweep.m4a", include_bytes!("../../media/tests/data/mono441.m4a")),
        ("sweep.flac", include_bytes!("../../media/tests/data/mono441-24bit.flac")),
    ]
}

fn sha256_hex(bytes: &[u8]) -> String { Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect() }

/// Write the inputs to `dir` (created); returns `{"inputs/<name>": sha256}`.
pub fn generate_inputs(dir: &Path) -> std::io::Result<BTreeMap<String, String>> {
    std::fs::create_dir_all(dir)?;
    let mut hashes = BTreeMap::new();
    for (name, channels, format, samples) in inputs() {
        let bytes = tapehand_wavio::encode(&WavSpec { channels, sample_rate: SR as u32, format }, &samples).expect("generated inputs encode");
        std::fs::write(dir.join(name), &bytes)?;
        hashes.insert(format!("inputs/{name}"), sha256_hex(&bytes));
    }
    for (name, bytes) in encoded_inputs() {
        std::fs::write(dir.join(name), bytes)?;
        hashes.insert(format!("inputs/{name}"), sha256_hex(bytes));
    }
    Ok(hashes)
}

// ---------------------------------------------------------------------------------------------
// Running and checking

/// What a case's render measures (`corpus/expected/<case>.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Metrics {
    pub case: String,
    /// Where these were measured (the reference: [REFERENCE_PLATFORM]).
    pub platform: String,
    /// SHA-256 of each input the case uses (the same on every platform).
    pub inputs: BTreeMap<String, String>,
    pub frames: u64,
    /// SHA-256 of the f32 render (asserted on the reference platform only).
    pub sha256: String,
    pub integrated_lufs: Option<f64>,
    pub true_peak_dbtp: Option<f64>,
    pub sample_peak_dbfs: [Option<f64>; 2],
    /// The render's loudness report (target, gain, achieved, pass), when the case has a target.
    pub loudness: Option<serde_json::Value>,
}

/// The cases: `corpus/projects/*.tapeh.json` names, sorted.
pub fn cases(projects: &Path) -> std::io::Result<Vec<String>> {
    let mut v: Vec<String> = std::fs::read_dir(projects)?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".tapeh.json")).map(str::to_string))
        .collect();
    v.sort();
    Ok(v)
}

/// A scratch copy of the corpus: the project files and freshly generated inputs.
pub fn stage(projects: &Path, into: &Path) -> std::io::Result<BTreeMap<String, String>> {
    let _ = std::fs::remove_dir_all(into);
    std::fs::create_dir_all(into)?;
    for c in cases(projects)? {
        let name = format!("{c}.tapeh.json");
        std::fs::copy(projects.join(&name), into.join(&name))?;
    }
    generate_inputs(&into.join("inputs"))
}

/// The `render` report of a project: by the op itself, or by the `tapeh` program `exe`.
fn render(project: &Path, out: &str, exe: Option<&Path>) -> Result<serde_json::Value, String> {
    let Some(exe) = exe else {
        return tapehand_ops::run_file(project, "render", json!({ "output": out, "format": "f32" }), false).map(|o| o.applied.report).map_err(|e| e.to_string());
    };
    let o = std::process::Command::new(exe).arg("render").arg(project).args(["-o", out, "--format", "f32", "--json"]).output().map_err(|e| format!("{}: {e}", exe.display()))?;
    if !o.status.success() { return Err(format!("{} ({}): {}{}", exe.display(), o.status, String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))); }
    serde_json::from_slice(&o.stdout).map_err(|e| format!("{}: its report isn't JSON: {e}", exe.display()))
}

/// Render a staged case (to `out/<case>-<tag>.wav` in the staging directory; with the program `exe`
/// if given) and measure it.
pub fn run_case(staged: &Path, case: &str, tag: &str, input_hashes: &BTreeMap<String, String>, exe: Option<&Path>) -> Result<Metrics, String> {
    let project = staged.join(format!("{case}.tapeh.json"));
    let out = format!("out/{case}-{tag}.wav");
    std::fs::create_dir_all(staged.join("out")).map_err(|e| e.to_string())?;
    let r = render(&project, &out, exe).map_err(|e| format!("{case}: {e}"))?;
    let p = tapehand_project::Project::load(&project).map_err(|e| e.to_string())?;
    let inputs = p.tracks.iter().flat_map(|t| t.files()).map(|f| (f.to_string(), input_hashes.get(f).cloned().unwrap_or_default())).collect();
    let w = tapehand_wavio::read_file(staged.join(&out)).map_err(|e| e.to_string())?;
    let (l, rr) = (w.channel(0), w.channel(1));
    let s = Signal::stereo(&l, &rr);
    let lo = an::loudness(s);
    let peak = |x: &[f32]| an::amp_db(x.iter().fold(0.0f32, |m, v| m.max(v.abs())) as f64).map(|v| an::round(v, 3));
    Ok(Metrics {
        case: case.to_string(),
        platform: platform(),
        inputs,
        frames: r["frames"].as_u64().unwrap_or(0),
        sha256: r["sha256"].as_str().unwrap_or("").to_string(),
        integrated_lufs: lo.integrated_lufs,
        true_peak_dbtp: lo.true_peak_dbtp,
        sample_peak_dbfs: [peak(&l), peak(&rr)],
        loudness: r.get("loudness").filter(|v| !v.is_null()).map(|l| {
            json!({ "target_lufs": l["target_lufs"], "gain_db": l["gain_db"], "achieved_lufs": l["achieved_lufs"],
                    "achieved_true_peak_dbtp": l["achieved_true_peak_dbtp"], "renders": l["renders"], "pass": l["pass"] })
        }),
    })
}

/// Differences between a run and the reference (empty: conformant). See the crate docs.
pub fn compare(got: &Metrics, want: &Metrics, reference_platform: bool) -> Vec<String> {
    let mut bad = Vec::new();
    if got.inputs != want.inputs { bad.push(format!("input hashes differ: {:?} vs {:?}", got.inputs, want.inputs)); }
    if got.frames != want.frames { bad.push(format!("frames {} vs {}", got.frames, want.frames)); }
    let near = |a: Option<f64>, b: Option<f64>, tol: f64| match (a, b) {
        (Some(a), Some(b)) => (a - b).abs() <= tol + 1e-9,
        (None, None) => true,
        _ => false,
    };
    if !near(got.integrated_lufs, want.integrated_lufs, LUFS_TOLERANCE) {
        bad.push(format!("integrated {:?} vs {:?} LUFS (tolerance {LUFS_TOLERANCE})", got.integrated_lufs, want.integrated_lufs));
    }
    if !near(got.true_peak_dbtp, want.true_peak_dbtp, TRUE_PEAK_TOLERANCE_DB) {
        bad.push(format!("true-peak {:?} vs {:?} dBTP (tolerance {TRUE_PEAK_TOLERANCE_DB})", got.true_peak_dbtp, want.true_peak_dbtp));
    }
    let pass = |m: &Metrics| m.loudness.as_ref().map(|l| l["pass"].clone());
    if pass(got) != pass(want) { bad.push(format!("loudness pass {:?} vs {:?}", pass(got), pass(want))); }
    if reference_platform && got.sha256 != want.sha256 { bad.push(format!("sha256 {} vs {}", got.sha256, want.sha256)); }
    bad
}

/// Stage, render every case twice (with `exe`: the second time by that `tapeh`) and compare with `expected` (or, with `bless`, write it).
/// Returns one line per problem (empty: all conformant).
pub fn check(projects: &Path, expected: &Path, scratch: &Path, bless: bool, exe: Option<&Path>) -> Result<Vec<String>, String> {
    let hashes = stage(projects, scratch).map_err(|e| format!("staging the corpus: {e}"))?;
    let cases = cases(projects).map_err(|e| e.to_string())?;
    if cases.is_empty() { return Err(format!("no cases in {}", projects.display())); }
    let mut problems = Vec::new();
    for c in &cases {
        let a = run_case(scratch, c, "a", &hashes, None)?;
        let b = run_case(scratch, c, "b", &hashes, exe)?;
        if a.sha256 != b.sha256 { problems.push(format!("{c}: two runs differ ({} vs {})", a.sha256, b.sha256)); }
        let path = expected.join(format!("{c}.json"));
        if bless {
            std::fs::create_dir_all(expected).map_err(|e| e.to_string())?;
            let text = serde_json::to_string_pretty(&a).expect("metrics serialize") + "\n";
            std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
            continue;
        }
        let want: Metrics = match std::fs::read_to_string(&path) {
            Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", path.display()))?,
            Err(e) => {
                problems.push(format!("{c}: no expected metrics ({}: {e}); got {}", path.display(), serde_json::to_string(&a).unwrap_or_default()));
                continue;
            }
        };
        let bad = compare(&a, &want, is_reference_platform());
        if !bad.is_empty() {
            problems.push(format!("{c}: {}\n  got: {}", bad.join("; "), serde_json::to_string(&a).unwrap_or_default()));
        }
    }
    // every expected file has a case
    if let Ok(rd) = std::fs::read_dir(expected) {
        for e in rd.filter_map(|e| e.ok()) {
            let n = e.file_name().to_string_lossy().to_string();
            if let Some(c) = n.strip_suffix(".json") {
                if !cases.iter().any(|x| x == c) { problems.push(format!("{n}: expected metrics for a case that doesn't exist")); }
            }
        }
    }
    Ok(problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn det_sin_is_accurate() {
        let mut worst = 0.0f64;
        for i in -20_000..20_000 {
            let x = i as f64 * 0.01;
            worst = worst.max((det_sin(x) - x.sin()).abs());
        }
        assert!(worst < 1e-12, "{worst}");
        assert!((level(-20) - 0.1).abs() < 1e-12 && (level(6) - 1.995_262_314_968_88).abs() < 1e-12);
    }

    #[test]
    fn compare_applies_the_tolerances() {
        let want = Metrics {
            case: "c".into(),
            platform: REFERENCE_PLATFORM.into(),
            inputs: [("inputs/a.wav".to_string(), "aa".to_string())].into(),
            frames: 100,
            sha256: "s".into(),
            integrated_lufs: Some(-16.0),
            true_peak_dbtp: Some(-1.0),
            sample_peak_dbfs: [None, None],
            loudness: Some(json!({ "pass": true })),
        };
        assert!(compare(&want, &want, true).is_empty());
        let near = Metrics { sha256: "other".into(), integrated_lufs: Some(-16.04), true_peak_dbtp: Some(-0.91), ..want.clone() };
        assert!(compare(&near, &want, false).is_empty(), "within tolerance, hashes not compared off the reference");
        assert_eq!(compare(&near, &want, true).len(), 1, "the hash is compared on the reference platform");
        let far = Metrics { integrated_lufs: Some(-16.06), true_peak_dbtp: Some(-0.8), frames: 101, loudness: Some(json!({ "pass": false })), ..near.clone() };
        assert_eq!(compare(&far, &want, false).len(), 4);
        let other_input = Metrics { inputs: [("inputs/a.wav".to_string(), "ab".to_string())].into(), ..want.clone() };
        assert_eq!(compare(&other_input, &want, false).len(), 1, "input hashes are checked everywhere");
        let silent = Metrics { integrated_lufs: None, ..want.clone() };
        assert_eq!(compare(&silent, &want, false).len(), 1);
    }
}
