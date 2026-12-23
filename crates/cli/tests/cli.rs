//! End to end: run the built `tapeh` binary on generated projects (no fixtures in the repo).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tapehand_wavio::{SampleFormat, WavSpec, SAMPLE_RATE};
use serde_json::Value;
use sha2::{Digest, Sha256};

const TAPEH: &str = env!("CARGO_BIN_EXE_tapeh");

/// A fresh, empty directory per test, plus a separate working directory so relative project
/// paths can't accidentally resolve against the cwd.
struct Scratch {
    root: PathBuf,
}
impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("tapeh-cli-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("proj/audio")).unwrap();
        std::fs::create_dir_all(root.join("cwd")).unwrap();
        Self { root }
    }
    fn proj(&self) -> PathBuf { self.root.join("proj") }
    fn wav(&self, name: &str, channels: u16, format: SampleFormat, samples: &[f32]) {
        let spec = WavSpec { channels, sample_rate: SAMPLE_RATE, format };
        tapehand_wavio::write_file(self.proj().join("audio").join(name), &spec, samples).unwrap();
    }
    /// Write `demo.tapeh.json` with these tracks (JSON objects, file paths with forward slashes).
    fn project(&self, tracks: &str) -> PathBuf {
        let p = self.proj().join("demo.tapeh.json");
        std::fs::write(&p, format!(r#"{{"version": 1, "sample_rate": 48000, "tracks": [{tracks}]}}"#)).unwrap();
        p
    }
    fn tapeh(&self, args: &[&std::ffi::OsStr]) -> Output {
        Command::new(TAPEH).args(args).current_dir(self.root.join("cwd")).output().unwrap()
    }
    fn render(&self, project: &Path, out: &str, extra: &[&str]) -> Output {
        let out = self.root.join(out);
        let mut args: Vec<&std::ffi::OsStr> = vec!["render".as_ref(), project.as_os_str(), "-o".as_ref(), out.as_os_str()];
        args.extend(extra.iter().map(|s| std::ffi::OsStr::new(*s)));
        self.tapeh(&args)
    }
    fn read(&self, out: &str) -> tapehand_wavio::Wav { tapehand_wavio::read_file(self.root.join(out)).unwrap() }
}
impl Drop for Scratch {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.root); }
}

fn sine(f: f64, peak_db: f64, frames: usize) -> Vec<f32> {
    let a = 10f64.powf(peak_db / 20.0);
    (0..frames).map(|i| (a * (2.0 * std::f64::consts::PI * f * i as f64 / SAMPLE_RATE as f64).sin()) as f32).collect()
}

fn report(o: &Output) -> Value {
    assert!(o.status.success(), "tapeh failed ({:?}): {}{}", o.status.code(), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).expect("--json prints one JSON object")
}

fn peak(x: &[f32]) -> f32 { x.iter().fold(0.0f32, |m, v| m.max(v.abs())) }

const FRAMES: usize = SAMPLE_RATE as usize + 77;

#[test]
fn render_json_report_and_known_answer() {
    let s = Scratch::new("known");
    // 1 kHz at -6 dBFS, mono float, centre, 0 dB: the output peak is -6.00 dBFS on both sides
    // (the centre pan law is unity per side).
    s.wav("tone.wav", 1, SampleFormat::F32, &sine(1000.0, -6.0, FRAMES));
    let p = s.project(r#"{"id": "tone", "file": "audio/tone.wav", "gain_db": 0, "pan": 0, "mute": false}"#);
    let o = s.render(&p, "out.wav", &["--json"]);
    let r = report(&o);
    assert_eq!(r["frames"], FRAMES as u64);
    assert_eq!(r["sample_rate"], 48000);
    assert_eq!(r["channels"], 2);
    assert_eq!(r["format"], "f32");
    assert_eq!(r["clipped_samples"], 0);
    assert!(r["output"].as_str().unwrap().ends_with("out.wav"));
    for c in 0..2 {
        let db = r["peak_dbfs"][c].as_f64().unwrap();
        assert!((db - -6.0).abs() < 0.01, "channel {c}: {db} dBFS");
    }
    // the reported hash is the file's hash
    let bytes = std::fs::read(s.root.join("out.wav")).unwrap();
    let hex: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(r["sha256"], hex.as_str());
    let w = s.read("out.wav");
    assert_eq!((w.spec.channels, w.frames()), (2, FRAMES));
}

#[test]
fn gain_minus_6_db() {
    let s = Scratch::new("gain");
    // PCM 16 input: quantization moves the peak by well under 0.001 dB at this level
    s.wav("tone.wav", 1, SampleFormat::Pcm16, &sine(1000.0, -6.0, FRAMES));
    let p0 = s.project(r#"{"id": "t", "file": "audio/tone.wav"}"#);
    let r0 = report(&s.render(&p0, "g0.wav", &["--json"]));
    let p6 = s.project(r#"{"id": "t", "file": "audio/tone.wav", "gain_db": -6}"#);
    let r6 = report(&s.render(&p6, "g6.wav", &["--json"]));
    for c in 0..2 {
        let d = r6["peak_dbfs"][c].as_f64().unwrap() - r0["peak_dbfs"][c].as_f64().unwrap();
        // gain_db is exact dB: -6 dB is a factor of 0.5012 (-6.00 dB), not one half (-6.02 dB)
        assert!((d - -6.0).abs() < 0.01, "channel {c}: moved {d} dB");
    }
}

#[test]
fn mute_renders_digital_silence() {
    let s = Scratch::new("mute");
    s.wav("tone.wav", 1, SampleFormat::Pcm24, &sine(1000.0, -6.0, FRAMES));
    let p = s.project(r#"{"id": "t", "file": "audio/tone.wav", "mute": true}"#);
    for format in ["f32", "pcm24", "pcm16"] {
        let r = report(&s.render(&p, "m.wav", &["--json", "--format", format]));
        assert_eq!(r["peak_dbfs"], serde_json::json!([null, null]), "{format}: silence reports null peaks");
        let w = s.read("m.wav");
        assert_eq!(w.frames(), FRAMES);
        assert!(w.samples.iter().all(|v| *v == 0.0), "{format}: all zeros");
    }
}

#[test]
fn two_tracks_equal_the_sum_of_each_alone() {
    let s = Scratch::new("sum");
    // -12 dBFS each, mono and stereo, different lengths: the sum stays under the soft-clip knee,
    // so the mix is linear and the f32 output is the exact f32 sum.
    s.wav("a.wav", 1, SampleFormat::F32, &sine(1000.0, -12.0, FRAMES));
    let b: Vec<f32> = sine(330.0, -12.0, FRAMES - 999).into_iter().flat_map(|v| [v, v * 0.5]).collect();
    s.wav("b.wav", 2, SampleFormat::F32, &b);
    let ta = r#"{"id": "a", "file": "audio/a.wav", "gain_db": -2.5, "pan": -0.3}"#;
    let tb = r#"{"id": "b", "file": "audio/b.wav", "gain_db": 1.0, "pan": 0.6}"#;
    report(&s.render(&s.project(ta), "a_out.wav", &["--json"]));
    report(&s.render(&s.project(tb), "b_out.wav", &["--json"]));
    report(&s.render(&s.project(&format!("{ta}, {tb}")), "ab_out.wav", &["--json"]));
    let (a, b, ab) = (s.read("a_out.wav"), s.read("b_out.wav"), s.read("ab_out.wav"));
    assert_eq!(ab.frames(), FRAMES);
    assert_eq!(b.frames(), FRAMES - 999);
    let mut bs = b.samples.clone();
    bs.resize(a.samples.len(), 0.0);
    let sum: Vec<u32> = a.samples.iter().zip(&bs).map(|(x, y)| (x + y).to_bits()).collect();
    assert_eq!(ab.samples.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), sum);
    assert!(peak(&ab.samples) < 0.9);
}

#[test]
fn render_twice_gives_identical_bytes() {
    let s = Scratch::new("twice");
    s.wav("v.wav", 1, SampleFormat::Pcm16, &sine(997.0, -3.0, FRAMES));
    s.wav("m.wav", 2, SampleFormat::F32, &sine(55.0, -4.0, 2 * (FRAMES / 2)));
    // loud enough that the soft clip (tanh) runs too
    let p = s.project(r#"{"id": "voice", "file": "audio/v.wav", "gain_db": 3, "pan": -0.2},
                          {"id": "music", "file": "audio/m.wav", "gain_db": -1, "pan": 0.4}"#);
    for format in ["f32", "pcm24", "pcm16"] {
        let r1 = report(&s.render(&p, "1.wav", &["--json", "--format", format]));
        let r2 = report(&s.render(&p, "2.wav", &["--json", "--format", format]));
        assert_eq!(r1["sha256"], r2["sha256"], "{format}");
        assert_eq!(std::fs::read(s.root.join("1.wav")).unwrap(), std::fs::read(s.root.join("2.wav")).unwrap(), "{format}");
        assert!(r1["clipped_samples"].as_u64().unwrap() > 0);
    }
}

#[test]
fn human_output_and_relative_paths() {
    let s = Scratch::new("human");
    s.wav("t.wav", 1, SampleFormat::Pcm16, &sine(1000.0, -20.0, 4800));
    s.project(r#"{"id": "t", "file": "audio/t.wav"}"#);
    // project path relative to the cwd (cwd/../proj/...); a relative -o is relative to the
    // project directory, not the cwd (spec §6.4)
    // Stage 6: a missing folder inside the project directory is created (it was exit 4 before);
    // one outside it still has to exist.
    let o = s.tapeh(&["render".as_ref(), Path::new("../proj/demo.tapeh.json").as_os_str(), "-o".as_ref(), "../elsewhere/rel.wav".as_ref()]);
    assert_eq!(o.status.code(), Some(4), "the elsewhere/ folder outside the project doesn't exist");
    assert!(!s.root.join("elsewhere").exists());
    assert!(!s.proj().join("renders").exists());
    let o = s.tapeh(&["render".as_ref(), Path::new("../proj/demo.tapeh.json").as_os_str(), "-o".as_ref(), "renders/rel.wav".as_ref()]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.contains("4800 frames") && text.contains("sha256 ") && text.contains("soft clip shaped 0"), "{text}");
    assert!(s.proj().join("renders/rel.wav").is_file());
    assert!(!s.root.join("cwd/renders").exists() && !s.root.join("cwd/rel.wav").exists(), "nothing written next to the cwd");
    // an absolute -o is used as given
    let abs = s.root.join("abs.wav");
    let o = s.tapeh(&["render".as_ref(), Path::new("../proj/demo.tapeh.json").as_os_str(), "-o".as_ref(), abs.as_os_str(), "--json".as_ref()]);
    let r = report(&o);
    assert!(abs.is_file());
    assert_eq!(r["output"], abs.display().to_string().as_str());
    // no temp files are left behind
    let stray: Vec<_> = std::fs::read_dir(&s.root).unwrap().chain(std::fs::read_dir(s.proj().join("renders")).unwrap())
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.contains(".partial-")).collect();
    assert!(stray.is_empty(), "{stray:?}");
}

#[test]
fn version_and_usage_errors() {
    let o = Command::new(TAPEH).arg("--version").output().unwrap();
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), format!("tapeh {}", env!("CARGO_PKG_VERSION")));
    for args in [&[][..], &["render"][..], &["render", "p.tapeh.json"][..], &["frobnicate"][..], &["render", "p.json", "-o", "x.wav", "--format", "mp3"][..]] {
        let o = Command::new(TAPEH).args(args).output().unwrap();
        assert_eq!(o.status.code(), Some(2), "{args:?}");
    }
}

fn expect_error(o: &Output, code: i32, kind: &str, needle: &str) {
    assert_eq!(o.status.code(), Some(code), "stdout {} stderr {}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let v: Value = serde_json::from_slice(&o.stdout).expect("--json error object");
    assert_eq!(v["error"]["code"], code);
    assert_eq!(v["error"]["kind"], kind);
    let m = v["error"]["message"].as_str().unwrap();
    assert!(m.contains(needle), "{m:?} should mention {needle:?}");
}

#[test]
fn validation_errors_exit_3() {
    let s = Scratch::new("invalid");
    s.wav("t.wav", 1, SampleFormat::Pcm16, &sine(1000.0, -6.0, 480));
    let t = r#"{"id": "t", "file": "audio/t.wav"}"#;
    let cases: Vec<(String, &str)> = vec![
        ("{ not json".into(), "invalid project file"),
        (format!(r#"{{"version": 2, "sample_rate": 48000, "tracks": [{t}]}}"#), "version"),
        (format!(r#"{{"version": 1, "sample_rate": 44100, "tracks": [{t}]}}"#), "sample_rate"),
        (r#"{"version": 1, "sample_rate": 48000, "tracks": [{"id": "Bad Id", "file": "audio/t.wav"}]}"#.into(), "tracks[0].id"),
        (r#"{"version": 1, "sample_rate": 48000, "tracks": [{"id": "t", "file": "audio/t.wav", "pan": 2}]}"#.into(), "pan"),
        (r#"{"version": 1, "sample_rate": 48000, "tracks": [{"id": "t", "file": "audio/t.wav", "gain_db": 1e999}]}"#.into(), "invalid project file"),
        // an unknown field (was `"inserts": []` until Stage 4a implemented inserts)
        (r#"{"version": 1, "sample_rate": 48000, "tracks": [{"id": "t", "file": "audio/t.wav", "plugins": []}]}"#.into(), "plugins"),
    ];
    // a project file that isn't UTF-8 text is a validation failure, not I/O
    let mut cases = cases;
    cases.push((String::new(), "UTF-8"));
    for (text, needle) in cases {
        let p = s.proj().join("bad.tapeh.json");
        if needle == "UTF-8" { std::fs::write(&p, b"{\"version\": 1\xff}").unwrap(); } else { std::fs::write(&p, &text).unwrap(); }
        expect_error(&s.render(&p, "x.wav", &["--json"]), 3, "validation", needle);
    }
    // a track path escaping the project directory
    std::fs::write(s.root.join("outside.wav"), b"").unwrap();
    let p = s.project(r#"{"id": "t", "file": "../outside.wav"}"#);
    expect_error(&s.render(&p, "x.wav", &["--json"]), 3, "validation", "tracks[0].file");
    // a BOM-prefixed project (Windows PowerShell 5.1 writes one) is fine
    let p = s.proj().join("bom.tapeh.json");
    std::fs::write(&p, format!("\u{feff}{{\"version\": 1, \"sample_rate\": 48000, \"tracks\": [{t}]}}")).unwrap();
    report(&s.render(&p, "bom.wav", &["--json"]));
    // a track WAV at a rate the import path doesn't take (44.1 kHz was the example here before
    // Stage 3 added resampling on load; see resampled_tracks_render), and one that isn't a WAV
    let mut b = tapehand_wavio::encode(&WavSpec { channels: 1, sample_rate: SAMPLE_RATE, format: SampleFormat::Pcm16 }, &[0.0; 8]).unwrap();
    b[24..28].copy_from_slice(&1_000u32.to_le_bytes());
    std::fs::write(s.proj().join("audio/r1k.wav"), b).unwrap();
    let p = s.project(r#"{"id": "t", "file": "audio/r1k.wav"}"#);
    expect_error(&s.render(&p, "x.wav", &["--json"]), 3, "validation", "1000");
    std::fs::write(s.proj().join("audio/junk.wav"), b"this is not audio").unwrap();
    let p = s.project(r#"{"id": "t", "file": "audio/junk.wav"}"#);
    expect_error(&s.render(&p, "x.wav", &["--json"]), 3, "validation", "not an audio file");
    assert!(!s.root.join("x.wav").exists(), "no output on failure");
}

#[test]
fn io_errors_exit_4() {
    let s = Scratch::new("io");
    s.wav("t.wav", 1, SampleFormat::Pcm16, &sine(1000.0, -6.0, 480));
    expect_error(&s.render(&s.proj().join("missing.tapeh.json"), "x.wav", &["--json"]), 4, "io", "missing.tapeh.json");
    let p = s.project(r#"{"id": "t", "file": "audio/nope.wav"}"#);
    expect_error(&s.render(&p, "x.wav", &["--json"]), 4, "io", "nope.wav");
    let p = s.project(r#"{"id": "t", "file": "audio/t.wav"}"#);
    expect_error(&s.render(&p, "no_such_dir/x.wav", &["--json"]), 4, "io", "x.wav");
    // without --json: nothing on stdout, the message on stderr, same exit code
    let o = s.render(&s.proj().join("missing.tapeh.json"), "x.wav", &[]);
    assert_eq!(o.status.code(), Some(4));
    assert!(o.stdout.is_empty());
    assert!(String::from_utf8_lossy(&o.stderr).contains("missing.tapeh.json"));
}

/// Undo can't bring back an overwritten recording. The commands are run in the project's folder,
/// where the project's path is just its name.
#[test]
fn render_does_not_replace_what_the_project_needs() {
    let s = Scratch::new("outputs");
    s.wav("host.wav", 1, SampleFormat::F32, &sine(220.0, -12.0, FRAMES));
    s.project(r#"{"id": "host", "file": "audio/host.wav"}"#);
    std::fs::copy(s.proj().join("demo.tapeh.json"), s.proj().join("other.tapeh.json")).unwrap();
    let here = |args: &[&str]| Command::new(TAPEH).args(args).arg("--json").current_dir(s.proj()).output().unwrap();
    let files = || ["audio/host.wav", "demo.tapeh.json", "other.tapeh.json"].map(|f| std::fs::read(s.proj().join(f)).unwrap());
    let before = files();
    let (host, project) = ("is the audio file of track \"host\"; write the output to another file", "is the project file; write the output to another file");
    let mut cases = vec![
        (vec!["render", "demo.tapeh.json", "-o", "audio/host.wav"], host),
        (vec!["render", "demo.tapeh.json", "-o", "demo.tapeh.json"], project),
        (vec!["render", "demo.tapeh.json", "-o", "./audio/../audio/host.wav", "--range", "0,1000"], host),
        (vec!["op", "render", "demo.tapeh.json", "--args", r#"{"output":"audio/host.wav"}"#], host),
        (vec!["render", "demo.tapeh.json", "-o", "audio/host.wav", "--dry-run"], host),
        (vec!["render", "demo.tapeh.json", "-o", ".tapeh/x.wav"], "is in .tapeh"),
        (vec!["render", "demo.tapeh.json", "-o", "other.tapeh.json"], "is another project"),
    ];
    if cfg!(windows) { cases.push((vec!["render", "demo.tapeh.json", "-o", "./audio/../AUDIO/HOST.WAV", "--range", "0,1000"], host)); }
    for (args, what) in &cases {
        expect_error(&here(args), 2, "usage", what);
        assert_eq!(files(), before, "{args:?}");
    }
    assert!(!s.proj().join(".tapeh").exists());
    // An earlier render may be replaced.
    let r = report(&here(&["render", "demo.tapeh.json", "-o", "out/mix.wav"]));
    std::fs::write(s.proj().join("out/mix.wav"), "older").unwrap();
    assert_eq!(report(&here(&["render", "demo.tapeh.json", "-o", "out/mix.wav"]))["sha256"], r["sha256"]);
    assert!(std::fs::read(s.proj().join("out/mix.wav")).unwrap().starts_with(b"RIFF"));
    assert_eq!(files(), before);
}

/// Windows PowerShell and cmd change the quotes of JSON on the command line, so it can also come
/// from a file or from stdin.
#[test]
fn op_and_plan_read_json_from_a_file_or_stdin() {
    use std::io::Write;
    let s = Scratch::new("json-arg");
    s.wav("host.wav", 1, SampleFormat::F32, &sine(220.0, -12.0, 4800));
    let p = s.project(r#"{"id": "host", "file": "audio/host.wav"}"#);
    let p = p.to_str().unwrap();
    let run = |args: &[&str], stdin: &[u8]| {
        let mut c = Command::new(TAPEH).args(args).arg("--json").current_dir(s.root.join("cwd"))
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(stdin).unwrap();
        c.wait_with_output().unwrap()
    };
    let gain = |v: f64| format!(r#"{{"target": "mix/main/gain", "value": {v}}}"#);
    let now = || serde_json::from_str::<Value>(&std::fs::read_to_string(p).unwrap()).unwrap()["master"]["gain_db"].clone();
    report(&run(&["op", "set", p, "--args", &gain(-1.0)], b""));
    assert_eq!(now(), -1.0);
    report(&run(&["op", "set", p, "--args", "-"], format!("{}\r\n", gain(-2.0)).as_bytes()));
    assert_eq!(now(), -2.0);
    // A file's path is relative to the project's folder. `>` in Windows PowerShell writes UTF-16.
    std::fs::write(s.proj().join("set.json"), gain(-3.0)).unwrap();
    report(&run(&["op", "set", p, "--args", "set.json"], b""));
    assert_eq!(now(), -3.0);
    let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain(gain(-4.0).encode_utf16().flat_map(u16::to_le_bytes)).collect();
    std::fs::write(s.proj().join("set16.json"), utf16).unwrap();
    report(&run(&["op", "set", p, "--args", "set16.json"], b""));
    assert_eq!(now(), -4.0);
    let steps = format!(r#"[{{"op": "set", "args": {}}}]"#, gain(-5.0));
    std::fs::write(s.proj().join("steps.json"), &steps).unwrap();
    for (ops, stdin) in [("steps.json", ""), ("-", steps.as_str()), (steps.as_str(), "")] { assert_eq!(report(&run(&["plan", p, ops], stdin.as_bytes()))["steps"].as_array().map(Vec::len), Some(1), "{ops}"); }

    // What the shells make of inline JSON: the error says what to do instead.
    for broken in ["{target: mix/main/gain, value: -1}", "'{target:"] {
        expect_error(&run(&["op", "set", p, "--args", broken], b""), 2, "usage", "put the JSON in a file");
    }
    expect_error(&run(&["op", "set", p, "--args", "nope.json"], b""), 4, "io", "nope.json");
    std::fs::write(s.proj().join("latin1.json"), b"{\"target\": \"\xe9\"}").unwrap();
    expect_error(&run(&["op", "set", p, "--args", "latin1.json"], b""), 2, "usage", "not UTF-8");
    assert_eq!(now(), -4.0);
}

// ---- Stage 3: timeline edits, automation, resampling on load ----

/// Write `demo.tapeh.json` with these tracks and this timeline object.
fn project_tl(s: &Scratch, tracks: &str, timeline: &str) -> PathBuf {
    let p = s.proj().join("demo.tapeh.json");
    std::fs::write(&p, format!(r#"{{"version": 1, "sample_rate": 48000, "tracks": [{tracks}], "timeline": {timeline}}}"#)).unwrap();
    p
}

fn bits(x: &[f32]) -> Vec<u32> { x.iter().map(|v| v.to_bits()).collect() }

/// A 3 s tone at a non-integer frequency (not phase-continuous across a cut), hard right so the
/// R output is exactly the (edited) source times the fader gain. One 1 s cut; gain, glide and
/// mute automation in output time, one given as a time string.
#[test]
fn edits_and_automation_end_to_end() {
    use tapehand_engine::tapehand_core::db_to_gain;
    use tapehand_timeline::{Cut, EditList};
    let s = Scratch::new("edits");
    let (f, a) = (997.3, -6.0);
    let x = sine(f, a, 3 * 48_000);
    s.wav("t.wav", 1, SampleFormat::F32, &x);
    let track = r#"{"id": "t", "file": "audio/t.wav", "pan": 1}"#;
    let automation = r#"[
        {"target": "ch/t/main/gain", "at": "0.5s", "value_db": -6},
        {"target": "ch/t/main/gain", "at": 60000, "value_db": -20, "glide_ms": 10},
        {"target": "ch/t/main/mute", "at": 90000, "value": true}]"#;
    let render = |xfade_ms: f64, out: &str| {
        let p = project_tl(&s, track, &format!(r#"{{"edits": [{{"op": "cut", "start": 48000, "end": "00:00:02.000", "reason": "test", "by": "e2e"}}],
            "automation": {automation}, "crossfade_ms": {xfade_ms}}}"#));
        let rep = report(&s.render(&p, out, &["--json"]));
        (rep, s.read(out))
    };
    let (rep, w) = render(10.0, "edited.wav");
    // 1 s shorter; the report shows the normalized cut, the track and the automation
    assert_eq!(rep["frames"], 2 * 48_000);
    assert_eq!(rep["edits"]["cuts"], serde_json::json!([[48_000, 96_000]]));
    assert_eq!(rep["edits"]["crossfade_samples"], 480);
    assert_eq!(rep["tracks"][0]["id"], "t");
    assert_eq!(rep["tracks"][0]["source_rate"], 48_000);
    assert_eq!(rep["tracks"][0]["source_frames"], 3 * 48_000);
    assert_eq!(rep["tracks"][0]["frames"], 2 * 48_000);
    assert_eq!(rep["automation"], 3);
    assert_eq!(rep["latency_frames"], 0);
    assert_eq!(w.frames(), 2 * 48_000);
    let r = w.channel(1);
    // the expected edited source (edits are applied before any DSP)
    let xe = EditList::new(&[Cut::new(48_000, 96_000)]).apply(&x, 480);
    let (g6, g20) = (db_to_gain(-6.0), db_to_gain(-20.0));
    // gain step exactly at output sample 24000 (0.5 s)
    assert_eq!(bits(&r[..24_000]), bits(&xe[..24_000]), "unity before 0.5 s");
    assert_eq!(bits(&r[24_000..60_000]), bits(&xe[24_000..60_000].iter().map(|v| v * g6).collect::<Vec<_>>()), "-6 dB from exactly 24000");
    // glide: starts at 60000, lands on -20 dB at its 480th step (60479), then holds
    assert_eq!(r[60_479], xe[60_479] * g20);
    assert_ne!(r[60_478], xe[60_478] * g20);
    assert_eq!(bits(&r[60_479..90_000]), bits(&xe[60_479..90_000].iter().map(|v| v * g20).collect::<Vec<_>>()));
    // mute: silent from exactly 90000
    assert!(r[89_999] != 0.0 && r[90_000..].iter().all(|v| *v == 0.0));
    // No click at the join (output 48000). Threshold: the tone's own max step A*w times the
    // equal-power bound sqrt(2) plus the fade's slope (sqrt(2)*A*(w + pi/(4h)), h = 240), at the
    // -6 dB fader; the hard cut (crossfade 0) must exceed it.
    let amp = 10f64.powf(a / 20.0) * g6 as f64;
    let w_ = 2.0 * std::f64::consts::PI * f / 48_000.0;
    let threshold = std::f64::consts::SQRT_2 * amp * (w_ + std::f64::consts::PI / (4.0 * 240.0)) + 1e-6;
    let max_jump = |v: &[f32]| (47_000..49_000).map(|i| (v[i + 1] - v[i]).abs() as f64).fold(0.0, f64::max);
    let smooth = max_jump(&r);
    assert!(smooth < threshold, "10 ms crossfade: max step {smooth:.5} < {threshold:.5}");
    let (_, hard) = render(0.0, "hard.wav");
    let jump = max_jump(&hard.channel(1));
    assert!(jump > threshold, "hard cut: max step {jump:.5} > {threshold:.5} (the crossfade is what removes the click)");
    eprintln!("join at 48000: max step {smooth:.5} with 10 ms crossfade, {jump:.5} hard cut, threshold {threshold:.5}");
    // deterministic: the same project renders to the same bytes
    let (rep2, _) = render(10.0, "edited2.wav");
    assert_eq!(rep["sha256"], rep2["sha256"]);
}

#[test]
fn automation_and_edit_errors_exit_3() {
    let s = Scratch::new("autoerr");
    s.wav("t.wav", 1, SampleFormat::Pcm16, &sine(1000.0, -6.0, 48_000));
    let t = r#"{"id": "t", "file": "audio/t.wav"}"#;
    for (tl, needle) in [
        (r#"{"automation": [{"target": "ch/nobody/main/gain", "at": 0, "value_db": -6}]}"#, "no track \"nobody\""),
        (r#"{"automation": [{"target": "ch/t/main/gain", "at": 48000, "value_db": -6}]}"#, "past the end"),
        (r#"{"edits": [{"op": "cut", "start": 0, "end": 24000}], "automation": [{"target": "ch/t/main/gain", "at": 24000, "value_db": -6}]}"#, "past the end"),
        (r#"{"automation": [{"target": "ch/t/mic", "at": 0, "value": true}]}"#, "not supported"),
        (r#"{"automation": [{"target": "ch/t/main/mute", "at": 0, "value": true, "glide_ms": 5}]}"#, "can't glide"),
        (r#"{"automation": [{"target": "ch/t/main/pan", "at": 0, "value": 2}]}"#, "-1..=1"),
        (r#"{"automation": [{"target": "ch/t/main/pan", "at": 0, "value_db": 2}]}"#, "-1..=1"),
        (r#"{"automation": [{"target": "ch/t/main/gain", "at": 0, "value": true}]}"#, "value_db"),
        (r#"{"automation": [{"target": "ch/T/main/gain", "at": 0, "value_db": 0}]}"#, "not a control target"),
        (r#"{"edits": [{"op": "cut", "start": 5, "end": 5}]}"#, "edits[0]"),
        (r#"{"edits": [{"op": "cut", "start": 0, "end": "1:00:00:00"}]}"#, "invalid project file"),
        (r#"{"crossfade_ms": 5000}"#, "crossfade_ms"),
    ] {
        let p = project_tl(&s, t, tl);
        expect_error(&s.render(&p, "x.wav", &["--json"]), 3, "validation", needle);
    }
    assert!(!s.root.join("x.wav").exists(), "no output on failure");
    // every automation problem is reported at once
    let p = project_tl(&s, t, r#"{"automation": [{"target": "ch/a/main/gain", "at": 0, "value_db": 0}, {"target": "ch/b/main/gain", "at": 0, "value_db": 0}]}"#);
    let o = s.render(&p, "x.wav", &["--json"]);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let m = v["error"]["message"].as_str().unwrap();
    assert!(m.contains("automation[0]") && m.contains("automation[1]"), "{m}");
}

/// Cuts past a shorter track's end and a cut at the very start: each track is edited on its own
/// length, the render is the longest edited track.
#[test]
fn edits_apply_to_every_track() {
    let s = Scratch::new("ripple");
    s.wav("long.wav", 1, SampleFormat::F32, &sine(440.0, -12.0, 96_000));
    s.wav("short.wav", 2, SampleFormat::F32, &sine(300.0, -12.0, 2 * 30_000));
    let p = project_tl(&s, r#"{"id": "long", "file": "audio/long.wav"}, {"id": "short", "file": "audio/short.wav"}"#,
        r#"{"edits": [{"op": "cut", "start": 20000, "end": 40000}, {"op": "cut", "start": 0, "end": 1000}, {"op": "cut", "start": 39000, "end": 41000}]}"#);
    let rep = report(&s.render(&p, "r.wav", &["--json"]));
    assert_eq!(rep["edits"]["cuts"], serde_json::json!([[0, 1000], [20000, 41000]]), "normalized: sorted and merged");
    assert_eq!(rep["tracks"][0]["frames"], 96_000 - 1_000 - 21_000);
    assert_eq!(rep["tracks"][1]["frames"], 30_000 - 1_000 - 10_000, "the short track loses only what it has");
    assert_eq!(rep["frames"], 96_000 - 22_000);
}

/// A WAV at another rate: patch the rate fields of a 48 kHz file we wrote (byte rate too).
fn wav_at_rate(s: &Scratch, name: &str, channels: u16, rate: u32, samples: &[f32]) {
    let mut b = tapehand_wavio::encode(&WavSpec { channels, sample_rate: SAMPLE_RATE, format: SampleFormat::F32 }, samples).unwrap();
    b[24..28].copy_from_slice(&rate.to_le_bytes());
    b[28..32].copy_from_slice(&(rate * 4 * channels as u32).to_le_bytes());
    std::fs::write(s.proj().join("audio").join(name), b).unwrap();
}

/// 44.1 and 96 kHz tracks are resampled on load: the render works, reports the source rates,
/// keeps the tone's level and frequency, and is deterministic.
#[test]
fn resampled_tracks_render() {
    let s = Scratch::new("resample");
    let tone = |rate: u32, n: usize| -> Vec<f32> {
        (0..n).map(|i| (0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / rate as f64).sin()) as f32).collect()
    };
    wav_at_rate(&s, "a441.wav", 1, 44_100, &tone(44_100, 44_100));
    let st: Vec<f32> = tone(96_000, 96_000).into_iter().flat_map(|v| [0.0, v]).collect(); // R only
    wav_at_rate(&s, "b96.wav", 2, 96_000, &st);
    let p = s.project(r#"{"id": "a", "file": "audio/a441.wav", "pan": -1}, {"id": "b", "file": "audio/b96.wav", "pan": 1}"#);
    let r1 = report(&s.render(&p, "1.wav", &["--json"]));
    let r2 = report(&s.render(&p, "2.wav", &["--json"]));
    assert_eq!(r1["sha256"], r2["sha256"], "bit-identical across runs");
    assert_eq!(r1["tracks"][0]["source_rate"], 44_100);
    assert_eq!(r1["tracks"][0]["source_frames"], 44_100);
    assert_eq!(r1["tracks"][0]["frames"], 48_000);
    assert_eq!(r1["tracks"][1]["source_rate"], 96_000);
    assert_eq!(r1["tracks"][1]["frames"], 48_000);
    assert_eq!(r1["frames"], 48_000);
    let w = s.read("1.wav");
    for (c, name) in [(0usize, "44.1 kHz on L"), (1, "96 kHz (its R) on R")] {
        let x = w.channel(c);
        let mid = &x[4_800..43_200];
        let pk = peak(mid) as f64;
        assert!((20.0 * (pk / 0.5).log10()).abs() < 0.1, "{name}: level {pk}");
        // rising zero crossings of 1 kHz over 0.8 s
        let xings = mid.windows(2).filter(|p| p[0] < 0.0 && p[1] >= 0.0).count();
        assert!((799..=801).contains(&xings), "{name}: {xings} crossings");
    }
}

// ---- Stage 4a: the operation set from the command line ----

impl Scratch {
    fn cmd(&self, args: &[&str]) -> Output {
        let a: Vec<&std::ffi::OsStr> = args.iter().map(std::ffi::OsStr::new).collect();
        self.tapeh(&a)
    }
}

/// A shared reverb from the shell: a return bus, its insert, the sends, and what they add.
#[test]
fn a_return_bus_from_the_shell() {
    let s = Scratch::new("returns");
    s.wav("a.wav", 1, SampleFormat::F32, &sine(300.0, -14.0, 48_000));
    let p = s.proj().join("r.tapeh.json");
    let ps = p.to_str().unwrap();
    for args in [
        &["init", ps][..], &["add-track", ps, "audio/a.wav"], &["bus", ps, "add", "verb", "--return", "--gain-db", "-3"],
        &["insert", ps, "add", "verb", "reverb", "--bus", "--param", "decay=1.2"], &["insert", ps, "add", "verb", "compressor", "--bus", "--id", "c", "--param", "threshold=-40"],
        &["insert", ps, "set-param", "verb", "reverb", "size", "20", "--bus"], &["send", ps, "a", "verb", "--level-db", "-6"],
    ] {
        let mut a = args.to_vec();
        a.push("--json");
        report(&s.cmd(&a));
    }
    let saved: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
    assert_eq!(saved["buses"][0], serde_json::json!({ "id": "verb", "gain_db": -3.0, "return": true, "inserts": [
        { "id": "reverb", "kind": "reverb", "params": { "decay": 1.2, "mix": 100.0, "size": 20.0 } }, { "id": "c", "kind": "compressor", "params": { "threshold": -40.0 } }] }));
    let o = s.cmd(&["analyze", ps, "--buses", "--no-master"]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(text.contains("bus verb") && text.contains("LU against the tracks that feed it") && text.contains("c takes off"), "{text}");
    // off again: the bus is a separate mix, and its inserts can go
    report(&s.cmd(&["bus", ps, "set", "verb", "--return", "false", "--json"]));
    report(&s.cmd(&["insert", ps, "bypass", "verb", "c", "--bus", "--json"]));
    report(&s.cmd(&["insert", ps, "remove", "verb", "reverb", "--bus", "--json"]));
    let r = report(&s.cmd(&["render", ps, "-o", "out.wav", "--json"]));
    assert!(r["notes"][0].as_str().unwrap().contains("separate mixes"), "{}", r["notes"]);
    let o = s.cmd(&["insert", ps, "add", "a", "eq", "--bus"]);
    assert_eq!(o.status.code(), Some(3), "a is a track, not a bus");
}

/// A podcast set up, edited, rendered and undone entirely from the shell, JSON in and out:
/// init -> 3 tracks -> gains -> Voice Clean + Broadcast on the voices -> music ducked under the
/// voices -> a cut -> render -> undo the cut -> render: the lengths differ by the cut.
#[test]
fn podcast_setup_edit_render_undo_end_to_end() {
    let s = Scratch::new("podcast");
    let n = 3 * 48_000;
    let mut host = sine(180.0, -14.0, n);
    for (i, v) in host.iter_mut().enumerate() { if i >= n / 2 { *v = 0.0; } }
    let mut guest = sine(260.0, -14.0, n);
    for (i, v) in guest.iter_mut().enumerate() { if i < n / 2 { *v = 0.0; } }
    s.wav("host.wav", 1, SampleFormat::Pcm24, &host);
    s.wav("guest.wav", 1, SampleFormat::Pcm24, &guest);
    let music: Vec<f32> = sine(440.0, -18.0, n).into_iter().flat_map(|v| [v, v]).collect();
    s.wav("music.wav", 2, SampleFormat::F32, &music);
    let p = s.proj().join("show.tapeh.json");
    let ps = p.to_str().unwrap();

    let r = report(&s.cmd(&["init", ps, "--json"]));
    assert_eq!((r["op"].as_str(), r["written"].as_bool()), (Some("init"), Some(true)));
    for (f, role) in [("audio/host.wav", "voice"), ("audio/guest.wav", "voice"), ("audio/music.wav", "music")] {
        let r = report(&s.cmd(&["add-track", ps, f, "--role", role, "--json"]));
        assert_eq!(r["report"]["frames"], n as u64);
        assert_eq!(r["report"]["sha256"].as_str().unwrap().len(), 64);
    }
    for (t, g) in [("host", "-2"), ("guest", "-1.5"), ("music", "-8")] {
        let r = report(&s.cmd(&["set", ps, &format!("ch/{t}/main/gain"), g, "--json"]));
        assert_eq!(r["report"]["mode"], "static");
        assert_eq!(r["changes"][0]["after"].as_f64(), g.parse::<f64>().ok());
    }
    for t in ["host", "guest"] {
        report(&s.cmd(&["insert", ps, "add", t, "voice-clean", "--json"]));
        report(&s.cmd(&["insert", ps, "add", t, "broadcast", "--id", "bc", "--param", "drive=4", "--param", "output=-8", "--json"]));
    }
    let r = report(&s.cmd(&["duck", ps, "music", "--by", "host,guest", "--param", "depth=10", "--json"]));
    assert_eq!(r["report"]["by"], serde_json::json!(["host", "guest"]));
    // a dry run reports the change and writes nothing
    let before = std::fs::read(&p).unwrap();
    let r = report(&s.cmd(&["edit", ps, "cut", "1s", "1.5s", "--reason", "silence", "--dry-run", "--json"]));
    assert_eq!((r["dry_run"].as_bool(), r["written"].as_bool()), (Some(true), Some(false)));
    assert_eq!(std::fs::read(&p).unwrap(), before);
    let r = report(&s.cmd(&["edit", ps, "cut", "1s", "1.5s", "--reason", "silence", "--json"]));
    assert_eq!(r["report"]["added"], serde_json::json!([[48_000, 72_000]]));

    let cut = report(&s.cmd(&["render", ps, "-o", "cut.wav", "--json"]));
    assert_eq!(cut["frames"], (n - 24_000) as u64);
    assert_eq!(cut["ducking"]["ducked"], serde_json::json!(["music"]));
    assert!(cut["latency_frames"].as_u64().unwrap() > 0);
    let w = tapehand_wavio::read_file(s.proj().join("cut.wav")).unwrap();
    assert_eq!(w.frames(), n - 24_000);
    assert!(w.samples.iter().any(|v| *v != 0.0));

    let r = report(&s.cmd(&["undo", ps, "--json"]));
    assert_eq!(r["report"]["undone"], "edit");
    assert_eq!(r["changes"][0]["path"], "/timeline");
    let full = report(&s.cmd(&["render", ps, "-o", "full.wav", "--json"]));
    assert_eq!(full["frames"], n as u64);
    assert_eq!(full["frames"].as_u64().unwrap() - cut["frames"].as_u64().unwrap(), 24_000, "the undone cut is 0.5 s");
    // deterministic
    let again = report(&s.cmd(&["render", ps, "-o", "again.wav", "--json"]));
    assert_eq!(full["sha256"], again["sha256"]);

    // history: init isn't recorded; 3 add-track + 3 set + 4 insert + duck (the edit was undone)
    let h = report(&s.cmd(&["history", ps, "--json"]));
    assert_eq!(h["total"], 11);
    assert_eq!(h["entries"][10]["op"], "duck");
    // info, the generic op path, plan and schema
    let i = report(&s.cmd(&["info", ps, "--json"]));
    assert_eq!(i["tracks"][0]["inserts"][1]["id"], "bc");
    assert_eq!(i["problems"], serde_json::json!([]));
    let r = report(&s.cmd(&["op", "set", ps, "--args", r#"{"target": "mix/main/gain", "value": -1, "at": "2s", "glide_ms": 250}"#, "--json"]));
    assert_eq!(r["report"]["mode"], "automation");
    assert_eq!(r["report"]["at"], 96_000);
    let before = std::fs::read(&p).unwrap();
    let plan = report(&s.cmd(&["plan", ps, r#"[{"op": "edit", "args": {"action": "keep_only", "start": "0.5s", "end": "2.5s"}}, {"op": "info", "args": {"files": false}}]"#, "--json"]));
    assert_eq!(plan["changes"][0]["path"], "/timeline/edits");
    assert_eq!(std::fs::read(&p).unwrap(), before, "plan writes nothing");
    let sch = report(&s.cmd(&["schema", "--json"]));
    let names: Vec<&str> = sch["ops"].as_array().unwrap().iter().map(|o| o["name"].as_str().unwrap()).collect();
    for op in ["init", "add-track", "edit", "set", "insert", "plan", "render", "undo"] { assert!(names.contains(&op), "{op}"); }
    // the project file is the stable pretty form: rewriting it through serde changes nothing
    let text = std::fs::read_to_string(&p).unwrap();
    assert!(text.starts_with("{\n  \"version\": 1,") && text.ends_with("}\n"), "{text}");
    // errors keep their codes from the shell
    expect_error(&s.cmd(&["set", ps, "ch/nobody/main/gain", "1", "--json"]), 3, "validation", "nobody");
    expect_error(&s.cmd(&["set", ps, "ch/host/main/gain", "1", "--at", "1.5", "--json"]), 2, "usage", "ambiguous");
    expect_error(&s.cmd(&["add-track", ps, "audio/none.wav", "--json"]), 4, "io", "none.wav");
    expect_error(&s.cmd(&["init", ps, "--json"]), 3, "validation", "already exists");
}

#[test]
fn human_output_of_write_ops() {
    let s = Scratch::new("human-ops");
    s.wav("t.wav", 1, SampleFormat::Pcm16, &sine(1000.0, -20.0, 4800));
    let p = s.proj().join("h.tapeh.json");
    let ps = p.to_str().unwrap();
    assert!(s.cmd(&["init", ps]).status.success());
    assert!(s.cmd(&["add-track", ps, "audio/t.wav"]).status.success());
    let o = s.cmd(&["set", ps, "ch/t/main/gain", "-3.5"]);
    assert!(o.status.success());
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.contains("set: 1 change") && text.contains("/tracks/0/gain_db: 0.0 -> -3.5"), "{text}");
    let o = s.cmd(&["undo", ps, "--dry-run"]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("dry run: nothing written"));
}

#[test]
fn human_output_prints_notes() {
    let s = Scratch::new("human-notes");
    s.wav("host.wav", 1, SampleFormat::Pcm16, &sine(1000.0, -20.0, 2 * 48_000));
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../media/tests/data");
    std::fs::copy(data.join("stream.aac"), s.proj().join("audio/stream.aac")).unwrap();
    let p = s.proj().join("v.tapeh.json");
    let ps = p.to_str().unwrap();
    let run = |args: &[&str]| {
        let o = s.cmd(args);
        assert!(o.status.success(), "{args:?}: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    };

    // Commands without notes print none.
    assert!(!run(&["init", ps]).contains("note:"));
    assert!(!run(&["add-track", ps, "audio/host.wav", "--role", "voice"]).contains("note:"));
    assert!(!run(&["edit", ps, "cut", "0.1s", "0.2s", "--dry-run"]).contains("note:"));

    // add-track on a raw AAC file prints its encoder-delay note.
    let out = run(&["add-track", ps, "audio/stream.aac", "--role", "music"]);
    let aac_note = "note: audio/stream.aac: the file doesn't say how much silence its encoder put in front";
    assert!(out.lines().last().is_some_and(|l| l.starts_with(aac_note)), "{out}");

    assert!(!run(&["master", ps, "--length", "12s"]).contains("note:"));

    // clip past the end of the program prints both the informational note and the warning.
    let clip = run(&["clip", ps, "add", "host", "--start", "40s"]);
    let lines: Vec<&str> = clip.lines().collect();
    assert!(lines.len() >= 2, "{clip}");
    assert_eq!(lines[lines.len() - 2], "note: track \"host\" now plays only its clips (without any it plays its whole file from the start)", "{clip}");
    assert_eq!(lines[lines.len() - 1], "note: the clip runs 30.00 s past the end of the program and is cut off there", "{clip}");

    // edit on a project with a fixed length prints its sync warning, on a dry run too.
    let before = std::fs::read(&p).unwrap();
    let cut_note = "note: this project has a fixed length (a video's, say): a cut moves everything after it earlier, so it no longer lines up with the picture";
    let dry = run(&["edit", ps, "cut", "1s", "2s", "--dry-run"]);
    assert!(dry.contains("(dry run: nothing written)") && dry.lines().last() == Some(cut_note), "{dry}");
    assert_eq!(std::fs::read(&p).unwrap(), before, "dry run writes nothing");
    let cut = run(&["edit", ps, "cut", "1s", "2s"]);
    assert_eq!(cut.lines().last(), Some(cut_note), "{cut}");
    // JSON still carries the note under report.notes.
    let r = report(&s.cmd(&["edit", ps, "cut", "3s", "4s", "--dry-run", "--json"]));
    assert_eq!(r["report"]["notes"], serde_json::json!([cut_note.strip_prefix("note: ").unwrap()]));
}

// ---- Stage 4b: analyze, detect, diff, two-pass loudness, render --range, plan files ----

/// Two voices taking turns with a 2 s pause in the middle, rendered loudness-normalized;
/// analyze / detect / diff from the shell, human and JSON; a plan file relative to the project.
#[test]
fn analysis_ops_and_loudness_from_the_shell() {
    let s = Scratch::new("analysis");
    let n = 6 * 48_000;
    let burst = |f: f64, on: std::ops::Range<usize>| -> Vec<f32> {
        sine(f, -20.0, n).into_iter().enumerate().map(|(i, v)| if on.contains(&i) { v } else { 0.0 }).collect()
    };
    s.wav("host.wav", 1, SampleFormat::Pcm24, &burst(180.0, 0..2 * 48_000));
    s.wav("guest.wav", 1, SampleFormat::Pcm24, &burst(260.0, 4 * 48_000..n));
    let p = s.proj().join("show.tapeh.json");
    let ps = p.to_str().unwrap();
    report(&s.cmd(&["init", ps, "--json"]));
    for f in ["audio/host.wav", "audio/guest.wav"] { report(&s.cmd(&["add-track", ps, f, "--role", "voice", "--json"])); }
    report(&s.cmd(&["master", ps, "--target-lufs", "-16", "--json"]));

    // analyze
    let a = report(&s.cmd(&["analyze", ps, "--json"]));
    assert_eq!(a["tracks"].as_array().unwrap().len(), 2);
    assert!((a["master"]["integrated_lufs"].as_f64().unwrap() + 16.0).abs() <= 0.5, "{}", a["master"]);
    let h = s.cmd(&["analyze", ps, "--tracks", "host", "--no-master"]);
    assert!(h.status.success());
    let text = String::from_utf8_lossy(&h.stdout);
    assert!(text.starts_with("host") && text.contains("LUFS") && !text.contains("guest"), "{text}");

    // detect silence: 2..4 s; the suggested cut goes straight into plan (file relative to the
    // project directory, not the cwd)
    let d = report(&s.cmd(&["detect", ps, "silence", "--json"]));
    assert_eq!(d["regions"].as_array().unwrap().len(), 1, "{d}");
    assert_eq!(d["regions"][0]["source_start"], 2 * 48_000);
    std::fs::write(s.proj().join("cuts.json"), d["suggested_ops"].to_string()).unwrap();
    let plan = report(&s.cmd(&["plan", ps, "cuts.json", "--json"]));
    assert_eq!(plan["history_added"], 1);
    assert_eq!(plan["steps"][0]["report"]["added"][0][0], 2 * 48_000 + 12_000);
    let h = s.cmd(&["detect", ps, "silence", "--min-ms", "1000"]);
    assert!(String::from_utf8_lossy(&h.stdout).starts_with("1 silence region"), "{}", String::from_utf8_lossy(&h.stdout));
    let o = s.cmd(&["detect", ps, "level-jumps", "--json"]);
    assert_eq!(report(&o)["kind"], "level-jumps");

    // render with the loudness target, a range preview, and diff them
    let r = report(&s.cmd(&["render", ps, "-o", "full.wav", "--json"]));
    assert_eq!(r["loudness"]["pass"], true, "{}", r["loudness"]);
    let h = s.cmd(&["render", ps, "-o", "part.wav", "--range", "0:01,72000"]);
    let text = String::from_utf8_lossy(&h.stdout);
    assert!(text.contains("loudness PASS") && text.contains("range 48000..72000 of 288000 frames"), "{text}");
    assert_eq!(s.cmd(&["render", ps, "-o", "part.wav", "--range", "0:01,48000"]).status.code(), Some(2), "empty range");
    let o = s.cmd(&["render", ps, "-o", "part.wav", "--range", "0.5s,1:00.000", "--json"]);
    assert_eq!(report(&o)["range"], serde_json::json!([24_000, n]));
    let d = report(&s.cmd(&["diff", ps, "full.wav", "full.wav", "--json"]));
    assert_eq!((d["identical"].as_bool(), d["same_bytes"].as_bool()), (Some(true), Some(true)));
    let d = report(&s.cmd(&["diff", ps, "full.wav", "part.wav", "--json"]));
    assert_eq!(d["identical"], false);
    assert_eq!(d["frames_b"], (n - 24_000) as u64);
    let h = s.cmd(&["diff", ps, "full.wav", "part.wav"]);
    assert!(String::from_utf8_lossy(&h.stdout).starts_with("different: "));
    // errors: an unknown kind is a usage error, a missing file is I/O
    assert_eq!(s.cmd(&["detect", ps, "hum"]).status.code(), Some(2));
    assert_eq!(s.cmd(&["diff", ps, "full.wav", "nope.wav"]).status.code(), Some(4));
    assert_eq!(s.cmd(&["plan", ps, "missing-plan.json"]).status.code(), Some(4));
}
