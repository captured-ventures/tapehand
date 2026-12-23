//! Clips, loops, the fixed program length and the ducking measurement, through the op set.

mod common;

use common::*;
use tapehand_ops::{apply, run_file, Ctx, OpError};
use tapehand_project::Project;
use serde_json::{json, Value};

const S: usize = 48_000;

fn render(ctx: &Ctx, p: &Project, out: &str) -> Value {
    apply(ctx, p, "render", json!({ "output": out })).unwrap_or_else(|e| panic!("render: {e:?}")).report
}

fn read(s: &Scratch, out: &str) -> (Vec<f32>, Vec<f32>) {
    let w = tapehand_wavio::read_file(s.proj().join(out)).unwrap();
    (w.channel(0), w.channel(1))
}

fn report(ctx: &Ctx, p: &Project, op: &str, args: Value) -> Value {
    apply(ctx, p, op, args.clone()).unwrap_or_else(|e| panic!("{op} {args}: {e:?}")).report
}

fn fails(ctx: &Ctx, p: &Project, op: &str, args: Value, code: u8, what: &str) {
    match apply(ctx, p, op, args.clone()) {
        Ok(_) => panic!("{op} {args} should fail"),
        Err(e) => assert!(e.code() == code && e.message().contains(what), "{op} {args}: {e:?} (expected {code}, {what:?})"),
    }
}

fn close(a: &[f32], b: &[f32], eps: f32) {
    assert_eq!(a.len(), b.len());
    for (i, (x, y)) in a.iter().zip(b).enumerate() { assert!((x - y).abs() <= eps, "sample {i}: {x} vs {y}"); }
}

/// A distinguishable, non-periodic signal.
fn sweep(n: usize) -> Vec<f32> {
    (0..n).map(|i| { let t = i as f64 / S as f64; (0.4 * (std::f64::consts::TAU * (100.0 + 60.0 * t) * t).sin()) as f32 }).collect()
}

/// A track placed by `add-track start` plays exactly its file, that much later.
#[test]
fn a_placed_track_is_the_same_audio_later() {
    let s = Scratch::new("clip-place");
    s.wav("a.wav", 1, &sweep(S));
    let ctx = s.ctx();
    let plain = step(&ctx, &Project::new(), "add-track", json!({ "file": "audio/a.wav", "id": "a" }));
    let placed = step(&ctx, &Project::new(), "add-track", json!({ "file": "audio/a.wav", "id": "a", "start": "0.75s" }));
    assert_eq!(render(&ctx, &plain, "plain.wav")["frames"], S);
    assert_eq!(render(&ctx, &placed, "placed.wav")["frames"], S + 36_000);
    let (x, y) = (read(&s, "plain.wav"), read(&s, "placed.wav"));
    assert!(y.0[..36_000].iter().all(|v| *v == 0.0));
    assert_eq!(y.0[36_000..], x.0[..], "bit-identical, just later");
    // a clip at 0 over the whole file is the track without clips
    let same = step(&ctx, &Project::new(), "add-track", json!({ "file": "audio/a.wav", "id": "a", "start": 0 }));
    assert_eq!(render(&ctx, &same, "same.wav")["sha256"], render(&ctx, &plain, "plain.wav")["sha256"]);
}

/// A voiceover track with one file per line: one set of inserts and one duck key for all of them.
#[test]
fn a_track_plays_several_files() {
    let s = Scratch::new("clip-files");
    let (a, b) = (sine(300.0, -12.0, S / 2), sine(500.0, -12.0, S / 2));
    s.wav("l1.wav", 1, &a);
    s.wav("l2.wav", 2, &interleave(&b, &vec![0.0; S / 2]));
    let ctx = s.ctx();
    let p = step(&ctx, &Project::new(), "add-track", json!({ "file": "audio/l1.wav", "id": "vo", "role": "voice", "start": "1s" }));
    let r = report(&ctx, &p, "clip", json!({ "action": "add", "track": "vo", "file": "audio/l2.wav", "start": "60f@30" }));
    assert_eq!(r["clip"]["id"], "clip-2");
    assert_eq!(r["clip"]["sha256"].as_str().unwrap().len(), 64);
    assert_eq!((&r["placed"]["start"], &r["placed"]["end"]), (&json!(2 * S), &json!(2 * S + S / 2)));
    let p = step(&ctx, &p, "clip", json!({ "action": "add", "track": "vo", "file": "audio/l2.wav", "start": "60f@30" }));
    let rep = render(&ctx, &p, "vo.wav");
    assert_eq!(rep["frames"], 2 * S + S / 2);
    assert_eq!(rep["tracks"][0]["clips"].as_array().unwrap().len(), 2);
    let (l, r) = read(&s, "vo.wav");
    close(&l[S..S + S / 2], &r[S..S + S / 2], 0.0); // the mono line on both sides
    close(&l[2 * S..], &b, 1e-6);
    assert!(r[2 * S..].iter().all(|v| *v == 0.0), "the stereo line keeps its sides");
    assert!(l[S + S / 2..2 * S].iter().all(|v| *v == 0.0), "silence between them");
    // a changed clip file is noticed
    s.wav("l2.wav", 1, &sine(510.0, -12.0, S / 2));
    let rep = render(&ctx, &p, "vo.wav");
    assert_eq!(rep["tracks"][0]["changed_since_added"], true);
    assert!(rep["notes"][0].as_str().unwrap().contains("audio/l2.wav changed"), "{}", rep["notes"]);
    assert_eq!(report(&ctx, &p, "info", json!({}))["tracks"][0]["changed_since_added"], true);
}

/// The core video case: a music file with an intro looped to exactly the picture's length.
#[test]
fn music_loops_to_the_program_length() {
    let s = Scratch::new("clip-loop");
    // 4 bars of a signal that repeats every bar (0.5 s), so a loop on the bar is seamless
    let bar = S / 2;
    let one: Vec<f32> = (0..bar).map(|i| (0.3 * (std::f64::consts::TAU * 12.0 * i as f64 / bar as f64).sin() * (1.0 + (std::f64::consts::TAU * i as f64 / bar as f64).cos())) as f32).collect();
    let file: Vec<f32> = (0..4 * bar).map(|i| one[i % bar]).collect();
    s.wav("m.wav", 1, &file);
    let ctx = s.ctx();
    let p = step(&ctx, &Project::new(), "add-track", json!({ "file": "audio/m.wav", "id": "m", "role": "music" }));
    fails(&ctx, &p, "clip", json!({ "action": "add", "track": "m", "loop": {} }), 3, "length");
    let p = step(&ctx, &p, "master", json!({ "length": "300f@29.97" }));
    let len = 480_480usize; // 300 * 1601.6
    let args = json!({ "action": "add", "track": "m", "loop": { "start": "0.5s", "end": "1.5s" }, "fade_out_ms": 0 });
    let r = report(&ctx, &p, "clip", args.clone());
    assert_eq!(r["placed"]["end"], len);
    assert_eq!(r["placed"]["loop"], json!({ "start": bar, "end": 3 * bar, "period": 2 * bar, "seams": 9, "crossfade_samples": 480 }));
    let q = step(&ctx, &p, "clip", args);
    let rep = render(&ctx, &q, "loop.wav");
    assert_eq!((rep["frames"].as_u64(), rep["tail_frames"].as_u64()), (Some(len as u64), Some(0)));
    let (l, _) = read(&s, "loop.wav");
    let want: Vec<f32> = (0..len).map(|i| one[i % bar]).collect();
    close(&l, &want, 1e-5); // on the beat and at the same level through all nine seams
    // info says the same without rendering
    let i = report(&ctx, &q, "info", json!({}));
    assert_eq!((&i["output_frames"], &i["length"], &i["tracks"][0]["clips"][0]["loop"]["seams"]), (&json!(len), &json!(len), &json!(9)));
    // looped over the whole file there is nothing to crossfade with: said, not hidden
    let r = report(&ctx, &p, "clip", json!({ "action": "add", "track": "m", "loop": { "length": "5s" } }));
    assert_eq!(r["placed"]["loop"]["crossfade_samples"], 0);
    assert!(r["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().contains("its 2 seams are hard")), "{}", r["notes"]);
    assert_eq!(r["clip"]["fade_out_ms"], 5.0, "a loop ends inside the file, so it gets the edge fade");
}

#[test]
fn the_program_length_is_exact_either_way() {
    let s = Scratch::new("clip-length");
    s.wav("a.wav", 1, &sine(300.0, -12.0, S));
    let ctx = s.ctx();
    let p = step(&ctx, &Project::new(), "add-track", json!({ "file": "audio/a.wav", "id": "a" }));
    let longer = step(&ctx, &p, "master", json!({ "length": 60_001, "tail_ms": 500 }));
    let r = render(&ctx, &longer, "longer.wav");
    assert_eq!((&r["frames"], &r["tail_frames"]), (&json!(60_001), &json!(12_001)));
    assert!(r["notes"][0].as_str().unwrap().contains("tail_ms adds nothing"));
    assert!(read(&s, "longer.wav").0[S..].iter().all(|v| *v == 0.0));
    let shorter = step(&ctx, &p, "master", json!({ "length": "0.5s" }));
    let r = render(&ctx, &shorter, "shorter.wav");
    assert_eq!(r["frames"], S / 2);
    assert!(r["notes"][0].as_str().unwrap().contains("runs 0.50 s past the program length"), "{}", r["notes"]);
    // still exact with a loudness target, the limiter and a latency-reporting insert
    let q = step(&ctx, &longer, "insert", json!({ "action": "add", "track": "a", "kind": "voice_clean" }));
    let q = step(&ctx, &q, "master", json!({ "target_lufs": -16 }));
    assert_eq!(render(&ctx, &q, "full.wav")["frames"], 60_001);
    let back = step(&ctx, &longer, "master", json!({ "no_length": true, "tail_ms": 0 }));
    assert_eq!(render(&ctx, &back, "back.wav")["frames"], S);
    fails(&ctx, &p, "master", json!({ "length": 5, "no_length": true }), 2, "no_length");
}

/// Cuts are written on the timeline the clips are placed on, and ripple through a loop.
#[test]
fn cuts_ripple_through_clips() {
    let s = Scratch::new("clip-cuts");
    s.wav("a.wav", 1, &sweep(S));
    s.wav("clicks.wav", 1, &(0..S).map(|i| if i % 4800 == 0 { 0.5 } else { 0.0 }).collect::<Vec<f32>>());
    let ctx = s.ctx();
    let mut p = step(&ctx, &Project::new(), "add-track", json!({ "file": "audio/a.wav", "id": "a", "start": "2s" }));
    p = step(&ctx, &p, "add-track", json!({ "file": "audio/clicks.wav", "id": "k" }));
    p = step(&ctx, &p, "clip", json!({ "action": "add", "track": "k", "loop": { "length": "4s" }, "fade_out_ms": 0 }));
    p = step(&ctx, &p, "edit", json!({ "action": "cut", "start": "1s", "end": "1.5s" }));
    let r = render(&ctx, &p, "cut.wav");
    assert_eq!(r["frames"], 4 * S - S / 2);
    assert_eq!(r["tracks"][0]["frames"], 3 * S - S / 2);
    // with a fixed length the loop fills the program after the cut, and the cut says what it does to sync
    fails(&ctx, &p, "clip", json!({ "action": "set", "track": "k", "id": "clip-1", "loop": {} }), 3, "needs a length");
    let p = step(&ctx, &p, "master", json!({ "length": "5s" }));
    let q = step(&ctx, &p, "clip", json!({ "action": "set", "track": "k", "id": "clip-1", "loop": {} }));
    let r = render(&ctx, &q, "filled.wav");
    assert_eq!((&r["frames"], &r["tracks"][1]["frames"], &r["tail_frames"]), (&json!(5 * S), &json!(5 * S), &json!(0)));
    let r = report(&ctx, &q, "edit", json!({ "action": "cut", "start": "3s", "end": "3.1s" }));
    assert!(r["notes"][0].as_str().unwrap().contains("no longer lines up with the picture"));
}

#[test]
fn clip_actions_undo_and_errors() {
    let s = Scratch::new("clip-actions");
    s.wav("a.wav", 1, &sweep(2 * S));
    write_wav(&s.root.join("outside.wav"), 1, &sweep(S));
    let ctx = s.ctx();
    let p = step(&ctx, &Project::new(), "add-track", json!({ "file": "audio/a.wav", "id": "a" }));
    let add = report(&ctx, &p, "clip", json!({ "action": "add", "track": "a", "from": "0.5s", "to": "1s" }));
    assert_eq!((&add["clip"]["fade_in_ms"], &add["clip"]["fade_out_ms"]), (&json!(5.0), &json!(5.0)), "both edges are inside the file");
    assert!(add["notes"][0].as_str().unwrap().contains("now plays only its clips"));
    let q = step(&ctx, &p, "clip", json!({ "action": "add", "track": "a", "from": "0.5s", "to": "1s" }));
    let q2 = step(&ctx, &q, "clip", json!({ "action": "set", "track": "a", "id": "clip-1", "start": "1s", "gain_db": -6, "fade_in_ms": 0 }));
    let c = &q2.tracks[0].clips[0];
    assert_eq!((c.start, c.gain_db, c.fade_in_ms, c.fade_out_ms), (S as u64, -6.0, 0.0, 5.0));
    // undo restores the project exactly, clip by clip
    let u = step(&ctx, &q2, "undo", json!({}));
    assert_eq!(u.to_pretty_json(), q.to_pretty_json());
    assert_eq!(step(&ctx, &u, "undo", json!({})).to_pretty_json(), p.to_pretty_json());
    fails(&ctx, &q, "clip", json!({ "action": "remove", "track": "a", "id": "clip-1" }), 3, "only clip");
    assert!(step(&ctx, &q, "clip", json!({ "action": "clear", "track": "a" })).tracks[0].clips.is_empty());
    let two = step(&ctx, &q, "clip", json!({ "action": "add", "track": "a", "start": "3s", "id": "again" }));
    assert_eq!(step(&ctx, &two, "clip", json!({ "action": "remove", "track": "a", "id": "clip-1" })).tracks[0].clips[0].id, "again");
    for args in [json!({ "action": "remove", "track": "a", "id": "again" }), json!({ "action": "clear", "track": "a" })] {
        let changed = step(&ctx, &two, "clip", args.clone());
        assert_eq!(step(&ctx, &changed, "undo", json!({})).to_pretty_json(), two.to_pretty_json(), "{args}");
    }
    fails(&ctx, &two, "clip", json!({ "action": "add", "track": "a", "id": "again" }), 3, "already has a clip");
    fails(&ctx, &p, "clip", json!({ "action": "add", "track": "a", "to": "3s" }), 3, "past the end of the file");
    fails(&ctx, &p, "clip", json!({ "action": "add", "track": "a", "loop": { "end": "3s", "length": "9s" } }), 3, "loop end");
    fails(&ctx, &p, "clip", json!({ "action": "add", "track": "a", "fade_in_ms": 1500, "fade_out_ms": 1500 }), 3, "longer than the clip");
    fails(&ctx, &p, "clip", json!({ "action": "add", "track": "a", "loop": { "length": "7:00:00" } }), 3, "6 h");
    fails(&ctx, &p, "clip", json!({ "action": "add", "track": "a", "start": "2" }), 2, "ambiguous");
    fails(&ctx, &q, "clip", json!({ "action": "set", "track": "a", "id": "clip-1" }), 2, "at least one");
    fails(&ctx, &q, "clip", json!({ "action": "set", "track": "a", "id": "nope", "start": 0 }), 3, "no clip");
    fails(&ctx, &p, "clip", json!({ "action": "add", "track": "a", "file": "../outside.wav" }), 3, "outside the project directory");
    // copied in on commit, like add-track
    std::fs::write(s.file(), p.to_pretty_json()).unwrap();
    let o = run_file(&s.file(), "clip", json!({ "action": "add", "track": "a", "file": "../outside.wav", "copy": true, "start": "2s" }), false).unwrap();
    assert!(o.written && s.proj().join("audio/outside.wav").is_file());
    assert_eq!(Project::load(&s.file()).unwrap().tracks[0].clips[0].file.as_deref(), Some("audio/outside.wav"));
    assert!(matches!(run_file(&s.file(), "clip", json!({ "action": "add", "track": "a", "copy": true }), true), Err(OpError::Usage(_))));
}

/// A project whose file shrank since the clip was placed: refused with the clip's name, not a panic.
#[test]
fn a_clip_that_no_longer_fits_is_reported() {
    let s = Scratch::new("clip-shrunk");
    s.wav("a.wav", 1, &sweep(2 * S));
    let ctx = s.ctx();
    let p = step(&ctx, &Project::new(), "add-track", json!({ "file": "audio/a.wav", "id": "a" }));
    let p = step(&ctx, &p, "clip", json!({ "action": "add", "track": "a", "to": "1.5s" }));
    s.wav("a.wav", 1, &sweep(S));
    fails(&ctx, &p, "render", json!({ "output": "x.wav" }), 3, "clip \"clip-1\": to 72000 is past the end");
    let i = report(&ctx, &p, "info", json!({}));
    assert!(i["problems"][0].as_str().unwrap().contains("clip-1"), "{}", i["problems"]);
    assert_eq!(i["output_frames"], Value::Null);
}

/// The ducker is mid-side: on wide music the whole-signal figure hardly moves although the voice's
/// place in the middle is cleared, which `voice_band_db` shows.
#[test]
fn ducking_is_measured_where_the_ducker_works() {
    let s = Scratch::new("clip-ducking");
    let n = 6 * S;
    // speech-like: a 700 Hz tone in 200 ms syllables between 1 s and 5 s
    let voice: Vec<f32> = sine(700.0, -12.0, n).iter().enumerate().map(|(i, v)| if (S..5 * S).contains(&i) && (i / 4800) % 3 != 2 { *v } else { 0.0 }).collect();
    s.wav("vo.wav", 1, &voice);
    // music: a quiet centre (1 kHz) and loud sides (1.3 kHz, out of phase left to right)
    let (mid, side) = (sine(1000.0, -26.0, n), sine(1300.0, -18.0, n));
    let l: Vec<f32> = mid.iter().zip(&side).map(|(m, s)| m + s).collect();
    let r: Vec<f32> = mid.iter().zip(&side).map(|(m, s)| m - s).collect();
    s.wav("wide.wav", 2, &interleave(&l, &r));
    s.wav("mono.wav", 1, &mid);
    let ctx = s.ctx();
    let measure = |music: &str, depth: f64| {
        let mut p = step(&ctx, &Project::new(), "add-track", json!({ "file": "audio/vo.wav", "role": "voice" }));
        p = step(&ctx, &p, "add-track", json!({ "file": music, "id": "bed", "role": "music" }));
        if depth > 0.0 { p = step(&ctx, &p, "duck", json!({ "track": "bed", "by": ["vo"], "params": { "depth": depth, "hold": 300 } })); }
        report(&ctx, &p, "analyze", json!({ "tracks": [], "master": false, "ducking": true }))["ducking"].clone()
    };
    let d = measure("audio/mono.wav", 12.0);
    let (all, band) = (d["attenuation_db"].as_f64().unwrap(), d["voice_band_db"].as_f64().unwrap());
    assert!((all - band).abs() < 0.3 && all > 9.0 && all < 12.5, "mono music in the voice band: both agree: {d}");
    let d = measure("audio/wide.wav", 12.0);
    let (all, band) = (d["attenuation_db"].as_f64().unwrap(), d["voice_band_db"].as_f64().unwrap());
    assert!(all < 1.5, "the sides carry the level and aren't touched: {d}");
    assert!(band > 9.0, "the middle is cleared: {d}");
    assert!(d["speech_s"].as_f64().unwrap() > 2.0);
    let d = measure("audio/mono.wav", 0.0);
    assert_eq!((d["attenuation_db"].as_f64(), &d["not_ducked"]), (Some(0.0), &json!(["bed"])));
    // nothing to measure is null, not an error
    let p = step(&ctx, &Project::new(), "add-track", json!({ "file": "audio/vo.wav", "role": "voice" }));
    let d = report(&ctx, &p, "analyze", json!({ "tracks": [], "master": false, "ducking": true }))["ducking"].clone();
    assert_eq!(d["attenuation_db"], Value::Null);
}

/// Voice lines through the broadcast strip, over a looped bed ducked under them, normalized and to
/// the picture's length: the pieces together, twice the same bytes.
#[test]
fn a_video_mix_end_to_end() {
    let s = Scratch::new("clip-video");
    let line = |f: f64| -> Vec<f32> { sine(f, -20.0, 2 * S).iter().enumerate().map(|(i, v)| if (i / 4800) % 4 == 3 { v * 0.05 } else { *v }).collect() };
    s.wav("vo1.wav", 1, &line(180.0));
    s.wav("vo2.wav", 1, &line(220.0));
    s.wav("loop.wav", 2, &interleave(&sine(440.0, -20.0, 3 * S), &sine(441.0, -20.0, 3 * S)));
    let ctx = s.ctx();
    let mut p = Project::new();
    for (op, args) in [
        ("master", json!({ "length": "250f@25", "target_lufs": -16 })),
        ("add-track", json!({ "file": "audio/vo1.wav", "id": "vo", "role": "voice", "start": "25f@25" })),
        ("clip", json!({ "action": "add", "track": "vo", "file": "audio/vo2.wav", "start": "150f@25" })),
        ("insert", json!({ "action": "add", "track": "vo", "kind": "broadcast" })),
        ("add-track", json!({ "file": "audio/loop.wav", "id": "bed", "role": "music" })),
        ("clip", json!({ "action": "add", "track": "bed", "loop": { "start": "1s", "end": "2s" }, "fade_in_ms": 500, "fade_out_ms": 1000 })),
        ("duck", json!({ "track": "bed", "by": ["vo"], "params": { "depth": 10 } })),
    ] { p = step(&ctx, &p, op, args); }
    let a = render(&ctx, &p, "a.wav");
    assert_eq!(a["frames"], 10 * S);
    assert_eq!(a["loudness"]["pass"], true, "{}", a["loudness"]);
    assert_eq!(a["sha256"], render(&ctx, &p, "b.wav")["sha256"]);
    let m = report(&ctx, &p, "analyze", json!({ "ducking": true }));
    assert!(m["ducking"]["voice_band_db"].as_f64().unwrap() > 6.0, "{}", m["ducking"]);
    let spans: Vec<(f64, f64)> = m["tracks"][0]["source"]["activity"]["regions"].as_array().unwrap().iter().map(|r| (r["start_s"].as_f64().unwrap(), r["end_s"].as_f64().unwrap())).collect();
    assert!((spans[0].0 - 1.0).abs() < 0.05 && spans.iter().any(|(s, _)| (s - 6.0).abs() < 0.05), "the lines are where the frames put them: {spans:?}");
}
