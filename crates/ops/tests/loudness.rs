//! Two-pass loudness normalization (spec §6.4): generated signals at several levels land within
//! ±0.5 LU of the target with true-peak under the ceiling, deterministically.

mod common;

use common::*;
use tapehand_ops::{apply, Ctx};
use tapehand_project::Project;
use serde_json::{json, Value};

const SR: usize = 48_000;

fn render(ctx: &Ctx, p: &Project, out: &str, extra: Value) -> Value {
    let mut args = json!({ "output": out });
    if let Value::Object(m) = extra { for (k, v) in m { args[k] = v; } }
    apply(ctx, p, "render", args.clone()).unwrap_or_else(|e| panic!("render {args}: {e:?}")).report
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

/// Quiet speech-like noise bursts: 4 Hz syllables, 2 s phrases with 1 s pauses, peak `db`.
fn speech(seed: u32, secs: usize, db: f64) -> Vec<f32> {
    let mut nz = Noise(seed);
    let a = 10f64.powf(db / 20.0);
    (0..secs * SR)
        .map(|i| {
            let t = i as f64 / SR as f64;
            let talking = t % 3.0 < 2.0;
            let env = if talking { 0.5 + 0.5 * (2.0 * std::f64::consts::PI * 4.0 * t).sin() } else { 0.0 };
            (nz.next() * a * env + nz.next() * 1e-4) as f32
        })
        .collect()
}

/// Loud music-like: a chord plus noise and a kick every 500 ms (peaky), near full scale.
fn music(seed: u32, secs: usize, gain: f64) -> (Vec<f32>, Vec<f32>) {
    let mut nz = Noise(seed);
    let tone = |f: f64, i: usize| (2.0 * std::f64::consts::PI * f * i as f64 / SR as f64).sin();
    (0..secs * SR)
        .map(|i| {
            let kick_t = (i % (SR / 2)) as f64 / SR as f64;
            let kick = (-kick_t * 30.0).exp() * tone(55.0, i);
            let chord = 0.25 * (tone(220.0, i) + tone(277.2, i) + tone(329.6, i));
            let l = gain * (0.45 * kick + 0.4 * chord + 0.1 * nz.next());
            let r = gain * (0.45 * kick + 0.4 * chord + 0.1 * nz.next());
            (l as f32, r as f32)
        })
        .unzip()
}

/// A one-track project around `file` with `master` settings.
fn project(s: &Scratch, file: &str, role: &str, master: Value) -> Project {
    let ctx = s.ctx();
    let mut p = Project::new();
    p = step(&ctx, &p, "add-track", json!({ "file": file, "role": role }));
    step(&ctx, &p, "master", master)
}

fn check(r: &Value, target: f64, ceiling: f64) {
    let l = &r["loudness"];
    assert_eq!(l["applied"], true, "{l}");
    let got = l["achieved_lufs"].as_f64().unwrap();
    let tp = l["achieved_true_peak_dbtp"].as_f64().unwrap();
    assert!((got - target).abs() <= 0.5, "achieved {got} vs target {target}: {l}");
    assert!(tp <= ceiling, "true peak {tp} over {ceiling}: {l}");
    assert_eq!((l["lufs_ok"].as_bool(), l["true_peak_ok"].as_bool(), l["pass"].as_bool()), (Some(true), Some(true), Some(true)), "{l}");
    assert_eq!(l["target_lufs"], target);
    eprintln!("target {target}: measured {} gain {} achieved {got} tp {tp} renders {}", l["measured_lufs"], l["gain_db"], l["renders"]);
}

#[test]
fn quiet_speech_is_raised_to_the_podcast_target() {
    let s = Scratch::new("loud-speech");
    s.wav("voice.wav", 1, &speech(1, 12, -38.0));
    let p = project(&s, "audio/voice.wav", "voice", json!({ "target_lufs": -16.0 }));
    let ctx = s.ctx();
    let r = render(&ctx, &p, "out.wav", json!({}));
    check(&r, -16.0, -1.0);
    let l = &r["loudness"];
    assert!(l["measured_lufs"].as_f64().unwrap() < -30.0 && l["gain_db"].as_f64().unwrap() > 14.0, "{l}");
    assert_eq!(l["limiter_ceiling_dbtp"], -1.0);
    // the file measures what the report says (analyze reads it back)
    let a = apply(&ctx, &p, "analyze", json!({ "tracks": [], "master": false, "files": ["out.wav"] })).unwrap().report;
    assert_eq!(a["files"][0]["analysis"]["integrated_lufs"], l["achieved_lufs"]);
    assert_eq!(a["files"][0]["analysis"]["true_peak_dbtp"], l["achieved_true_peak_dbtp"]);
    // deterministic: again, and as a dry run, the same bytes
    let r2 = render(&ctx, &p, "out2.wav", json!({}));
    assert_eq!(r["sha256"], r2["sha256"]);
    let dry = apply(&Ctx { dry_run: true, ..ctx.clone() }, &p, "render", json!({ "output": "out3.wav" })).unwrap().report;
    assert_eq!(r["sha256"], dry["sha256"]);
    assert!(!s.proj().join("out3.wav").exists());
}

#[test]
fn loud_music_is_brought_down_and_peaky_music_needs_the_limiter() {
    let s = Scratch::new("loud-music");
    // hot: pass 1 runs into the soft clip
    let (l, r) = music(2, 10, 1.6);
    s.wav("hot.wav", 2, &interleave(&l, &r));
    let p = project(&s, "audio/hot.wav", "music", json!({ "target_lufs": -14.0 }));
    let rep = render(&s.ctx(), &p, "hot-out.wav", json!({ "format": "pcm24" }));
    check(&rep, -14.0, -1.0);
    assert!(rep["loudness"]["gain_db"].as_f64().unwrap() < 0.0);
    // quiet but peaky (kicks): reaching -9 LUFS takes heavy limiting; the correction pass makes up
    let (l, r) = music(3, 10, 0.12);
    s.wav("peaky.wav", 2, &interleave(&l, &r));
    let p = project(&s, "audio/peaky.wav", "music", json!({ "target_lufs": -9.0, "true_peak_dbtp": -1.0 }));
    let rep = render(&s.ctx(), &p, "peaky-out.wav", json!({ "format": "pcm16" }));
    check(&rep, -9.0, -1.0);
    assert_eq!(rep["loudness"]["renders"], 3, "the limiter took loudness off: a correction pass ran: {}", rep["loudness"]);
    assert!(rep["clipped_samples"].as_u64().unwrap() == 0, "the limiter keeps it under the soft clip");
}

#[test]
fn ceiling_limiter_and_master_automation() {
    let s = Scratch::new("loud-auto");
    s.wav("voice.wav", 1, &speech(4, 12, -20.0));
    let ctx = s.ctx();
    // master automation dips 6 dB halfway: the normalization gain rides on top of it
    let mut p = project(&s, "audio/voice.wav", "voice", json!({ "target_lufs": -16.0, "true_peak_dbtp": -2.5, "ceiling_dbtp": -3.0 }));
    p = step(&ctx, &p, "set", json!({ "target": "mix/main/gain", "value": -6.0, "at": "6s", "glide_ms": 500 }));
    let r = render(&ctx, &p, "a.wav", json!({}));
    check(&r, -16.0, -3.0);
    assert_eq!(r["loudness"]["limiter_ceiling_dbtp"], -3.0, "the lower of the two ceilings");
    assert_eq!(r["limiter_ceiling_dbtp"], -3.0);
    // the dip is still there after normalization (the gain scaled the automation, not replaced it)
    let w = tapehand_wavio::read_file(s.proj().join("a.wav")).unwrap();
    let rms = |x: &[f32]| (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt();
    let (first, second) = (rms(&w.channel(0)[0..6 * SR]), rms(&w.channel(0)[6 * SR + SR..12 * SR]));
    let dip = 20.0 * (second / first).log10();
    assert!((dip + 6.0).abs() < 1.0, "automation dip {dip:.2} dB");
    // a ceiling above the limiter's maximum is limited at -1 (stricter), and passes
    let p = project(&s, "audio/voice.wav", "voice", json!({ "target_lufs": -16.0, "true_peak_dbtp": -0.3 }));
    let r = render(&ctx, &p, "b.wav", json!({}));
    check(&r, -16.0, -0.3);
    assert_eq!(r["loudness"]["limiter_ceiling_dbtp"], -1.0);
    assert!(r["loudness"]["note"].as_str().unwrap().contains("maximum"));
    // one below the limiter's minimum can't be met: an honest fail with a note
    let p = project(&s, "audio/voice.wav", "voice", json!({ "target_lufs": -16.0, "true_peak_dbtp": -9.0 }));
    let r = render(&ctx, &p, "c.wav", json!({}));
    let l = &r["loudness"];
    assert_eq!((l["applied"].as_bool(), l["limiter_ceiling_dbtp"].as_f64()), (Some(true), Some(-6.0)));
    assert_eq!((l["true_peak_ok"].as_bool(), l["pass"].as_bool()), (Some(false), Some(false)), "{l}");
    assert!(l["note"].as_str().unwrap().contains("may not be met"));
}

#[test]
fn not_applied_to_silence_or_buses() {
    let s = Scratch::new("loud-none");
    s.wav("voice.wav", 1, &speech(5, 4, -20.0));
    let ctx = s.ctx();
    let p = project(&s, "audio/voice.wav", "voice", json!({ "target_lufs": -16.0, "mute": true }));
    let r = render(&ctx, &p, "m.wav", json!({}));
    let l = &r["loudness"];
    assert_eq!((l["applied"].as_bool(), l["pass"].as_bool(), l["gain_db"].as_f64()), (Some(false), Some(false), Some(0.0)), "{l}");
    assert!(l["note"].as_str().unwrap().contains("-70 LUFS"));
    assert_eq!(l["renders"], 1, "the measuring pass is the render");
    let p = project(&s, "audio/voice.wav", "voice", json!({ "target_lufs": -16.0, "mute": true, "ceiling_dbtp": -2.0 }));
    let r = render(&ctx, &p, "m2.wav", json!({}));
    assert_eq!((r["loudness"]["renders"].as_u64(), r["limiter_ceiling_dbtp"].as_f64()), (Some(2), Some(-2.0)), "again with the project's limiter on");
    assert_eq!(r["peak_dbfs"], json!([null, null]));
    // a bus render: not applied
    let mut p = project(&s, "audio/voice.wav", "voice", json!({ "target_lufs": -16.0 }));
    p = step(&ctx, &p, "bus", json!({ "action": "add", "id": "mm" }));
    p = step(&ctx, &p, "send", json!({ "track": "voice", "bus": "mm" }));
    let r = render(&ctx, &p, "bus.wav", json!({ "bus": "mm" }));
    assert_eq!(r["loudness"]["applied"], false);
    assert!(r["loudness"]["note"].as_str().unwrap().contains("main mix only"));
}

#[test]
fn a_range_render_is_a_slice_of_the_full_render() {
    let s = Scratch::new("loud-range");
    s.wav("voice.wav", 1, &speech(6, 6, -30.0));
    let ctx = s.ctx();
    let p = project(&s, "audio/voice.wav", "voice", json!({ "target_lufs": -16.0 }));
    let full = render(&ctx, &p, "full.wav", json!({}));
    let part = render(&ctx, &p, "part.wav", json!({ "range": { "start": "1s", "end": 2 * SR + 17 } }));
    assert_eq!(part["range"], json!([SR, 2 * SR + 17]));
    assert_eq!(part["frames"], (SR + 17) as u64);
    assert_eq!(part["program_frames"], full["frames"]);
    assert_eq!(part["loudness"]["gain_db"], full["loudness"]["gain_db"], "the full program's gain");
    let a = tapehand_wavio::read_file(s.proj().join("full.wav")).unwrap();
    let b = tapehand_wavio::read_file(s.proj().join("part.wav")).unwrap();
    assert_eq!(b.samples, a.samples[2 * SR..2 * (2 * SR + 17)], "bit-identical slice");
    // an end past the program is cut; a start past it is an error; start >= end is a usage error
    let r = render(&ctx, &p, "tail.wav", json!({ "range": { "start": 5 * SR, "end": 100 * SR } }));
    assert_eq!(r["range"], json!([5 * SR, 6 * SR]));
    assert_eq!(apply(&ctx, &p, "render", json!({ "output": "x.wav", "range": { "start": 7 * SR, "end": 8 * SR } })).err().unwrap().code(), 3);
    assert_eq!(apply(&ctx, &p, "render", json!({ "output": "x.wav", "range": { "start": 10, "end": 10 } })).err().unwrap().code(), 2);
    assert_eq!(apply(&ctx, &p, "render", json!({ "output": "x.wav", "range": null })).unwrap().report["range"], Value::Null);
}
