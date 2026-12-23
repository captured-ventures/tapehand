//! The built-in effects through the op set: eq, compressor, reverb and delay on tracks, and what
//! `analyze` and `render` say about them.

mod common;

use common::*;
use tapehand_ops::{apply, Ctx};
use tapehand_project::Project;
use serde_json::{json, Value};

const RATE: usize = 48_000;

fn report(ctx: &Ctx, p: &Project, op: &str, args: Value) -> Value { apply(ctx, p, op, args.clone()).unwrap_or_else(|e| panic!("{op} {args}: {e:?}")).report }

fn rendered(s: &Scratch, ctx: &Ctx, p: &Project, args: Value) -> (Value, Vec<f32>, Vec<f32>) {
    let mut a = json!({ "output": "out.wav" });
    for (k, v) in args.as_object().unwrap() { a[k] = v.clone(); }
    let r = report(ctx, p, "render", a);
    let w = tapehand_wavio::read_file(s.proj().join("out.wav")).unwrap();
    (r, w.channel(0), w.channel(1))
}

/// RMS level of `x[a..b]` (seconds), dBFS.
fn level(x: &[f32], a: f64, b: f64) -> f64 {
    let w = &x[(a * RATE as f64) as usize..(b * RATE as f64) as usize];
    10.0 * (w.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / w.len() as f64).max(1e-30).log10()
}

fn note<'a>(r: &'a Value, needle: &str) -> Option<&'a str> { r["notes"].as_array().unwrap().iter().filter_map(Value::as_str).find(|n| n.contains(needle)) }

/// One track, `x`, called `a`.
fn one_track(s: &Scratch, x: &[f32]) -> Project {
    s.wav("a.wav", 1, x);
    step(&s.ctx(), &Project::new(), "add-track", json!({ "file": "audio/a.wav" }))
}

/// Bursts of a tone: `on` and `off` seconds, `n` times.
fn bursts(f: f64, peak_db: f64, on: f64, off: f64, n: usize) -> Vec<f32> {
    let mut x = Vec::new();
    for _ in 0..n {
        x.extend(sine(f, peak_db, (on * RATE as f64) as usize));
        x.resize(x.len() + (off * RATE as f64) as usize, 0.0);
    }
    x
}

#[test]
fn an_eq_takes_out_what_the_spectrum_shows() {
    let s = Scratch::new("fx-eq");
    let ctx = s.ctx();
    // a boomy 200 Hz under a 1 kHz tone
    let x: Vec<f32> = sine(1000.0, -20.0, 2 * RATE).iter().zip(sine(200.0, -8.0, 2 * RATE)).map(|(a, b)| a + b).collect();
    let p = one_track(&s, &x);
    let band = |a: &Value, hz: f64| a["spectrum"].as_array().unwrap().iter().find(|b| b[0] == hz).unwrap()[1].as_f64().unwrap();
    let r = report(&ctx, &p, "analyze", json!({ "spectrum": true, "post_insert": true }));
    let before = &r["tracks"][0]["source"];
    assert!((band(before, 200.0) + 11.0).abs() < 0.2 && (band(before, 1000.0) + 23.0).abs() < 0.2, "{before}");
    assert_eq!(before["spectrum"].as_array().unwrap().len(), 30);
    assert!(r["master"]["spectrum"].is_array());
    let q = step(&ctx, &p, "insert", json!({ "action": "add", "track": "a", "kind": "eq", "params": { "bell1_freq": 200, "bell1_gain": -12, "bell1_q": 2 } }));
    let r = report(&ctx, &q, "analyze", json!({ "spectrum": true, "post_insert": true, "master": false }));
    let after = &r["tracks"][0]["post_insert"];
    assert!((band(after, 200.0) + 23.0).abs() < 0.3 && (band(after, 1000.0) + 23.0).abs() < 0.3, "{after}");
    assert!(report(&ctx, &p, "analyze", json!({}))["master"].get("spectrum").is_none(), "only when asked for");
    // a flat eq changes nothing at all
    let flat = step(&ctx, &p, "insert", json!({ "action": "add", "track": "a", "kind": "eq" }));
    assert_eq!(rendered(&s, &ctx, &flat, json!({})).0["sha256"], rendered(&s, &ctx, &p, json!({})).0["sha256"]);
}

#[test]
fn a_compressor_evens_out_and_analyze_says_by_how_much() {
    let s = Scratch::new("fx-comp");
    let ctx = s.ctx();
    // a second loud, a second 15 dB quieter
    let mut x = sine(500.0, -5.0, RATE);
    x.extend(sine(500.0, -20.0, RATE));
    let p = one_track(&s, &x);
    let args = json!({ "action": "add", "track": "a", "kind": "compressor", "params": { "threshold": -20, "ratio": 4, "knee": 0, "attack": 5, "release": 50 } });
    let q = step(&ctx, &p, "insert", args);
    let (_, l, _) = rendered(&s, &ctx, &q, json!({}));
    let (loud, quiet) = (level(&l, 0.5, 0.95), level(&l, 1.5, 1.95));
    // 15 dB over at 4:1 is 3.75 dB over
    assert!((loud - quiet - 3.75).abs() < 0.2, "{loud} and {quiet} dBFS");
    let r = report(&ctx, &q, "analyze", json!({ "post_insert": true, "master": false }));
    let g = &r["tracks"][0]["gain_reduction"][0];
    assert_eq!(g["insert"], "compressor");
    assert!((g["max_db"].as_f64().unwrap() - 11.25).abs() < 0.2, "{g}");
    assert!((0.5..0.65).contains(&g["working"].as_f64().unwrap()), "{g}");
    assert!(report(&ctx, &p, "analyze", json!({ "post_insert": true }))["tracks"][0].get("gain_reduction").is_none());
}

#[test]
fn reverb_and_delay_ring_on_and_a_cut_off_ring_is_noted() {
    let s = Scratch::new("fx-ring");
    let ctx = s.ctx();
    let p = one_track(&s, &sine(500.0, -10.0, RATE));
    let verb = step(&ctx, &p, "insert", json!({ "action": "add", "track": "a", "kind": "reverb", "params": { "decay": 1.0, "predelay": 0 } }));
    let (r, ..) = rendered(&s, &ctx, &verb, json!({}));
    assert_eq!(r["frames"], RATE, "an effect doesn't change the length");
    let n = note(&r, "still sounding").expect("a note about the reverb being cut off");
    assert!(n.contains("track \"a\"") && n.contains("1.0 s more") && n.contains("tail_ms 1000"), "{n}");
    // with that tail it dies away, and there is no note
    let tail = step(&ctx, &verb, "master", json!({ "tail_ms": 1000 }));
    let (r, l, _) = rendered(&s, &ctx, &tail, json!({}));
    assert_eq!((r["frames"].as_u64(), note(&r, "still sounding")), (Some(2 * RATE as u64), None));
    assert!(level(&l, 1.05, 1.15) > -40.0 && level(&l, 1.9, 2.0) < -70.0, "{} and {}", level(&l, 1.05, 1.15), level(&l, 1.9, 2.0));
    // a program that is long enough, or a dry one, needs none
    let long = step(&ctx, &verb, "master", json!({ "length": "3s" }));
    assert_eq!(note(&rendered(&s, &ctx, &long, json!({})).0, "still sounding"), None);
    assert_eq!(note(&rendered(&s, &ctx, &p, json!({})).0, "still sounding"), None);
    let short = step(&ctx, &verb, "master", json!({ "length": "1.2s" }));
    assert!(note(&rendered(&s, &ctx, &short, json!({})).0, "still sounding").unwrap().contains("program length is fixed"));

    // echoes of one burst, half a beat apart at 120 BPM, right on time
    let mut x = bursts(1000.0, -10.0, 0.05, 0.0, 1);
    x.resize(RATE, 0.0);
    let p = one_track(&s, &x);
    let args = json!({ "action": "add", "track": "a", "kind": "delay", "params": { "time": 250, "feedback": 50, "low_cut": 20, "high_cut": 20000, "mix": 50, "ping_pong": 1 } });
    let (_, l, r) = rendered(&s, &ctx, &step(&ctx, &p, "insert", args), json!({}));
    let dry = level(&l, 0.0, 0.05);
    for (ch, other, t, down) in [(&l, &r, 0.25, 0.0), (&r, &l, 0.5, 6.02), (&l, &r, 0.75, 12.04)] {
        assert!((dry - level(ch, t, t + 0.05) - down).abs() < 0.1 && level(other, t, t + 0.05) < -90.0, "echo at {t} s");
        assert!(level(ch, t - 0.05, t - 0.001) < -90.0, "silence before {t} s");
    }
}

/// Every effect renders the same every time, and the same when automation splits its blocks.
#[test]
fn effects_are_deterministic_and_split_invariant() {
    let s = Scratch::new("fx-split");
    let ctx = s.ctx();
    let mut p = one_track(&s, &bursts(300.0, -6.0, 0.2, 0.1, 4));
    s.wav("quiet.wav", 1, &vec![0.0; RATE]);
    p = step(&ctx, &p, "add-track", json!({ "file": "audio/quiet.wav" }));
    for (kind, params) in [("eq", json!({ "low_cut": 90, "high_gain": 5 })), ("compressor", json!({ "threshold": -30 })), ("delay", json!({ "time": 77.7 })), ("reverb", json!({}))] {
        p = step(&ctx, &p, "insert", json!({ "action": "add", "track": "a", "kind": kind, "params": params }));
    }
    let (a, ..) = rendered(&s, &ctx, &p, json!({}));
    assert_eq!(a["sha256"], rendered(&s, &ctx, &p, json!({})).0["sha256"]);
    for at in [1, 777, 12_345, 40_001] { p = step(&ctx, &p, "set", json!({ "target": "ch/quiet/main/gain", "value": -3.0, "at": at })); }
    assert_eq!(a["sha256"], rendered(&s, &ctx, &p, json!({})).0["sha256"], "automation on a silent track moves nothing");
    assert_eq!(a["latency_frames"], 0);
}
