//! Renders through the op set: inserts, ducking, buses, mono modes, master settings.

mod common;

use common::*;
use tapehand_ops::{apply, Ctx};
use tapehand_project::Project;
use serde_json::{json, Value};

fn render(ctx: &Ctx, p: &Project, out: &str, extra: Value) -> Value {
    let mut args = json!({ "output": out });
    if let Value::Object(m) = extra { for (k, v) in m { args[k] = v; } }
    apply(ctx, p, "render", args.clone()).unwrap_or_else(|e| panic!("render {args}: {e:?}")).report
}

fn read(s: &Scratch, out: &str) -> (Vec<f32>, Vec<f32>) {
    let w = tapehand_wavio::read_file(s.proj().join(out)).unwrap();
    (w.channel(0), w.channel(1))
}

/// Amplitude of the `f` Hz component of `x` (Goertzel over the whole slice).
fn tone_level(x: &[f32], f: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * f / 48_000.0;
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    let c = 2.0 * w.cos();
    for v in x {
        let s0 = *v as f64 + c * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - c * s1 * s2;
    2.0 * power.sqrt() / x.len() as f64
}

fn db(x: f64) -> f64 { 20.0 * x.log10() }

#[test]
fn inserts_render_deterministically_and_report_latency() {
    let s = Scratch::new("inserts");
    let p = podcast(&s);
    let ctx = s.ctx();
    let a = render(&ctx, &p, "a.wav", json!({}));
    let b = render(&ctx, &p, "b.wav", json!({}));
    assert_eq!(a["sha256"], b["sha256"], "the same project renders bit-identically");
    assert_eq!(read(&s, "a.wav"), read(&s, "b.wav"));
    assert_eq!(a["frames"], 84_000, "2 s minus a 0.25 s cut");
    assert!(a["latency_frames"].as_u64().unwrap() >= 960, "Voice Clean's latency is compensated: {}", a["latency_frames"]);
    assert_eq!(a["tracks"][0]["inserts"], json!(["voice_clean", "bc1"]));
    assert_eq!(a["ducking"], json!({ "keys": ["host", "guest"], "ducked": ["bed"] }));
    assert!(a["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().contains("buses are separate mixes")));
    // the inserts change the sound, and bypassing them is heard
    let q = step(&ctx, &p, "insert", json!({ "action": "bypass", "track": "host", "id": "bc1" }));
    let c = render(&ctx, &q, "c.wav", json!({}));
    assert_ne!(a["sha256"], c["sha256"]);
    let c2 = render(&ctx, &q, "c2.wav", json!({}));
    assert_eq!(c["sha256"], c2["sha256"], "bypassed renders are deterministic too");
    // a broadcast parameter is applied
    let r = step(&ctx, &p, "insert", json!({ "action": "set_param", "track": "host", "id": "bc1", "param": "output", "value": -20.0 }));
    let d = render(&ctx, &r, "d.wav", json!({}));
    assert_ne!(a["sha256"], d["sha256"]);
}

/// Music (440 Hz, centred, in the voice band) with a voice (2.5 kHz) speaking from 1 s to 2 s:
/// with the music ducked by the voice, its 440 Hz level drops while the voice speaks and is
/// untouched before; the voice itself is not ducked.
#[test]
fn the_ducker_lowers_the_music_while_a_voice_speaks() {
    let s = Scratch::new("duck");
    let n = 3 * 48_000;
    let mut voice = sine(2500.0, -12.0, n);
    for (i, v) in voice.iter_mut().enumerate() { if !(48_000..96_000).contains(&i) { *v = 0.0; } }
    s.wav("voice.wav", 1, &voice);
    s.wav("music.wav", 1, &sine(440.0, -20.0, n));
    let ctx = s.ctx();
    let mut p = Project::new();
    p = step(&ctx, &p, "add-track", json!({ "file": "audio/voice.wav", "role": "voice" }));
    p = step(&ctx, &p, "add-track", json!({ "file": "audio/music.wav", "role": "music" }));
    render(&ctx, &p, "plain.wav", json!({}));
    let ducked_p = step(&ctx, &p, "duck", json!({ "track": "music", "by": ["voice"], "params": { "depth": 12.0 } }));
    let ducked = render(&ctx, &ducked_p, "ducked.wav", json!({}));
    let again = render(&ctx, &ducked_p, "again.wav", json!({}));
    assert_eq!(ducked["sha256"], again["sha256"], "ducked renders are deterministic");
    let (pl, _) = read(&s, "plain.wav");
    let (dl, _) = read(&s, "ducked.wav");
    let win = |x: &[f32], a: f64, b: f64| x[(a * 48_000.0) as usize..(b * 48_000.0) as usize].to_vec();
    // before the voice: the same
    let before = db(tone_level(&win(&dl, 0.2, 0.9), 440.0)) - db(tone_level(&win(&pl, 0.2, 0.9), 440.0));
    assert!(before.abs() < 0.05, "music changed before the voice: {before:.3} dB");
    // while the voice speaks (after the attack): clearly lower
    let during = db(tone_level(&win(&dl, 1.3, 1.9), 440.0)) - db(tone_level(&win(&pl, 1.3, 1.9), 440.0));
    assert!(during < -6.0, "music ducked by only {during:.2} dB");
    // the voice is a key: not ducked
    let voice_delta = db(tone_level(&win(&dl, 1.3, 1.9), 2500.0)) - db(tone_level(&win(&pl, 1.3, 1.9), 2500.0));
    assert!(voice_delta.abs() < 0.5, "the voice changed by {voice_delta:.2} dB");
    // after the voice stops (hold 150 ms + release 400 ms): back to the plain level
    let after = db(tone_level(&win(&dl, 2.7, 2.99), 440.0)) - db(tone_level(&win(&pl, 2.7, 2.99), 440.0));
    assert!(after.abs() < 0.1, "music still ducked after release: {after:.3} dB");
}

#[test]
fn buses_are_rendered_on_their_own_and_dont_touch_the_main_mix() {
    let s = Scratch::new("bus");
    let n = 48_000;
    s.wav("a.wav", 1, &sine(300.0, -12.0, n));
    s.wav("b.wav", 1, &sine(500.0, -12.0, n));
    let ctx = s.ctx();
    let mut p = Project::new();
    p = step(&ctx, &p, "add-track", json!({ "file": "audio/a.wav" }));
    p = step(&ctx, &p, "add-track", json!({ "file": "audio/b.wav" }));
    let main0 = render(&ctx, &p, "main0.wav", json!({}));
    p = step(&ctx, &p, "bus", json!({ "action": "add", "id": "mm" }));
    p = step(&ctx, &p, "send", json!({ "track": "a", "bus": "mm", "level_db": -6.0 }));
    let main1 = render(&ctx, &p, "main1.wav", json!({}));
    assert_eq!(main0["sha256"], main1["sha256"], "a bus and a send leave the main mix bit-identical");
    let bus = render(&ctx, &p, "bus.wav", json!({ "bus": "mm" }));
    assert_eq!(bus["mix"], "mm");
    let (l, _) = read(&s, "bus.wav");
    // only track a, 6 dB down
    let a = db(tone_level(&l[4800..], 300.0));
    let b = tone_level(&l[4800..], 500.0);
    assert!((a - (-18.0)).abs() < 0.1, "bus level {a:.2} dB");
    assert!(b < 1e-4, "track b leaked into the bus: {b}");
    let missing = apply(&ctx, &p, "render", json!({ "output": "x.wav", "bus": "nope" })).err().unwrap();
    assert_eq!(missing.code(), 3);
}

#[test]
fn mono_modes_master_and_tail() {
    let s = Scratch::new("mono");
    let n = 48_000;
    let l = sine(300.0, -12.0, n);
    s.wav("st.wav", 2, &interleave(&l, &vec![0.0; n]));
    let ctx = s.ctx();
    let mut p = Project::new();
    p = step(&ctx, &p, "add-track", json!({ "file": "audio/st.wav", "mono": "left" }));
    render(&ctx, &p, "m.wav", json!({}));
    let (ml, mr) = read(&s, "m.wav");
    assert_eq!(ml, mr, "mono left plays L on both sides");
    assert!(db(tone_level(&ml, 300.0)) > -12.1);
    // master gain -6 dB, a tail and the limiter
    p = step(&ctx, &p, "master", json!({ "gain_db": -6.0, "tail_ms": 100.0, "ceiling_dbtp": -1.0 }));
    let r = render(&ctx, &p, "g.wav", json!({}));
    assert_eq!(r["frames"], n as u64 + 4800);
    assert_eq!(r["tail_frames"], 4800);
    assert_eq!(r["limiter_ceiling_dbtp"], -1.0);
    assert_eq!(r["loudness"], Value::Null);
    let (gl, _) = read(&s, "g.wav");
    let d = db(tone_level(&gl[4800..n - 4800], 300.0)) - db(tone_level(&ml[4800..n - 4800], 300.0));
    assert!((d + 6.0).abs() < 0.05, "master gain: {d:.3} dB");
    // (Stage 4a stored the loudness target without applying it; it is applied since Stage 4b:
    // see tests/loudness.rs) with a target the master gain is replaced by the normalization
    p = step(&ctx, &p, "master", json!({ "target_lufs": -16.0 }));
    let r = render(&ctx, &p, "t.wav", json!({}));
    assert_eq!(r["loudness"]["applied"], true);
    assert_eq!(r["loudness"]["pass"], true, "{}", r["loudness"]);
    assert!((r["loudness"]["achieved_lufs"].as_f64().unwrap() + 16.0).abs() <= 0.5);
    // a render of an empty project is a validation error
    let e = apply(&ctx, &Project::new(), "render", json!({ "output": "e.wav" })).err().unwrap();
    assert_eq!(e.code(), 3);
}

#[test]
fn render_creates_missing_folders_inside_the_project_only() {
    let s = Scratch::new("folders");
    let n = SAMPLE_RATE_FRAMES / 4;
    s.wav("t.wav", 1, &sine(220.0, -12.0, n));
    let ctx = s.ctx();
    let p = step(&ctx, &Project::new(), "add-track", json!({ "file": "audio/t.wav" }));
    // A relative output in a folder that doesn't exist yet: created.
    render(&ctx, &p, "renders/2026/mix.wav", json!({}));
    assert!(s.proj().join("renders/2026/mix.wav").is_file());
    // A dry run creates nothing.
    let dry = Ctx { dry_run: true, ..s.ctx() };
    apply(&dry, &p, "render", json!({ "output": "dry/mix.wav" })).unwrap();
    assert!(!s.proj().join("dry").exists());
    // Outside the project directory (`..`, or absolute): the folder must exist.
    let e = apply(&ctx, &p, "render", json!({ "output": "../outside/mix.wav" })).err().unwrap();
    assert_eq!(e.code(), 4, "{e:?}");
    assert!(!s.root.join("outside").exists());
    let abs = s.root.join("abs").join("mix.wav");
    let e = apply(&ctx, &p, "render", json!({ "output": abs.to_string_lossy() })).err().unwrap();
    assert_eq!(e.code(), 4, "{e:?}");
    assert!(!s.root.join("abs").exists());
}

const SAMPLE_RATE_FRAMES: usize = tapehand_wavio::SAMPLE_RATE as usize;
