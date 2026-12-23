//! Effect returns through the op set: a bus with its own inserts, added to the main mix.

mod common;

use common::*;
use tapehand_ops::{apply, Ctx};
use tapehand_project::Project;
use serde_json::{json, Value};

const RATE: usize = 48_000;

fn report(ctx: &Ctx, p: &Project, op: &str, args: Value) -> Value { apply(ctx, p, op, args.clone()).unwrap_or_else(|e| panic!("{op} {args}: {e:?}")).report }

fn rendered(s: &Scratch, p: &Project, args: Value) -> (Value, Vec<f32>, Vec<f32>) {
    let mut a = json!({ "output": "out.wav" });
    for (k, v) in args.as_object().unwrap() { a[k] = v.clone(); }
    let r = report(&s.ctx(), p, "render", a);
    let w = tapehand_wavio::read_file(s.proj().join("out.wav")).unwrap();
    (r, w.channel(0), w.channel(1))
}

/// RMS level of `x[a..b]` (seconds), dBFS.
fn level(x: &[f32], a: f64, b: f64) -> f64 {
    let w = &x[(a * RATE as f64) as usize..(b * RATE as f64) as usize];
    10.0 * (w.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / w.len() as f64).max(1e-30).log10()
}

fn note<'a>(r: &'a Value, needle: &str) -> Option<&'a str> { r["notes"].as_array().unwrap().iter().filter_map(Value::as_str).find(|n| n.contains(needle)) }

/// `sine` of 1 s with 1 s of silence after it.
fn then_silence(f: f64, peak_db: f64) -> Vec<f32> {
    let mut x = sine(f, peak_db, RATE);
    x.resize(2 * RATE, 0.0);
    x
}

/// Tracks `a` (400 Hz) and `b` (1 kHz), each 1 s of tone and 1 s of silence.
fn two_tracks(s: &Scratch) -> Project {
    s.wav("a.wav", 1, &then_silence(400.0, -12.0));
    s.wav("b.wav", 1, &then_silence(1000.0, -12.0));
    let p = step(&s.ctx(), &Project::new(), "add-track", json!({ "file": "audio/a.wav" }));
    step(&s.ctx(), &p, "add-track", json!({ "file": "audio/b.wav" }))
}

/// With return bus `verb` and a reverb on it; no sends yet.
fn with_verb(s: &Scratch, p: &Project) -> Project {
    let p = step(&s.ctx(), p, "bus", json!({ "action": "add", "id": "verb", "return": true }));
    step(&s.ctx(), &p, "insert", json!({ "action": "add", "bus": "verb", "kind": "reverb", "params": { "decay": 0.8 } }))
}

#[test]
fn one_reverb_shared_by_two_tracks_each_by_its_send() {
    let s = Scratch::new("ret-shared");
    let ctx = s.ctx();
    let dry = two_tracks(&s);
    let (d, dl, dr) = rendered(&s, &dry, json!({}));
    let p = with_verb(&s, &dry);
    assert_eq!(p.buses[0].inserts[0].params["mix"], 100.0, "all wet on a return");
    // nobody sends yet: the same bytes, and a note
    let (r, ..) = rendered(&s, &p, json!({}));
    assert_eq!(r["sha256"], d["sha256"]);
    assert!(note(&r, "return bus \"verb\": no track sends to it").is_some(), "{}", r["notes"]);

    let p = step(&ctx, &p, "send", json!({ "track": "a", "bus": "verb", "level_db": -6 }));
    let p = step(&ctx, &p, "send", json!({ "track": "b", "bus": "verb", "level_db": -18 }));
    let (r, l, rr) = rendered(&s, &p, json!({}));
    assert_eq!(r["notes"], json!([]), "nothing to remark on");
    let (_, wl, wr) = rendered(&s, &p, json!({ "bus": "verb" }));
    // the main mix is the dry mix plus the bus as it renders on its own
    for (mix, dry, bus) in [(&l, &dl, &wl), (&rr, &dr, &wr)] {
        let off = mix.iter().zip(dry).zip(bus).map(|((m, d), b)| (m - d - b).abs()).fold(0.0, f32::max);
        assert!(off < 1e-6, "{off}");
    }
    // each track's amount is its own send level
    let alone = |x: &str, db: f64| {
        let q = step(&ctx, &p, "send", json!({ "track": if x == "a" { "b" } else { "a" }, "bus": "verb", "remove": true }));
        let q = step(&ctx, &q, "set", json!({ "target": format!("ch/{x}/send/verb/level"), "value": db }));
        level(&rendered(&s, &q, json!({ "bus": "verb" })).1, 0.5, 1.0)
    };
    for x in ["a", "b"] { assert!((alone(x, -6.0) - alone(x, -18.0) - 12.0).abs() < 0.01, "{x}"); }
    assert!(level(&l, 1.02, 1.1) > -50.0 && level(&dl, 1.02, 1.1) < -90.0);

    // the master fader and mute cover the return, and so does a bus mute
    let (_, down, _) = rendered(&s, &step(&ctx, &p, "set", json!({ "target": "mix/main/gain", "value": -10 })), json!({}));
    assert!((level(&l, 1.0, 1.5) - level(&down, 1.0, 1.5) - 10.0).abs() < 0.01);
    assert_eq!(level(&rendered(&s, &step(&ctx, &p, "set", json!({ "target": "mix/main/mute", "value": true })), json!({})).1, 0.0, 2.0), -300.0);
    assert_eq!(rendered(&s, &step(&ctx, &p, "set", json!({ "target": "bus/verb/mute", "value": true })), json!({})).0["sha256"], d["sha256"]);
    // a loudness target is met with the return in the mix
    let loud = step(&ctx, &p, "master", json!({ "target_lufs": -20 }));
    assert_eq!(rendered(&s, &loud, json!({})).0["loudness"]["pass"], true);
}

#[test]
fn analyze_measures_the_buses() {
    let s = Scratch::new("ret-analyze");
    let ctx = s.ctx();
    let p = two_tracks(&s);
    // a return without effects adds exactly the send: a known level
    let p = step(&ctx, &p, "bus", json!({ "action": "add", "id": "plain", "return": true, "gain_db": -2 }));
    let p = step(&ctx, &p, "send", json!({ "track": "a", "bus": "plain", "level_db": -10 }));
    let p = step(&ctx, &p, "bus", json!({ "action": "add", "id": "stem" }));
    let p = step(&ctx, &p, "send", json!({ "track": "b", "bus": "stem", "level_db": 0 }));
    let p = step(&ctx, &p, "insert", json!({ "action": "add", "bus": "stem", "kind": "compressor", "params": { "threshold": -22, "ratio": 2, "knee": 0, "attack": 1 } }));
    let r = report(&ctx, &p, "analyze", json!({ "buses": true, "master": false }));
    let (plain, stem) = (&r["buses"][0], &r["buses"][1]);
    assert_eq!((&plain["id"], &plain["return"], &plain["wet_lu"]), (&json!("plain"), &json!(true), &json!(-12.0)), "{plain}");
    assert!((plain["sample_peak_dbfs"].as_f64().unwrap() + 24.0).abs() < 0.05, "{plain}");
    assert_eq!((&stem["return"], stem.get("wet_lu")), (&json!(false), None));
    assert_eq!(stem["gain_reduction"][0]["max_db"], 5.0, "10 dB over at 2:1: {stem}");
    // neither the master nor the tracks that don't feed the bus change the reading
    let q = step(&ctx, &p, "set", json!({ "target": "mix/main/gain", "value": -20 }));
    let q = step(&ctx, &q, "set", json!({ "target": "ch/b/main/gain", "value": -40 }));
    let q = step(&ctx, &q, "set", json!({ "target": "mix/main/mute", "value": true, "at": 100 }));
    assert_eq!(report(&ctx, &q, "analyze", json!({ "buses": true, "master": false }))["buses"][0]["wet_lu"], -12.0);
    let r = report(&ctx, &p, "analyze", json!({ "master": false }));
    assert!(r.get("buses").is_none());
}

#[test]
fn a_ducked_track_is_ducked_on_the_return_too() {
    let s = Scratch::new("ret-duck");
    let ctx = s.ctx();
    s.wav("bed.wav", 1, &sine(440.0, -20.0, 2 * RATE));
    s.wav("vo.wav", 1, &sine(2500.0, -12.0, 2 * RATE));
    let mut p = Project::new();
    for (f, role) in [("audio/bed.wav", "music"), ("audio/vo.wav", "voice")] { p = step(&ctx, &p, "add-track", json!({ "file": f, "role": role })); }
    p = step(&ctx, &p, "duck", json!({ "track": "bed", "by": ["vo"] }));
    let plain = report(&ctx, &p, "analyze", json!({ "ducking": true, "master": false }))["ducking"]["voice_band_db"].as_f64().unwrap();
    p = with_verb(&s, &p);
    for t in ["bed", "vo"] { p = step(&ctx, &p, "send", json!({ "track": t, "bus": "verb", "level_db": 0 })); }
    let sent = report(&ctx, &p, "analyze", json!({ "ducking": true, "master": false }))["ducking"]["voice_band_db"].as_f64().unwrap();
    assert!(plain > 6.0 && (plain - sent).abs() < 1.0, "ducked by {plain} dB without the reverb, {sent} dB with it");
}

#[test]
fn what_a_return_can_get_wrong_is_noted() {
    let s = Scratch::new("ret-notes");
    let ctx = s.ctx();
    let p = with_verb(&s, &two_tracks(&s));
    let p = step(&ctx, &p, "send", json!({ "track": "a", "bus": "verb" }));
    let half = step(&ctx, &p, "insert", json!({ "action": "set_param", "bus": "verb", "id": "reverb", "param": "mix", "value": 50 }));
    assert!(note(&rendered(&s, &half, json!({})).0, "insert \"reverb\" has mix 50").is_some());
    let off = step(&ctx, &p, "insert", json!({ "action": "bypass", "bus": "verb", "id": "reverb" }));
    assert!(note(&rendered(&s, &off, json!({})).0, "no active effect").is_some());
    let early = step(&ctx, &p, "insert", json!({ "action": "add", "track": "a", "kind": "voice_clean" }));
    assert_eq!(rendered(&s, &early, json!({})).0["notes"], json!([]));
    let early = step(&ctx, &early, "send", json!({ "track": "a", "bus": "verb", "tap": "input" }));
    assert!(note(&rendered(&s, &early, json!({})).0, "track \"a\" is sent from before its inserts").is_some());
    // a separate mix is left out of the main one, a return isn't
    let apart = step(&ctx, &p, "bus", json!({ "action": "set", "id": "verb", "return": false }));
    assert!(note(&rendered(&s, &apart, json!({})).0, "what is sent to \"verb\" is not in this render").is_some());
    // the ring is cut off at the end of the file, in the main mix and in the bus on its own
    let long = step(&ctx, &p, "set", json!({ "target": "bus/verb/fx/reverb/p/decay", "value": 6 }));
    for args in [json!({}), json!({ "bus": "verb" })] {
        let r = rendered(&s, &long, args).0;
        let n = note(&r, "still sounding").unwrap_or_else(|| panic!("{}", r["notes"]));
        // counted from the end of the tone, 1 s before the end of the file
        assert!(n.contains("on bus \"verb\"") && !n.contains("track") && n.contains("5.0 s more"), "{n}");
    }
}

#[test]
fn bus_inserts_are_managed_like_a_tracks() {
    let s = Scratch::new("ret-manage");
    let ctx = s.ctx();
    let p = with_verb(&s, &two_tracks(&s));
    for (op, args) in [
        ("insert", json!({ "action": "add", "bus": "verb", "kind": "eq", "index": 0, "params": { "low_cut": 200 } })),
        ("insert", json!({ "action": "add", "bus": "verb", "kind": "delay", "params": { "mix": 40 } })),
        ("insert", json!({ "action": "set_param", "bus": "verb", "id": "reverb", "param": "size", "value": 30 })),
        ("insert", json!({ "action": "bypass", "bus": "verb", "id": "reverb" })),
        ("insert", json!({ "action": "remove", "bus": "verb", "id": "reverb" })),
        ("set", json!({ "target": "bus/verb/fx/reverb/p/decay", "value": 2.5 })),
        ("set", json!({ "target": "bus/verb/fx/reverb/bypass", "value": true })),
        ("bus", json!({ "action": "set", "id": "verb", "return": false })),
        ("bus", json!({ "action": "remove", "id": "verb" })),
    ] {
        let a = apply(&ctx, &p, op, args.clone()).unwrap_or_else(|e| panic!("{op} {args}: {e:?}"));
        let q = a.project.unwrap();
        assert_ne!(q.buses, p.buses, "{op} {args}");
        assert_eq!(step(&ctx, &q, "undo", json!({})), p, "{op} {args}: undo");
    }
    let q = step(&ctx, &p, "insert", json!({ "action": "add", "bus": "verb", "kind": "delay", "params": { "mix": 40 } }));
    assert_eq!(q.buses[0].inserts[1].params["mix"], 40.0, "a mix given is kept");
    // reported on the bus, and the same ids are free on another chain
    let r = report(&ctx, &p, "insert", json!({ "action": "add", "track": "a", "kind": "reverb" }));
    assert_eq!((&r["track"], r.get("bus"), &r["insert"]["params"]), (&json!("a"), None, &Value::Null), "a track keeps the default mix");
    let r = report(&ctx, &p, "insert", json!({ "action": "add", "bus": "verb", "kind": "reverb" }));
    assert_eq!((&r["bus"], r.get("track"), &r["id"]), (&json!("verb"), None, &json!("reverb-2")));

    let fails = |op: &str, args: Value| { let e = apply(&ctx, &p, op, args).err().unwrap(); (e.code(), format!("{e:?}")) };
    let (code, m) = fails("insert", json!({ "action": "add", "bus": "verb", "kind": "voice_clean" }));
    assert!(code == 3 && m.contains("put it on the tracks"), "{m}");
    assert_eq!(fails("insert", json!({ "action": "add", "kind": "eq" })).0, 2);
    assert_eq!(fails("insert", json!({ "action": "add", "track": "a", "bus": "verb", "kind": "eq" })).0, 2);
    assert_eq!(fails("insert", json!({ "action": "add", "bus": "nope", "kind": "eq" })).0, 3);
    assert!(fails("set", json!({ "target": "bus/verb/fx/eq/bypass", "value": true })).1.contains("bus \\\"verb\\\" has no insert"));
    assert_eq!(fails("set", json!({ "target": "bus/verb/fx/reverb/p/decay", "value": 2, "at": "1s" })).0, 2, "not automated");
}
