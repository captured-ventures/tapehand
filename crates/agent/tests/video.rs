//! The video tasks start out failing, can be solved with the ops, and the video checks catch the
//! ways to get them wrong.

mod common;

use common::*;
use tapehand_agent::verify::all_pass;
use tapehand_agent::Preset;
use serde_json::{json, Value};

/// The steps every solution shares.
fn finish(bars: f64, bpm: f64, looped: bool) -> Vec<(&'static str, Value)> {
    let bar = (4.0 * 60.0 / bpm * 48_000.0) as u64;
    let music = if looped {
        json!({ "action": "add", "track": "music", "loop": { "start": 0, "end": (bars as u64) * bar }, "fade_out_ms": 1500 })
    } else {
        json!({ "action": "add", "track": "music", "to": 864_864, "fade_out_ms": 1500 })
    };
    vec![
        ("clip", music),
        ("insert", json!({ "action": "add", "track": "vo", "kind": "broadcast" })),
        ("duck", json!({ "track": "music", "by": ["vo"], "params": { "depth": 12 } })),
        ("master", json!({ "target_lufs": -14, "true_peak_dbtp": -1 })),
    ]
}

#[test]
fn looping_task() {
    let (t, _d, p) = task("video_loop_music");
    assert_eq!(t.preset, Preset::VideoMix);
    assert_eq!(failed(&checks(&t, &p)), ["loudness", "voice_strip", "music_ducked", "music_to_end"]);
    run(&p, finish(4.0, 100.0, true));
    let c = checks(&t, &p);
    assert!(all_pass(&c), "{c:#?}");
    // each way to break it is caught by its own check
    run(&p, vec![("edit", json!({ "action": "cut", "start": "6s", "end": "7s" }))]);
    assert_eq!(failed(&checks(&t, &p)), ["in_sync", "voice_starts"]);
    run(&p, vec![("undo", json!({})), ("master", json!({ "length": "19s" }))]);
    assert_eq!(failed(&checks(&t, &p)), ["length"]);
    run(&p, vec![("undo", json!({})), ("insert", json!({ "action": "bypass", "track": "vo", "id": "broadcast" }))]);
    assert_eq!(failed(&checks(&t, &p)), ["voice_strip"]);
    run(&p, vec![("undo", json!({})), ("clip", json!({ "action": "set", "track": "vo", "id": "clip-2", "start": "9s" }))]);
    assert_eq!(failed(&checks(&t, &p)), ["voice_starts"]);
    // the whole file is 4.5 bars: it fills the time but loses the beat
    run(&p, vec![("undo", json!({})), ("clip", json!({ "action": "set", "track": "music", "id": "clip-1", "loop": {} }))]);
    assert_eq!(failed(&checks(&t, &p)), ["loop_on_bar"]);
    run(&p, vec![("undo", json!({}))]);
    assert!(all_pass(&checks(&t, &p)));
}

/// The music's tempo isn't given, and it has a lead-in and an ending that must not repeat.
#[test]
fn unknown_tempo_task() {
    let (t, _d, p) = task("video_unknown_tempo");
    assert_eq!(failed(&checks(&t, &p)), ["loudness", "voice_strip", "music_ducked", "music_to_end"]);
    let bar = 240.0 / 137.0 * 48_000.0;
    let at = |bars: f64| (0.7 * 48_000.0 + bars * bar).round() as u64;
    let mut steps = finish(8.0, 137.0, true);
    steps[0].1["loop"] = json!({ "start": at(0.0), "end": at(8.0) });
    run(&p, steps);
    let c = checks(&t, &p);
    assert!(all_pass(&c), "{c:#?}");
    let set = |s: u64, e: u64| vec![("clip", json!({ "action": "set", "track": "music", "id": "clip-1", "loop": { "start": s, "end": e } }))];
    for (from, to, want) in [
        (0, at(8.0), vec!["loop_on_bar", "loop_region"]), // lead-in and all
        (0, at(8.0) - at(0.0), vec!["loop_region"]),      // whole bars, but the lead-in again
        (at(1.0), at(8.5), vec!["loop_on_bar", "loop_region"]),
        (at(1.0), at(5.0) + 480, vec!["loop_on_bar"]),    // 10 ms long
    ] {
        run(&p, set(from, to));
        assert_eq!(failed(&checks(&t, &p)), want, "{from}..{to}");
        run(&p, vec![("undo", json!({}))]);
    }
    // the same as clips one after the other instead of a loop: checked just the same
    let again = |start: u64| json!({ "action": "add", "track": "music", "start": start, "from": at(0.0), "fade_out_ms": 1500 });
    run(&p, vec![("clip", json!({ "action": "clear", "track": "music" })), ("clip", json!({ "action": "add", "track": "music", "to": at(8.0) })), ("clip", again(at(8.0)))]);
    assert_eq!(failed(&checks(&t, &p)), Vec::<&str>::new());
    run(&p, vec![("undo", json!({})), ("clip", again(at(8.0) + 960))]);
    assert_eq!(failed(&checks(&t, &p)), ["loop_on_bar"]);
}

/// Music cut out of a longer track: it stops in the middle of a bar, so nothing shows the bar.
#[test]
fn cut_music_task() {
    let (t, _d, p) = task("video_cut_music");
    assert_eq!(failed(&checks(&t, &p)), ["loudness", "voice_strip", "music_ducked", "music_to_end"]);
    let bar = 240.0 / 118.6 * 48_000.0;
    let at = |bars: f64| (0.43 * 48_000.0 + bars * bar).round() as u64;
    let mut steps = finish(4.0, 118.6, true);
    steps[0].1["loop"] = json!({ "start": at(0.0), "end": at(4.0) });
    run(&p, steps);
    let c = checks(&t, &p);
    assert!(all_pass(&c), "{c:#?}");
    // all of it, which is what a loop without a region does
    run(&p, vec![("clip", json!({ "action": "set", "track": "music", "id": "clip-1", "loop": {} }))]);
    assert_eq!(failed(&checks(&t, &p)), ["loop_on_bar", "loop_region"]);
}

/// The step `detect loop` suggests passes the checks, which know the bars from the generator and
/// share no code with it.
fn suggested_loop_passes(name: &str, bpm: f64) {
    let (t, _d, p) = task(name);
    let r = tapehand_ops::run_file(&p, "detect", json!({ "kind": "loop" }), false).unwrap().applied.report;
    // half or twice the tempo is the same music, counted differently
    let ratio = r["music"][0]["bpm"].as_f64().unwrap() / bpm;
    assert!([0.5, 1.0, 2.0].iter().any(|k| (ratio / k - 1.0).abs() < 1e-3), "{r}");
    let step = &r["suggested_ops"][0];
    assert_eq!((&step["op"], &step["args"]["track"]), (&json!("clip"), &json!("music")), "{r}");
    let mut steps = finish(1.0, bpm, true);
    steps[0].1 = step["args"].clone();
    steps[0].1["fade_out_ms"] = 1500.into();
    run(&p, steps);
    let c = checks(&t, &p);
    assert!(all_pass(&c), "{r}\n{c:#?}");
}
#[test]
fn suggested_loop_unknown_tempo() { suggested_loop_passes("video_unknown_tempo", 137.0); }
#[test]
fn suggested_loop_cut_music() { suggested_loop_passes("video_cut_music", 118.6); }
#[test]
fn suggested_loop_whole_file() { suggested_loop_passes("video_loop_music", 100.0); }

#[test]
fn placing_task() {
    let (t, _d, p) = task("video_place_voiceover");
    assert!(failed(&checks(&t, &p)).contains(&"length"));
    let mut steps = vec![
        ("master", json!({ "length": "540f@29.97" })),
        ("add-track", json!({ "file": "audio/line1.wav", "id": "vo", "role": "voice", "start": "45f@29.97" })),
        ("clip", json!({ "action": "add", "track": "vo", "file": "audio/line2.wav", "start": "210f@29.97" })),
        ("clip", json!({ "action": "add", "track": "vo", "file": "audio/line3.wav", "start": "390f@29.97" })),
    ];
    steps.extend(finish(9.0, 110.0, false));
    run(&p, steps);
    let c = checks(&t, &p);
    assert!(all_pass(&c), "{c:#?}");
}

/// On wide music the whole-signal attenuation stays small however well the voice is cleared, so
/// the check has to look where the mid-side ducker works.
#[test]
fn wide_music_task() {
    let (t, _d, p) = task("video_wide_loud_music");
    let mut steps = finish(4.0, 120.0, true);
    steps.push(("track", json!({ "id": "music", "gain_db": -6 })));
    run(&p, steps);
    let c = checks(&t, &p);
    assert!(all_pass(&c), "{c:#?}");
    let d = &c.iter().find(|c| c.name == "music_ducked").unwrap().measured;
    let (all, band) = (d["attenuation_db"].as_f64().unwrap(), d["voice_band_db"].as_f64().unwrap());
    assert!(all < 4.0 && band > 6.0, "{d}");
}
