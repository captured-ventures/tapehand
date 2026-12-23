//! analyze, detect and diff through the op set, on generated podcast-like material.

mod common;

use common::*;
use tapehand_ops::{apply, Ctx};
use tapehand_project::Project;
use serde_json::{json, Value};

const SR: usize = 48_000;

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

/// Speech-like noise (4 Hz syllables) inside `on` (seconds), a -75 dBFS floor elsewhere.
fn speech(seed: u32, secs: f64, on: &[(f64, f64)], db: f64) -> Vec<f32> {
    let mut nz = Noise(seed);
    let a = 10f64.powf(db / 20.0);
    (0..(secs * SR as f64) as usize)
        .map(|i| {
            let t = i as f64 / SR as f64;
            let env = if on.iter().any(|(s, e)| t >= *s && t < *e) { 0.55 + 0.45 * (2.0 * std::f64::consts::PI * 4.0 * t).sin() } else { 0.0 };
            (nz.next() * (a * env + 2e-4)) as f32
        })
        .collect()
}

fn op(ctx: &Ctx, p: &Project, name: &str, args: Value) -> Value {
    apply(ctx, p, name, args.clone()).unwrap_or_else(|e| panic!("{name} {args}: {e:?}")).report
}

/// Host and guest, each mic hearing the other 20 dB down, talking in turns with one overlap
/// (14.5..15.5 s), 0.5 s pauses between turns and a 2 s pause at the end (16..18 s).
fn two_voices(s: &Scratch) -> Project {
    let a = speech(11, 18.0, &[(0.5, 4.0), (8.0, 11.0), (14.0, 16.0)], -18.0);
    let b = speech(12, 18.0, &[(4.5, 7.5), (11.5, 13.5), (14.5, 15.5)], -18.0);
    let host: Vec<f32> = a.iter().zip(&b).map(|(x, y)| x + 0.1 * y).collect();
    let guest: Vec<f32> = b.iter().zip(&a).map(|(y, x)| y + 0.1 * x).collect();
    s.wav("host.wav", 1, &host);
    s.wav("guest.wav", 1, &guest);
    let ctx = s.ctx();
    let mut p = Project::new();
    p = step(&ctx, &p, "add-track", json!({ "file": "audio/host.wav", "role": "voice" }));
    step(&ctx, &p, "add-track", json!({ "file": "audio/guest.wav", "role": "voice" }))
}

/// Kick, hat and a chord per bar at `bpm`, 4 beats to the bar, after `lead` s of near silence.
fn beat(bpm: f64, lead: f64, secs: f64) -> Vec<f32> {
    let mut nz = Noise(5);
    let beat = 60.0 / bpm;
    (0..(secs * SR as f64) as usize)
        .map(|i| {
            let t = i as f64 / SR as f64 - lead;
            if t < 0.0 { return (nz.next() * 1e-4) as f32; }
            let (b, half) = ((t / beat) as usize, t % (beat / 2.0));
            let (on, in_bar) = (t % beat, t % (4.0 * beat));
            let tau = 2.0 * std::f64::consts::PI;
            let kick = if b % 4 == 0 || b % 4 == 2 { 0.5 * (-on / 0.08).exp() * (tau * 60.0 * on).sin() } else { 0.0 };
            let root = [110.0, 87.3, 130.8, 98.0][b / 4 % 4];
            let chord: f64 = [1.0, 1.5, 2.0, 2.5].iter().map(|k| (tau * root * k * in_bar).sin()).sum::<f64>() * 0.06 * (-in_bar / 1.5).exp();
            (kick + chord + 0.08 * (-half / 0.02).exp() * nz.next()) as f32
        })
        .collect()
}

#[test]
fn detect_loop() {
    let s = Scratch::new("an-loop");
    let ctx = s.ctx();
    s.wav("bed.wav", 1, &beat(118.6, 0.43, 16.0));
    s.wav("noise.wav", 1, &speech(3, 6.0, &[], -30.0));
    s.wav("vo.wav", 1, &speech(4, 5.0, &[(0.5, 4.5)], -18.0));
    let mut p = step(&ctx, &Project::new(), "add-track", json!({ "file": "audio/vo.wav", "role": "voice" }));
    let fails = |p: &Project, args: Value, code: u8, what: &str| {
        let e = apply(&ctx, p, "detect", args.clone()).err().unwrap_or_else(|| panic!("{args} passed"));
        assert!(e.code() == code && format!("{e:?}").contains(what), "{args}: {e:?}");
    };
    fails(&p, json!({ "kind": "loop" }), 3, "no music");
    p = step(&ctx, &p, "add-track", json!({ "file": "audio/bed.wav", "role": "music" }));

    // the music track by default, and a step that works as it is once there is a length
    let d = op(&ctx, &p, "detect", json!({ "kind": "loop" }));
    assert_eq!((&d["tracks"], &d["regions"], d["music"].as_array().unwrap().len()), (&json!(["bed"]), &json!([]), 1), "{d}");
    let m = &d["music"][0];
    assert_eq!((&m["file"], &m["tracks"], &m["beats_per_bar"]), (&json!("audio/bed.wav"), &json!(["bed"]), &json!(4)), "{m}");
    let f = |v: &Value| v.as_f64().unwrap_or_else(|| panic!("{v} in {d}"));
    let bar = 240.0 / 118.6;
    assert!((f(&m["bpm"]) - 118.6).abs() < 0.1 && (f(&m["bar_s"]) - bar).abs() < 0.002 && (f(&m["first_downbeat_s"]) - 0.43).abs() < 0.012, "{m}");
    let loops = m["loops"].as_array().unwrap();
    assert!(loops.len() <= 5 && d["total_regions"].as_u64().unwrap() >= loops.len() as u64);
    let (from, to) = (f(&loops[0]["start_s"]), f(&loops[0]["end_s"]));
    assert!(((to - from) / bar - f(&loops[0]["bars"])).abs() < 0.002 && from > 0.41, "{m}");
    let suggested = &d["suggested_ops"][0];
    assert_eq!(suggested, &json!({ "op": "clip", "args": { "action": "add", "track": "bed", "loop": { "start": loops[0]["start"], "end": loops[0]["end"] } } }));
    assert!(d["notes"].to_string().contains("no fixed length"), "{d}");
    p = step(&ctx, &p, "master", json!({ "length": "30s" }));
    let d = op(&ctx, &p, "detect", json!({ "kind": "loop", "max_regions": 1 }));
    assert!(d.get("notes").is_none_or(|n| !n.to_string().contains("no fixed length")), "{d}");
    assert_eq!((d["music"][0]["loops"].as_array().unwrap().len(), &d["regions_truncated"]), (1, &json!(true)));
    p = step(&ctx, &p, "clip", suggested["args"].clone());

    // a track with one clip: change that clip, and keep the loop's length and crossfade
    p = step(&ctx, &p, "clip", json!({ "action": "set", "track": "bed", "id": "clip-1", "loop": { "start": 0, "end": "7s", "length": "20s", "crossfade_ms": 30 } }));
    let d = op(&ctx, &p, "detect", json!({ "kind": "loop", "tracks": ["bed"] }));
    let a = &d["suggested_ops"][0]["args"];
    assert_eq!((&a["action"], &a["id"], &a["loop"]["length"], f(&a["loop"]["crossfade_ms"])), (&json!("set"), &json!("clip-1"), &json!(20 * SR), 30.0), "{d}");
    step(&ctx, &p, "clip", a.clone());

    // files need no track, and get no step; no beat is a note, not an error
    let d = op(&ctx, &p, "detect", json!({ "kind": "loop", "files": ["audio/noise.wav", "audio/bed.wav"] }));
    assert_eq!((&d["music"][0]["bpm"], &d["music"][0]["loops"], &d["tracks"], &d["suggested_ops"]), (&Value::Null, &json!([]), &json!([]), &json!([])), "{d}");
    assert!(d["notes"].to_string().contains("audio/noise.wav: no steady beat") && !d["music"][1]["bpm"].is_null(), "{d}");
    let d = op(&ctx, &p, "detect", json!({ "kind": "loop", "bpm": 59.3 }));
    assert!((f(&d["music"][0]["bpm"]) - 59.3).abs() < 0.1, "{d}");

    fails(&p, json!({ "kind": "loop", "files": ["audio/none.wav"] }), 4, "none.wav");
    fails(&p, json!({ "kind": "loop", "bpm": 0 }), 2, "bpm");
    fails(&p, json!({ "kind": "loop", "beats_per_bar": 1 }), 2, "beats_per_bar");
    fails(&p, json!({ "kind": "silence", "bpm": 120 }), 2, "kind=loop");
}

#[test]
fn analyze_tracks_master_and_crosstalk() {
    let s = Scratch::new("an-analyze");
    let mut p = two_voices(&s);
    let ctx = s.ctx();
    // a one-sided stereo file and a clipped one
    let x = speech(13, 18.0, &[(1.0, 17.0)], -20.0);
    let z = vec![0.0f32; x.len()];
    s.wav("side.wav", 2, &interleave(&x, &z));
    p = step(&ctx, &p, "add-track", json!({ "file": "audio/side.wav", "id": "side" }));
    p = step(&ctx, &p, "insert", json!({ "action": "add", "track": "host", "kind": "broadcast", "id": "bc" }));
    p = step(&ctx, &p, "master", json!({ "target_lufs": -16.0 }));
    let r = op(&ctx, &p, "analyze", json!({ "post_insert": true }));
    let t = &r["tracks"];
    assert_eq!(t.as_array().unwrap().len(), 3);
    let host = &t[0]["source"];
    assert_eq!(t[0]["channels"], 1);
    assert_eq!(host["frames"], 18 * SR as u64);
    assert!(host["integrated_lufs"].as_f64().unwrap() < -15.0);
    assert!(host["noise_floor_dbfs"].as_f64().unwrap() < -60.0);
    assert_eq!(host["near_mono"], true);
    let regions = host["activity"]["regions"].as_array().unwrap();
    assert!(regions.len() >= 3, "{regions:?}");
    assert_eq!(regions[0]["start_s"].as_f64().unwrap() * SR as f64, regions[0]["start"].as_f64().unwrap());
    assert!(t[0]["post_insert"].is_object() && t[1]["post_insert"].is_object());
    assert_eq!(t[2]["source"]["silent_channel"], "right");
    // crosstalk both ways between the voices, about -20 dB; not to/from the "other" track
    let ct = r["crosstalk"].as_array().unwrap();
    assert_eq!(ct.len(), 2);
    for c in ct {
        assert_eq!(c["detected"], true, "{c}");
        assert!((c["level_db"].as_f64().unwrap() + 20.0).abs() < 1.5, "{c}");
    }
    // the master is the normalized render
    let m = &r["master"];
    assert!((m["integrated_lufs"].as_f64().unwrap() + 16.0).abs() <= 0.5, "{m}");
    assert_eq!(m["normalization"]["pass"], true);
    // only some tracks, no master
    let r = op(&ctx, &p, "analyze", json!({ "tracks": ["guest"], "master": false }));
    assert_eq!(r["tracks"].as_array().unwrap().len(), 1);
    assert!(r.get("master").is_none() && r["crosstalk"].as_array().unwrap().is_empty());
    assert_eq!(apply(&ctx, &p, "analyze", json!({ "tracks": ["nobody"] })).err().unwrap().code(), 3);
    assert_eq!(apply(&ctx, &p, "analyze", json!({ "files": ["missing.wav"] })).err().unwrap().code(), 4);
}

#[test]
fn detect_silence_suggests_cuts_that_plan_and_apply() {
    let s = Scratch::new("an-silence");
    let mut p = two_voices(&s);
    let ctx = s.ctx();
    // an existing cut before the silences: detect reports output time and maps to source time
    p = step(&ctx, &p, "edit", json!({ "action": "cut", "start": "1s", "end": "2s" }));
    let r = op(&ctx, &p, "detect", json!({ "kind": "silence" }));
    assert_eq!(r["tracks"], json!(["host", "guest"]));
    assert_eq!((r["threshold_db"].as_f64(), r["min_ms"].as_f64(), r["keep_ms"].as_f64()), (Some(-50.0), Some(1500.0), Some(500.0)));
    let regions = r["regions"].as_array().unwrap();
    // silences >= 1.5 s: only 16..18 s (source) = 15..17 s output
    assert_eq!(regions.len(), 1, "{regions:?}");
    let g = &regions[0];
    let (os, ss) = (g["start"].as_u64().unwrap(), g["source_start"].as_u64().unwrap());
    assert_eq!(ss - os, SR as u64, "source = output + the 1 s cut before it");
    assert!((os as f64 / SR as f64 - 15.0).abs() < 0.05, "{g}");
    assert_eq!(g["end"], 17 * SR as u64);
    assert_eq!(g["source_end"], 18 * SR as u64);
    // the suggested cut keeps 250 ms each side
    let ops = r["suggested_ops"].as_array().unwrap();
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0]["op"], "edit");
    assert_eq!(ops[0]["args"]["action"], "cut");
    assert_eq!(ops[0]["args"]["start"], ss + 12_000);
    assert_eq!(ops[0]["args"]["end"], 18 * SR as u64 - 12_000);
    // plan takes them verbatim; applying them leaves no silence over min_ms
    let plan = op(&ctx, &p, "plan", json!({ "ops": r["suggested_ops"], "include_project": true }));
    assert_eq!(plan["steps"].as_array().unwrap().len(), 1);
    let mut q = p.clone();
    for o in ops { q = step(&ctx, &q, "edit", o["args"].clone()); }
    let again = op(&ctx, &q, "detect", json!({ "kind": "silence" }));
    assert!(again["regions"].as_array().unwrap().is_empty(), "{again}");
    let shorter = op(&ctx, &q, "detect", json!({ "kind": "silence", "min_ms": 400.0 }));
    let left = shorter["regions"].as_array().unwrap().iter().map(|g| g["duration_s"].as_f64().unwrap()).fold(0.0, f64::max);
    assert!(left <= 0.52, "the trimmed silence is about keep_ms long: {left}");
    // lower minimum: the 0.5 s pauses show up too
    let r = op(&ctx, &p, "detect", json!({ "kind": "silence", "min_ms": 400.0 }));
    assert!(r["regions"].as_array().unwrap().len() >= 3, "{}", r["regions"]);
    // music not looked at is named in a note
    let mut m = p.clone();
    s.wav("bed.wav", 1, &speech(14, 18.0, &[(0.0, 18.0)], -30.0));
    m = step(&ctx, &m, "add-track", json!({ "file": "audio/bed.wav", "role": "music" }));
    let r = op(&ctx, &m, "detect", json!({ "kind": "silence" }));
    assert!(r["notes"][0].as_str().unwrap().contains("bed"), "{}", r["notes"]);
    // with the bed looked at too there is no silence
    let r = op(&ctx, &m, "detect", json!({ "kind": "silence", "tracks": ["host", "guest", "bed"] }));
    assert!(r["regions"].as_array().unwrap().is_empty());
}

#[test]
fn detect_overlap_clipping_and_level_jumps() {
    let s = Scratch::new("an-detect");
    let mut p = two_voices(&s);
    let ctx = s.ctx();
    let r = op(&ctx, &p, "detect", json!({ "kind": "overlap" }));
    let regions = r["regions"].as_array().unwrap();
    assert_eq!(regions.len(), 1, "only the real overlap, not the bleed: {regions:?}");
    assert_eq!(regions[0]["tracks"], json!(["host", "guest"]));
    let (a, b) = (regions[0]["start_s"].as_f64().unwrap(), regions[0]["end_s"].as_f64().unwrap());
    assert!((a - 14.5).abs() < 0.25 && (b - 15.5).abs() < 0.25, "{a}..{b}");
    assert!(r["suggested_ops"].as_array().unwrap().is_empty());
    // clipping: a clipped track, on the source and on the master
    let mut x = speech(15, 4.0, &[(0.0, 4.0)], -6.0);
    for v in &mut x[SR..SR + 10] { *v = 1.0; }
    s.wav("clip.wav", 1, &x);
    p = step(&ctx, &p, "add-track", json!({ "file": "audio/clip.wav", "id": "clip" }));
    let r = op(&ctx, &p, "detect", json!({ "kind": "clipping", "tracks": ["clip"] }));
    let regions = r["regions"].as_array().unwrap();
    assert_eq!(regions.len(), 1, "{regions:?}");
    assert_eq!((regions[0]["start"].as_u64(), regions[0]["max_run"].as_u64(), regions[0]["clipped_samples"].as_u64()), (Some(SR as u64), Some(10), Some(20)));
    assert_eq!(regions[0]["tracks"], json!(["clip"]));
    // level jumps: the guest comes back 12 dB louder
    let mut g = speech(16, 24.0, &[(0.0, 24.0)], -30.0);
    let loud = speech(17, 24.0, &[(0.0, 24.0)], -18.0);
    g[12 * SR..].copy_from_slice(&loud[12 * SR..]);
    s.wav("jump.wav", 1, &g);
    let mut q = Project::new();
    q = step(&ctx, &q, "add-track", json!({ "file": "audio/jump.wav", "role": "voice" }));
    let r = op(&ctx, &q, "detect", json!({ "kind": "level-jumps", "master": true }));
    let regions = r["regions"].as_array().unwrap();
    assert_eq!(regions.len(), 2, "the track and the master: {regions:?}");
    for g in regions {
        assert!((g["start_s"].as_f64().unwrap() - 12.0).abs() <= 0.15, "{g}");
        assert!((g["delta_db"].as_f64().unwrap() - 12.0).abs() < 1.0, "{g}");
    }
    assert_eq!(regions.iter().filter(|g| g["master"] == true).count(), 1);
    // bad arguments
    assert_eq!(apply(&ctx, &q, "detect", json!({ "kind": "hum" })).err().unwrap().code(), 2);
    assert_eq!(apply(&ctx, &q, "detect", json!({ "kind": "clipping", "threshold_db": 3.0 })).err().unwrap().code(), 2);
    assert_eq!(apply(&ctx, &q, "detect", json!({ "kind": "silence", "min_ms": -1.0 })).err().unwrap().code(), 2);
}

#[test]
fn diff_two_renders() {
    let s = Scratch::new("an-diff");
    let mut p = two_voices(&s);
    let ctx = s.ctx();
    op(&ctx, &p, "render", json!({ "output": "a.wav" }));
    op(&ctx, &p, "render", json!({ "output": "b.wav" }));
    let d = op(&ctx, &p, "diff", json!({ "a": "a.wav", "b": "b.wav" }));
    assert_eq!((d["identical"].as_bool(), d["same_bytes"].as_bool(), d["max_abs_diff"].as_f64()), (Some(true), Some(true), Some(0.0)));
    assert_eq!(d["lufs_delta"], 0.0);
    // 2 dB louder from 9 s on
    p = step(&ctx, &p, "set", json!({ "target": "mix/main/gain", "value": 2.0, "at": "9s" }));
    op(&ctx, &p, "render", json!({ "output": "c.wav", "format": "pcm24" }));
    let d = op(&ctx, &p, "diff", json!({ "a": "a.wav", "b": "c.wav", "threshold_db": -50.0 }));
    assert_eq!(d["identical"], false);
    let regions = d["changed_regions"].as_array().unwrap();
    assert!(regions[0]["start"].as_u64().unwrap() >= 9 * SR as u64, "{regions:?}");
    let delta = d["lufs_delta"].as_f64().unwrap();
    assert!(delta > 0.3 && delta < 2.0, "{delta}");
    assert!((d["true_peak_delta"].as_f64().unwrap() - 2.0).abs() < 0.3);
    // a length difference; mono against stereo; errors
    let x = vec![0.1f32; 1000];
    s.wav("m.wav", 1, &x);
    s.wav("st.wav", 2, &interleave(&x[..900], &x[..900]));
    let d = op(&ctx, &p, "diff", json!({ "a": "audio/m.wav", "b": "audio/st.wav" }));
    assert_eq!(d["changed_regions"], json!([{ "start": 900, "end": 1000, "start_s": 900.0 / 48000.0, "end_s": 1000.0 / 48000.0 }]));
    assert_eq!(d["differing_samples"], 0);
    assert!(d["notes"][0].as_str().unwrap().contains("mono"));
    assert_eq!(apply(&ctx, &p, "diff", json!({ "a": "a.wav", "b": "nope.wav" })).err().unwrap().code(), 4);
}
