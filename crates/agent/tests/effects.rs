//! The effect tasks start out failing, can be solved with the ops, and their checks catch the ways
//! to get them wrong.

mod common;

use common::*;
use tapehand_agent::verify::Check;
use serde_json::{json, Value};

fn master(lufs: f64) -> (&'static str, Value) { ("master", json!({ "target_lufs": lufs, "true_peak_dbtp": -1 })) }

fn one<'a>(c: &'a [Check], name: &str) -> &'a Check { c.iter().find(|c| c.name == name).unwrap() }

#[test]
fn shared_room_task() {
    let (t, _d, p) = task("music_shared_room");
    assert_eq!(failed(&checks(&t, &p)), ["loudness", "true_peak", "shared_reverb"]);
    run(&p, vec![
        ("bus", json!({ "action": "add", "id": "room", "return": true })),
        ("insert", json!({ "action": "add", "bus": "room", "kind": "reverb", "params": { "decay": 0.9, "size": 9 } })),
        ("send", json!({ "track": "drums", "bus": "room", "level_db": -16 })),
        ("send", json!({ "track": "chords", "bus": "room", "level_db": -14 })),
        ("send", json!({ "track": "lead", "bus": "room", "level_db": -11 })),
        master(-14.0),
    ]);
    let c = checks(&t, &p);
    assert_eq!(failed(&c), Vec::<&str>::new(), "{c:#?}");
    println!("{}", one(&c, "shared_reverb").summary);
    // each way to break it
    for (steps, why) in [
        (vec![("send", json!({ "track": "lead", "bus": "room", "remove": true }))], "gets a send from each"),
        (vec![("send", json!({ "track": "bass", "bus": "room", "level_db": -14 }))], "should stay dry"),
        (vec![("insert", json!({ "action": "add", "track": "bass", "kind": "reverb" }))], "should stay dry"),
        (vec![("set", json!({ "target": "bus/room/gain", "value": 12 }))], "allowed -22 to -7"),
        (vec![("set", json!({ "target": "bus/room/gain", "value": -15 }))], "allowed -22 to -7"),
        (vec![("bus", json!({ "action": "set", "id": "room", "return": false }))], "no return bus"),
        (vec![("insert", json!({ "action": "bypass", "bus": "room", "id": "reverb" }))], "no return bus"),
    ] {
        run(&p, steps);
        let c = checks(&t, &p);
        assert_eq!(failed(&c), ["shared_reverb"], "{why}");
        assert!(one(&c, "shared_reverb").summary.contains(why), "{:?} should say {why:?}", one(&c, "shared_reverb").summary);
        run(&p, vec![("undo", json!({}))]);
    }
}

#[test]
fn wandering_level_task() {
    let (t, _d, p) = task("podcast_wandering_host");
    let c = checks(&t, &p);
    assert_eq!(failed(&c), ["loudness", "voice_range"]);
    println!("{}", one(&c, "voice_range").summary);
    // by hand, with a fader move per sentence
    let mut steps = vec![master(-16.0)];
    for (at, db) in [("4.55s", 12.0), ("8.9s", -2.0), ("13.35s", 9.0)] {
        steps.push(("set", json!({ "target": "ch/host/main/gain", "value": db, "at": at, "glide_ms": 50 })));
    }
    run(&p, steps);
    let c = checks(&t, &p);
    println!("{}", one(&c, "voice_range").measured);
    assert_eq!(failed(&c), Vec::<&str>::new(), "{c:#?}");
    // or with a compressor
    let (t, _d, p) = task("podcast_wandering_host");
    run(&p, vec![("insert", json!({ "action": "add", "track": "host", "kind": "compressor", "params": { "threshold": -36, "ratio": 5, "attack": 5, "release": 200, "makeup": 10 } })), master(-16.0)]);
    let c = checks(&t, &p);
    println!("{}", one(&c, "voice_range").measured);
    assert_eq!(failed(&c), Vec::<&str>::new(), "{c:#?}");
    // one that hardly works doesn't do
    run(&p, vec![("set", json!({ "target": "ch/host/fx/compressor/p/threshold", "value": -14 }))]);
    assert_eq!(failed(&checks(&t, &p)), ["voice_range"]);
}

#[test]
fn boxy_voice_task() {
    let (t, _d, p) = task("podcast_boxy_guest");
    let c = checks(&t, &p);
    println!("{}", one(&c, "voice_balance").measured);
    assert_eq!(failed(&c), ["loudness", "voice_balance", "resonance"]);
    run(&p, vec![("insert", json!({ "action": "add", "track": "guest", "kind": "eq", "params": { "low_cut": 90, "bell1_freq": 400, "bell1_gain": -14, "bell1_q": 3.5 } })),
        ("track", json!({ "id": "guest", "gain_db": 9 })), master(-16.0)]);
    let c = checks(&t, &p);
    println!("{}", one(&c, "voice_balance").measured);
    println!("{} {}", one(&c, "resonance").summary, one(&c, "resonance").measured);
    assert_eq!(failed(&c), Vec::<&str>::new(), "{c:#?}");
    for (param, value, why) in [("bell1_gain", -5.0, "still there"), ("bell1_freq", 700.0, "still there"), ("low_cut", 300.0, "rest of the voice changed")] {
        run(&p, vec![("set", json!({ "target": format!("ch/guest/fx/eq/p/{param}"), "value": value }))]);
        let c = checks(&t, &p);
        assert!(!one(&c, "resonance").pass, "{param}");
        assert!(one(&c, "resonance").summary.contains(why), "{param}: {}", one(&c, "resonance").summary);
        run(&p, vec![("undo", json!({}))]);
    }
}
