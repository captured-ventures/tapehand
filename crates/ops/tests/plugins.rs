//! Plugin inserts through the op set, with the plugins of `crates/test-plugin` in the real helper
//! process.

mod common;
#[path = "../../plugin-host/tests/common/mod.rs"]
mod host;

use common::*;
use host::{built, CLAP_GAIN, GAIN, MONO};
use tapehand_ops::{apply, Ctx, OpError, Plugins};
use tapehand_project::{InsertKind, Project};
use serde_json::{json, Value};

const RATE: usize = 48_000;

/// The scratch project's context with the test plugins installed, the VST3 ones.
fn ctx(s: &Scratch) -> Ctx { with(s, vec![built().folder.clone()]) }
fn with(s: &Scratch, folders: Vec<std::path::PathBuf>) -> Ctx { Ctx { plugins: Some(Plugins::new(folders, Some(built().host.clone()))), ..s.ctx() } }

fn report(ctx: &Ctx, p: &Project, op: &str, args: Value) -> Value { apply(ctx, p, op, args.clone()).unwrap_or_else(|e| panic!("{op} {args}: {e:?}")).report }
fn fails(ctx: &Ctx, p: &Project, op: &str, args: Value) -> OpError {
    match apply(ctx, p, op, args.clone()) { Err(e) => e, Ok(a) => panic!("{op} {args} worked: {}", a.report) }
}

fn rendered(s: &Scratch, ctx: &Ctx, p: &Project, args: Value) -> (Value, Vec<f32>, Vec<f32>) {
    let mut a = json!({ "output": "out.wav" });
    for (k, v) in args.as_object().unwrap() { a[k] = v.clone(); }
    let r = report(ctx, p, "render", a);
    let w = tapehand_wavio::read_file(s.proj().join("out.wav")).unwrap();
    (r, w.channel(0), w.channel(1))
}

fn peak(x: &[f32]) -> f32 { x.iter().fold(0.0, |m, v| m.max(v.abs())) }
fn notes(r: &Value) -> Vec<&str> { r["notes"].as_array().into_iter().flatten().filter_map(Value::as_str).collect() }
fn has_note(r: &Value, needle: &str) -> bool { notes(r).iter().any(|n| n.contains(needle)) }

/// One track, `a`: a tone of 0.5 s in both channels, the right one quieter.
fn one_track(s: &Scratch) -> Project {
    s.wav("a.wav", 2, &interleave(&sine(500.0, -20.0, RATE / 2), &sine(500.0, -26.0, RATE / 2)));
    step(&s.ctx(), &Project::new(), "add-track", json!({ "file": "audio/a.wav" }))
}

fn add(track: &str, plugin: &str, params: Value) -> Value { json!({ "action": "add", "track": track, "kind": "vst3", "plugin": plugin, "params": params }) }

#[test]
fn the_plugins_op_lists_them_and_the_parameters_of_one() {
    let s = Scratch::new("vst-list");
    let ctx = ctx(&s);
    let p = Project::new();
    let r = report(&ctx, &p, "plugins", json!({}));
    let names = |r: &Value| r["plugins"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(names(&r), ["Tapeh Test Gain", "Tapeh Test Mono", "Tapeh Test Synth"]);
    assert_eq!(r["plugins"][0], json!({ "kind": "vst3", "name": "Tapeh Test Gain", "vendor": "tapehand", "categories": "Fx|Dynamics", "id": GAIN }));
    assert_eq!((&r["omitted"], r["folders"].as_array().unwrap().len()), (&json!(0), 1));
    assert_eq!(names(&report(&ctx, &p, "plugins", json!({ "search": "dynamics" }))), ["Tapeh Test Gain"]);
    let r = report(&ctx, &p, "plugins", json!({ "limit": 1 }));
    assert_eq!((names(&r).len(), &r["omitted"]), (1, &json!(2)));

    let r = report(&ctx, &p, "plugins", json!({ "plugin": "tapeh test gain" }));
    assert_eq!((&r["plugin"]["name"], &r["plugin"]["version"], &r["plugin"]["latency"]), (&json!("Tapeh Test Gain"), &json!("1.2.3"), &json!(0)));
    assert!(r.get("plugins").is_none());
    let titles: Vec<&str> = r["params"].as_array().unwrap().iter().map(|p| p["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["Gain", "Look-ahead", "Fault"]);
    assert_eq!(r["params"][0], json!({ "id": 48, "title": "Gain", "default": "0.0 dB", "scale": ["-20.0 dB", "-10.0 dB", "0.0 dB", "10.0 dB", "20.0 dB"] }));
    // every setting of a switch or list
    assert_eq!(r["params"][2]["scale"], json!(["None", "Crash", "Hang", "Print", "Fail", "NaN"]));
    let r = report(&ctx, &p, "plugins", json!({ "plugin": GAIN, "search": "ahead" }));
    assert_eq!(r["params"].as_array().unwrap().len(), 1);
    let e = fails(&ctx, &p, "plugins", json!({ "plugin": "Room" }));
    assert!(e.message().contains("\"Room\" is not installed here") && e.message().contains("installed: Tapeh Test Gain, Tapeh Test Mono, Tapeh Test Synth"), "{e}");
}

#[test]
fn a_plugin_on_a_track() {
    let s = Scratch::new("vst-track");
    let ctx = ctx(&s);
    let p = one_track(&s);
    let a = apply(&ctx, &p, "insert", add("a", "Tapeh Test Gain", json!({ "gain": "-6 dB" }))).unwrap();
    assert_eq!(a.report["set"], json!([{ "id": 48, "title": "Gain", "value": 0.35, "text": "-6.0 dB" }]));
    let q = a.project.unwrap();
    let ins = &q.tracks[0].inserts[0];
    assert_eq!((ins.id.as_str(), ins.kind, ins.params.len(), ins.params["48"]), ("tapeh-test-gain", InsertKind::Vst3, 1, 0.35));
    let pl = ins.plugin.as_ref().unwrap();
    assert_eq!((pl.id.as_str(), pl.name.as_str(), pl.vendor.as_str(), pl.version.as_str()), (GAIN, "Tapeh Test Gain", "tapehand", "1.2.3"));
    // the file is called "Tapeh Test": enough to find it by, so it isn't kept
    assert_eq!(pl.file, "");
    let (_, l0, r0) = rendered(&s, &ctx, &p, json!({}));
    let (r, l, right) = rendered(&s, &ctx, &q, json!({}));
    let k = 10f32.powf(-6.0 / 20.0);
    assert!(l0.iter().zip(&l).chain(r0.iter().zip(&right)).all(|(a, b)| (a * k - b).abs() < 1e-6), "6 dB down, sample by sample");
    assert_eq!(r["plugins"], json!([{ "track": "a", "insert": "tapeh-test-gain", "kind": "vst3", "name": "Tapeh Test Gain", "vendor": "tapehand", "version": "1.2.3", "latency": 0 }]));
    assert!(has_note(&r, "went through plugins"), "{r}");
    assert_eq!(rendered(&s, &ctx, &q, json!({})).0["sha256"], r["sha256"], "this one repeats");
    assert!(report(&ctx, &p, "render", json!({ "output": "x.wav" })).get("plugins").is_none(), "nothing about plugins without one");
    // what the insert makes of the track, measured
    let m = report(&ctx, &q, "analyze", json!({ "post_insert": true, "master": false }));
    let at = |v: &Value| v["sample_peak_dbfs"].as_f64().unwrap();
    assert!((at(&m["tracks"][0]["post_insert"]) - at(&m["tracks"][0]["source"]) + 6.0).abs() < 0.01, "{m}");
    assert!(has_note(&m, "went through plugins"));
    for (args, ran) in [(json!({}), false), (json!({ "signal": "post_insert" }), true), (json!({ "master": true }), true), (json!({ "signal": "post_insert", "master": true }), true)] {
        let mut a = json!({ "kind": "silence" });
        for (k, v) in args.as_object().unwrap() { a[k] = v.clone(); }
        let r = report(&ctx, &q, "detect", a);
        assert_eq!(notes(&r).iter().filter(|n| n.contains("went through plugins")).count(), ran as usize, "{args}: {r}");
    }
    // undo takes it away again
    assert_eq!(step(&ctx, &q, "undo", json!({})), p);
}

#[test]
fn setting_parameters() {
    let s = Scratch::new("vst-set");
    let ctx = ctx(&s);
    let p = step(&ctx, &one_track(&s), "insert", json!({ "action": "add", "track": "a", "kind": "vst3", "plugin": GAIN, "id": "g" }));
    assert!(p.tracks[0].inserts[0].params.is_empty(), "what isn't set stays the plugin's default");
    let set = |param: &str, value: Value| json!({ "action": "set_param", "track": "a", "id": "g", "param": param, "value": value });
    let a = apply(&ctx, &p, "insert", set("Gain", json!("3 dB"))).unwrap();
    assert_eq!(a.report["set"][0]["text"], "3.0 dB");
    // by number, as a position; the other values stay
    let q = step(&ctx, &a.project.unwrap(), "insert", set("7", json!(0.5)));
    assert_eq!(q.tracks[0].inserts[0].params, [("48".to_string(), 0.575), ("7".to_string(), 0.5)].into());
    // the same through its address, which is by number afterwards
    let a = apply(&ctx, &q, "set", json!({ "target": "ch/a/fx/g/p/gain", "value": "-20" })).unwrap();
    assert_eq!((&a.report["target"], &a.report["before"], &a.report["value"], &a.report["text"]), (&json!("ch/a/fx/g/p/48"), &json!(0.575), &json!(0.0), &json!("Gain: -20.0 dB")));
    assert_eq!(a.project.unwrap().tracks[0].inserts[0].params["48"], 0.0);

    let e = fails(&ctx, &q, "insert", set("Gain", json!(-6)));
    assert!(e.code() == 2 && e.message().contains("-6 is outside 0..=1") && e.message().contains("0.25 is \"-10.0 dB\""), "{e}");
    let e = fails(&ctx, &q, "insert", set("Gain", json!("loud")));
    assert!(e.message().contains("can't be set to \"loud\"") && e.message().contains("1 is \"20.0 dB\""), "{e}");
    let e = fails(&ctx, &q, "insert", set("Gian", json!(0.5)));
    assert!(e.message().contains("no parameter \"Gian\" (it has \"Gain\", \"Look-ahead\", \"Fault\""), "{e}");
    let e = fails(&ctx, &q, "set", json!({ "target": "ch/a/fx/g/p/48", "value": 0.5, "at": "0.1s" }));
    assert!(e.message().contains("can't be automated"), "{e}");
    // text is for plugins
    let e = fails(&ctx, &q, "insert", json!({ "action": "add", "track": "a", "kind": "eq", "params": { "bell1_gain": "-3 dB" } }));
    assert!(e.message().contains("bell1_gain takes a number, not \"-3 dB\""), "{e}");
    let e = fails(&ctx, &q, "insert", json!({ "action": "add", "track": "a", "kind": "eq", "params": { "bell1_gain": true } }));
    assert!(e.message().contains("a number"), "{e}");
}

#[test]
fn what_cannot_be_added() {
    let s = Scratch::new("vst-refused");
    let ctx = ctx(&s);
    let p = one_track(&s);
    let e = |args: Value, want: &str| {
        let e = fails(&ctx, &p, "insert", args.clone());
        assert!(e.message().contains(want), "{args}: {e}");
    };
    e(json!({ "action": "add", "track": "a", "kind": "vst3" }), "kind vst3 needs plugin");
    e(json!({ "action": "add", "track": "a", "kind": "eq", "plugin": "Tapeh Test Gain" }), "plugin and preset are for kinds vst3 and clap, not eq");
    e(add("a", "Tapeh Test Synth", json!({})), "only effects can be inserts");
    e(add("a", "Room", json!({})), "is not installed here");
    // never by path
    e(add("a", &built().bundle.display().to_string(), json!({})), "is not installed here");
    e(json!({ "action": "add", "track": "a", "kind": "vst3", "plugin": GAIN, "preset": "../x.vstpreset" }), "in the project directory");
    e(json!({ "action": "add", "track": "a", "kind": "vst3", "plugin": GAIN, "preset": "x.vstpreset" }), "there is no file");
    let bus = step(&ctx, &p, "bus", json!({ "action": "add", "id": "verb", "return": true }));
    let late = fails(&ctx, &bus, "insert", json!({ "action": "add", "bus": "verb", "kind": "vst3", "plugin": GAIN, "params": { "Look-ahead": 0.1 } }));
    assert!(late.message().contains("delays the sound by 100 samples") && late.message().contains("not compensated on a bus"), "{late}");
}

#[test]
fn plugins_run_only_where_they_are_allowed() {
    let s = Scratch::new("vst-off");
    let (on, off) = (ctx(&s), s.ctx());
    let p = one_track(&s);
    for (op, args) in [("insert", add("a", GAIN, json!({}))), ("plugins", json!({})), ("plugins", json!({ "plugin": GAIN }))] {
        let e = fails(&off, &p, op, args);
        assert!(e.message().contains("--plugins"), "{op}: {e}");
    }
    let q = step(&on, &p, "insert", add("a", GAIN, json!({ "Gain": 0.25 })));
    for (op, args) in [
        ("render", json!({ "output": "off.wav" })), ("analyze", json!({})), ("analyze", json!({ "post_insert": true, "master": false })), ("detect", json!({ "kind": "silence", "signal": "post_insert" })),
        ("insert", json!({ "action": "set_param", "track": "a", "id": "tapeh-test-gain", "param": "48", "value": 0.5 })), ("set", json!({ "target": "ch/a/fx/tapeh-test-gain/p/48", "value": 0.5 })),
    ] {
        let e = fails(&off, &q, op, args);
        assert!(e.message().contains("--plugins"), "{op}: {e}");
    }
    assert!(!s.proj().join("off.wav").exists());
    // what doesn't run it works: looking, bypassing it, rendering without it, taking it out
    assert_eq!(report(&off, &q, "info", json!({}))["problems"], json!([]));
    report(&off, &q, "analyze", json!({ "master": false }));
    let b = step(&off, &q, "insert", json!({ "action": "bypass", "track": "a", "id": "tapeh-test-gain" }));
    assert_eq!(rendered(&s, &off, &b, json!({})).0["sha256"], rendered(&s, &off, &p, json!({})).0["sha256"]);
    step(&off, &q, "insert", json!({ "action": "remove", "track": "a", "id": "tapeh-test-gain" }));
}

#[test]
fn a_plugin_that_fails_fails_the_render() {
    let s = Scratch::new("vst-fault");
    let ctx = ctx(&s);
    let p = one_track(&s);
    for (fault, why) in [("Crash", "crashed"), ("Fail", "failed to process"), ("NaN", "not numbers")] {
        let q = step(&ctx, &p, "insert", add("a", GAIN, json!({ "Fault": fault })));
        let e = fails(&ctx, &q, "render", json!({ "output": "bad.wav" }));
        assert!(e.code() == 3 && e.message().contains("track \"a\", insert \"tapeh-test-gain\"") && e.message().contains(why), "{fault}: {e}");
        assert!(!s.proj().join("bad.wav").exists(), "{fault}: nothing is written");
        let e = fails(&ctx, &q, "analyze", json!({ "post_insert": true, "master": false }));
        assert!(e.message().contains(why), "{fault}: {e}");
    }
    // one that writes to stdout does no harm: the helper keeps that for itself
    let q = step(&ctx, &p, "insert", add("a", GAIN, json!({ "Fault": "Print" })));
    assert_eq!(rendered(&s, &ctx, &q, json!({})).0["sha256"], rendered(&s, &ctx, &p, json!({})).0["sha256"]);
}

#[test]
fn a_project_from_elsewhere() {
    let s = Scratch::new("vst-elsewhere");
    let ctx = ctx(&s);
    let p = step(&ctx, &one_track(&s), "insert", add("a", GAIN, json!({})));
    let mut older = p.clone();
    older.tracks[0].inserts[0].plugin.as_mut().unwrap().version = "1.0".into();
    assert!(has_note(&rendered(&s, &ctx, &older, json!({})).0, "is version 1.2.3 here and was 1.0"));
    let mut missing = p.clone();
    let pl = missing.tracks[0].inserts[0].plugin.as_mut().unwrap();
    (pl.id, pl.name) = ("0123456789ABCDEF0123456789ABCDEF".into(), "Room".into());
    let e = fails(&ctx, &missing, "render", json!({ "output": "out.wav" }));
    assert!(e.message().contains("track \"a\", insert \"tapeh-test-gain\": the vst3 plugin \"Room\"") && e.message().contains("is not installed here"), "{e}");
    // a parameter this version doesn't have
    let mut gone = p.clone();
    gone.tracks[0].inserts[0].params.insert("49".into(), 0.5);
    let e = fails(&ctx, &gone, "render", json!({ "output": "out.wav" }));
    assert!(e.message().contains("no parameter 49"), "{e}");
}

#[test]
fn a_delay_is_compensated_and_a_mono_plugin_noted() {
    let s = Scratch::new("vst-late");
    let ctx = ctx(&s);
    let p = one_track(&s);
    let q = step(&ctx, &p, "insert", add("a", GAIN, json!({ "Look-ahead": 1.0 })));
    let (_, l0, _) = rendered(&s, &ctx, &p, json!({}));
    let (r, l, _) = rendered(&s, &ctx, &q, json!({}));
    assert_eq!((&r["latency_frames"], &r["plugins"][0]["latency"]), (&json!(1000), &json!(1000)));
    assert!(l0.len() == l.len() && l0.iter().zip(&l).all(|(a, b)| (a - b).abs() < 1e-6), "in time");
    // the early send of a track that is late is noted, as for the built-in one
    let q = step(&ctx, &q, "bus", json!({ "action": "add", "id": "fx", "return": true }));
    let q = step(&ctx, &q, "insert", json!({ "action": "add", "bus": "fx", "kind": "reverb" }));
    let q = step(&ctx, &q, "send", json!({ "track": "a", "bus": "fx", "tap": "input" }));
    assert!(has_note(&rendered(&s, &ctx, &q, json!({})).0, "that much early"));

    let a = apply(&ctx, &p, "insert", add("a", MONO, json!({}))).unwrap();
    assert!(has_note(&a.report, "mono"), "{}", a.report);
    let (r, l, right) = rendered(&s, &ctx, &a.project.unwrap(), json!({}));
    assert!(has_note(&r, "track \"a\", insert \"tapeh-test-mono\": Tapeh Test Mono:"), "{r}");
    assert!(l == right && peak(&l) > 0.05, "one channel, on both sides");
}

#[test]
fn a_plugin_on_a_return_bus_and_a_loudness_target() {
    let s = Scratch::new("vst-bus");
    let ctx = ctx(&s);
    let p = one_track(&s);
    let q = step(&ctx, &p, "bus", json!({ "action": "add", "id": "fx", "return": true }));
    let q = step(&ctx, &q, "send", json!({ "track": "a", "bus": "fx" }));
    let a = apply(&ctx, &q, "insert", json!({ "action": "add", "bus": "fx", "kind": "vst3", "plugin": GAIN, "id": "g", "params": { "Gain": "-6" } })).unwrap();
    assert!(has_note(&a.report, "only the effect, not the dry sound"), "{}", a.report);
    let q = a.project.unwrap();
    let (_, l0, _) = rendered(&s, &ctx, &p, json!({}));
    let (r, l, _) = rendered(&s, &ctx, &q, json!({}));
    let k = 1.0 + 10f32.powf(-6.0 / 20.0);
    assert!(l0.iter().zip(&l).all(|(a, b)| (a * k - b).abs() < 1e-5));
    assert_eq!((&r["plugins"][0]["bus"], &r["plugins"][0]["insert"]), (&json!("fx"), &json!("g")));
    // it rings for 0.2 s, it says, and the render stops with the track
    assert!(has_note(&r, "on bus \"fx\" is still sounding (for up to 0.2 s more)"), "{r}");
    // a value that would make it late is refused later on, too
    let late = |r: OpError| assert!(r.message().contains("not compensated on a bus"), "{r}");
    late(fails(&ctx, &q, "insert", json!({ "action": "set_param", "bus": "fx", "id": "g", "param": "Look-ahead", "value": 0.1 })));
    late(fails(&ctx, &q, "set", json!({ "target": "bus/fx/fx/g/p/7", "value": 0.1 })));
    let mut by_hand = q.clone();
    by_hand.buses[0].inserts[0].params.insert("7".into(), 0.1);
    late(fails(&ctx, &by_hand, "render", json!({ "output": "late.wav" })));
    // each pass starts the plugin afresh, so the gain found in one is right in the next
    let q = step(&ctx, &q, "master", json!({ "target_lufs": -20 }));
    let r = rendered(&s, &ctx, &q, json!({})).0;
    assert!(r["loudness"]["pass"] == true && r["loudness"]["renders"].as_u64().unwrap() >= 2 && r["plugins"].as_array().unwrap().len() == 1, "{r}");
    assert!(report(&ctx, &q, "analyze", json!({ "buses": true }))["buses"][0]["wet_lu"].as_f64().is_some_and(|w| (w + 6.0).abs() < 0.2));
}

#[test]
fn a_preset_and_values_on_top() {
    let s = Scratch::new("vst-preset");
    let ctx = ctx(&s);
    let p = one_track(&s);
    let state: Vec<u8> = [0.25f64, 0.1, 0.0].iter().flat_map(|v| v.to_le_bytes()).collect();
    let file = |class: &str| tapehand_plugins::preset::write(class, &state, None);
    std::fs::write(s.proj().join("quiet.vstpreset"), file(GAIN)).unwrap();
    std::fs::write(s.proj().join("other.vstpreset"), file(MONO)).unwrap();
    let with = |preset: &str, params: Value| json!({ "action": "add", "track": "a", "kind": "vst3", "plugin": GAIN, "id": "g", "preset": preset, "params": params });
    let q = step(&ctx, &p, "insert", with("quiet.vstpreset", json!({ "Gain": 0.5 })));
    let ins = &q.tracks[0].inserts[0];
    assert_eq!((ins.preset.as_deref(), ins.params.len()), (Some("quiet.vstpreset"), 1));
    let r = rendered(&s, &ctx, &q, json!({})).0;
    assert_eq!(r["plugins"][0]["latency"], 100, "the preset's look-ahead");
    assert_eq!(r["peak_dbfs"][0].as_f64().unwrap().round(), -20.0, "the gain set on top");
    // a value set later starts from the preset too
    let a = apply(&ctx, &q, "set", json!({ "target": "ch/a/fx/g/p/Look-ahead", "value": 0.0 })).unwrap();
    assert_eq!(a.report["before"], 0.1);
    assert!(fails(&ctx, &p, "insert", with("other.vstpreset", json!({}))).message().contains("preset"));
}

/// Some plugins have another id on Windows: a project made there finds them elsewhere.
#[test]
fn a_project_from_another_system() {
    let s = Scratch::new("vst-other-id");
    let ctx = ctx(&s);
    let p = step(&ctx, &one_track(&s), "insert", add("a", "Tapeh Test Gain", json!({ "Gain": 0.35 })));
    let mut q = p.clone();
    let id = &mut q.tracks[0].inserts[0].plugin.as_mut().unwrap().id;
    *id = [3, 2, 1, 0, 5, 4, 7, 6].map(|i| &GAIN[2 * i..2 * i + 2]).concat() + &GAIN[16..];
    assert_ne!(id.as_str(), GAIN);
    let ((_, here, _), (_, there, _)) = (rendered(&s, &ctx, &p, json!({})), rendered(&s, &ctx, &q, json!({})));
    assert!(here == there && peak(&here) > 0.0, "to the bit");
}

/// The same plugin as VST3 and as CLAP: each is asked for by its kind.
#[test]
fn both_formats() {
    let s = Scratch::new("clap-both");
    let both = with(&s, vec![built().folder.clone(), built().clap_folder.clone()]);
    let p = one_track(&s);
    let brief = |r: &Value| r["plugins"].as_array().unwrap().iter().map(|p| format!("{} {}", p["kind"].as_str().unwrap(), p["name"].as_str().unwrap())).collect::<Vec<_>>();
    let r = report(&both, &p, "plugins", json!({ "search": "gain" }));
    assert_eq!(brief(&r), ["vst3 Tapeh Test Gain", "clap Tapeh Test Gain"]);
    assert_eq!(brief(&report(&both, &p, "plugins", json!({ "kind": "clap" }))), ["clap Tapeh Test Gain", "clap Tapeh Test Mono", "clap Tapeh Test Synth"]);
    let one = |args: Value| report(&both, &p, "plugins", args)["plugin"]["id"].as_str().unwrap().to_string();
    assert_eq!(one(json!({ "plugin": "Tapeh Test Gain" })), GAIN, "VST3 goes first");
    assert_eq!(one(json!({ "plugin": "Tapeh Test Gain", "kind": "clap" })), CLAP_GAIN);
    assert_eq!(one(json!({ "plugin": CLAP_GAIN })), CLAP_GAIN, "by its id");
    // where it is there in one only, the other kind says so
    let clap = with(&s, vec![built().clap_folder.clone()]);
    assert_eq!(report(&clap, &p, "plugins", json!({ "plugin": "Tapeh Test Gain" }))["plugin"]["id"], CLAP_GAIN);
    let e = fails(&clap, &p, "insert", add("a", "Tapeh Test", json!({})));
    assert!(e.message().contains("the vst3 plugin \"Tapeh Test\" is not installed here") && e.message().contains("use kind clap"), "{e}");

    // the two sound the same, and the project keeps each one's own kind of value
    let set = |kind: &str| json!({ "action": "add", "track": "a", "kind": kind, "plugin": "Tapeh Test Gain", "id": "g", "params": { "Gain": "-6 dB", "Look-ahead": 0.1 } });
    let (v, c) = (apply(&both, &p, "insert", set("vst3")).unwrap(), apply(&both, &p, "insert", set("clap")).unwrap());
    assert_eq!(c.report["set"], json!([{ "id": 48, "title": "Gain", "value": 0.35, "text": "-6.0 dB" }, { "id": 7, "title": "Look-ahead", "value": 0.1, "text": "100 samples" }]));
    assert_eq!(c.report["set"], v.report["set"], "a position is a position");
    let (v, c) = (v.project.unwrap(), c.project.unwrap());
    let kept = |p: &Project| (p.tracks[0].inserts[0].kind, p.tracks[0].inserts[0].params["48"], p.tracks[0].inserts[0].params["7"]);
    assert_eq!((kept(&v), kept(&c)), ((InsertKind::Vst3, 0.35, 0.1), (InsertKind::Clap, -6.0, 100.0)));
    let ((rv, lv, _), (rc, lc, _)) = (rendered(&s, &both, &v, json!({})), rendered(&s, &both, &c, json!({})));
    assert!(lv == lc && peak(&lv) > 0.0, "to the bit");
    assert_eq!((&rv["plugins"][0]["kind"], &rc["plugins"][0]["kind"], &rc["plugins"][0]["latency"], &rc["latency_frames"]), (&json!("vst3"), &json!("clap"), &json!(100), &json!(100)));
}

#[test]
fn a_clap_plugin_set_and_preset() {
    let s = Scratch::new("clap-set");
    let ctx = with(&s, vec![built().clap_folder.clone()]);
    let p = one_track(&s);
    let state: Vec<u8> = [-10.0f64, 100.0, 0.0].iter().flat_map(|v| v.to_le_bytes()).collect();
    std::fs::write(s.proj().join("quiet.preset"), state).unwrap();
    std::fs::write(s.proj().join("quiet.vstpreset"), tapehand_plugins::preset::write(GAIN, &[0; 24], None)).unwrap();
    let with = |preset: &str| json!({ "action": "add", "track": "a", "kind": "clap", "plugin": CLAP_GAIN, "id": "g", "preset": preset });
    let q = step(&ctx, &p, "insert", with("quiet.preset"));
    let r = rendered(&s, &ctx, &q, json!({})).0;
    assert_eq!((&r["plugins"][0]["latency"], r["peak_dbfs"][0].as_f64().unwrap().round()), (&json!(100), -30.0));
    let e = fails(&ctx, &p, "insert", with("quiet.vstpreset"));
    assert!(e.message().contains("did not take the preset"), "{e}");

    // positions and texts in, positions and texts out; the project has the value
    let a = apply(&ctx, &q, "set", json!({ "target": "ch/a/fx/g/p/gain", "value": 0.75 })).unwrap();
    assert_eq!((&a.report["target"], &a.report["before"], &a.report["value"], &a.report["text"]), (&json!("ch/a/fx/g/p/48"), &json!(0.25), &json!(0.75), &json!("Gain: 10.0 dB")));
    let q = a.project.unwrap();
    assert_eq!(q.tracks[0].inserts[0].params, [("48".to_string(), 10.0)].into());
    let q = step(&ctx, &q, "insert", json!({ "action": "set_param", "track": "a", "id": "g", "param": "Fault", "value": "NaN" }));
    assert_eq!(q.tracks[0].inserts[0].params["1000"], 5.0);
    assert!(fails(&ctx, &q, "render", json!({ "output": "bad.wav" })).message().contains("not numbers"));
    let e = fails(&ctx, &q, "insert", json!({ "action": "set_param", "track": "a", "id": "g", "param": "Gain", "value": -6 }));
    assert!(e.message().contains("-6 is outside 0..=1") && e.message().contains("0.25 is \"-10.0 dB\""), "{e}");
    // a value by hand that the plugin doesn't go to
    let mut by_hand = q.clone();
    by_hand.tracks[0].inserts[0].params.insert("48".into(), 99.0);
    assert!(fails(&ctx, &by_hand, "render", json!({ "output": "bad.wav" })).message().contains("goes from -20 to 20, not to 99"));
    // on a bus a delay is refused as for VST3
    let bus = step(&ctx, &p, "bus", json!({ "action": "add", "id": "fx", "return": true }));
    let late = fails(&ctx, &bus, "insert", json!({ "action": "add", "bus": "fx", "kind": "clap", "plugin": CLAP_GAIN, "params": { "Look-ahead": 0.1 } }));
    assert!(late.message().contains("delays the sound by 100 samples"), "{late}");
    // and none runs where plugins are off
    assert!(fails(&s.ctx(), &q, "render", json!({ "output": "off.wav" })).message().contains("--plugins"));
}
