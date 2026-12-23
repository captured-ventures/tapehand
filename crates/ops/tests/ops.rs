//! The operation set: undo round trips, dry runs, plan, schemas, errors.

mod common;

use common::*;
use tapehand_ops::{apply, registry, run_file, Kind, OpError, Scope};
use tapehand_project::Project;
use serde_json::{json, Value};

/// Every write op (and every action of each) that the podcast fixture can take.
fn write_cases() -> Vec<(&'static str, Value)> {
    vec![
        ("add-track", json!({ "file": "audio/extra.wav", "role": "sfx", "gain_db": -3.7, "pan": 0.1, "mono": "left" })),
        ("add-track", json!({ "file": "../outside.wav", "copy": true, "id": "outside" })),
        ("remove-track", json!({ "id": "host" })),
        ("remove-track", json!({ "id": "bed" })),
        ("track", json!({ "id": "guest", "role": "other", "mono": "sum", "gain_db": -3.7, "pan": 0.1, "mute": true })),
        ("clip", json!({ "action": "add", "track": "bed", "start": "0.2s", "from": "0.1s", "loop": { "start": "0.5s", "end": "1s", "length": "3s" }, "gain_db": -3.7, "fade_out_ms": 100 })),
        ("edit", json!({ "action": "cut", "start": 1000, "end": "00:00:01.250", "by": "agent" })),
        ("edit", json!({ "action": "keep_only", "start": "0.1s", "end": "1.9s" })),
        ("edit", json!({ "action": "uncut", "start": "0.6s", "end": "0.65s" })),
        ("edit", json!({ "action": "uncut", "start": 0, "end": "1s" })),
        ("set", json!({ "target": "ch/host/main/gain", "value": -3.7 })),
        ("set", json!({ "target": "ch/host/monitor/pan", "value": 0.1 })),
        ("set", json!({ "target": "ch/guest/main/mute", "value": true })),
        ("set", json!({ "target": "ch/guest/role", "value": "sfx" })),
        ("set", json!({ "target": "ch/guest/mono", "value": "right" })),
        ("set", json!({ "target": "ch/host/fx/bc1/p/drive", "value": 6.5 })),
        ("set", json!({ "target": "ch/host/fx/voice_clean/bypass", "value": true })),
        ("set", json!({ "target": "ch/guest/send/fx/level", "value": -3.7 })),
        ("set", json!({ "target": "mix/main/gain", "value": -0.1 })),
        ("set", json!({ "target": "mix/main/mute", "value": "on" })),
        ("set", json!({ "target": "bus/fx/gain", "value": -3.7 })),
        ("set", json!({ "target": "bus/fx/mute", "value": true })),
        ("set", json!({ "target": "ducker/depth", "value": 12.5 })),
        ("set", json!({ "target": "ch/host/main/gain", "value": -3.7, "at": "0:00.250", "glide_ms": 50 })),
        ("set", json!({ "target": "ch/bed/main/mute", "value": true, "at": 4800 })),
        ("set", json!({ "target": "ch/bed/main/pan", "value": -0.1, "at": "100ms" })),
        ("insert", json!({ "action": "add", "track": "guest", "kind": "broadcast", "params": { "output": -3.7, "hpf": 1 }, "index": 0, "bypass": true })),
        ("insert", json!({ "action": "add", "track": "guest", "kind": "eq", "params": { "low_cut": 80, "bell2_freq": 440.5, "bell2_gain": -3.7, "bell2_q": 4 } })),
        ("insert", json!({ "action": "add", "track": "guest", "kind": "compressor", "params": { "threshold": -30, "ratio": 2.5 } })),
        ("insert", json!({ "action": "add", "track": "guest", "kind": "reverb", "id": "room", "params": { "decay": 0.7, "mix": 12.5 } })),
        ("insert", json!({ "action": "add", "track": "guest", "kind": "delay", "params": { "ping_pong": 1 } })),
        ("insert", json!({ "action": "remove", "track": "host", "id": "voice_clean" })),
        ("insert", json!({ "action": "set_param", "track": "host", "id": "bc1", "param": "deess_freq", "value": 5100.5 })),
        ("insert", json!({ "action": "bypass", "track": "host", "id": "bc1" })),
        ("bus", json!({ "action": "add", "id": "stem", "gain_db": -3.7, "mute": true })),
        ("bus", json!({ "action": "set", "id": "fx", "gain_db": 0.1 })),
        ("bus", json!({ "action": "set", "id": "fx", "return": true })),
        ("bus", json!({ "action": "add", "id": "verb", "return": true })),
        ("insert", json!({ "action": "add", "bus": "fx", "kind": "reverb", "params": { "decay": 2.7 } })),
        ("bus", json!({ "action": "remove", "id": "fx" })),
        ("send", json!({ "track": "host", "bus": "fx", "level_db": -3.7, "tap": "pre" })),
        ("send", json!({ "track": "guest", "bus": "fx", "tap": "input" })),
        ("send", json!({ "track": "guest", "bus": "fx", "remove": true })),
        ("duck", json!({ "track": "bed", "by": [], "params": { "depth": 6.5, "release": 250.0 } })),
        ("duck", json!({ "track": "bed", "by": ["host"] })),
        ("master", json!({ "gain_db": -3.7, "mute": true, "target_lufs": -16.0, "true_peak_dbtp": -1.5, "ceiling_dbtp": -2.0, "tail_ms": 250.0, "crossfade_ms": 5.0 })),
        ("master", json!({ "length": "72f@30000/1001" })),
        ("master", json!({ "limiter": true })),
        ("master", json!({ "target_lufs": -14.0 })),
    ]
}

fn fixture(s: &Scratch) -> Project {
    s.wav("extra.wav", 1, &sine(500.0, -10.0, 4800));
    write_wav(&s.root.join("outside.wav"), 1, &sine(600.0, -10.0, 4800));
    podcast(s)
}

#[test]
fn every_write_op_round_trips_through_undo() {
    let s = Scratch::new("undo");
    let base = fixture(&s);
    let ctx = s.ctx();
    let covered: std::collections::BTreeSet<&str> = write_cases().iter().map(|(op, _)| *op).collect();
    for spec in registry().iter().filter(|o| o.changes_project && o.scope == Scope::Project && o.records_history) {
        assert!(covered.contains(spec.name), "no undo round-trip case for {}", spec.name);
    }
    for (op, args) in write_cases() {
        let a = apply(&ctx, &base, op, args.clone()).unwrap_or_else(|e| panic!("{op} {args}: {e:?}"));
        let changed = a.project.expect("a write op returns a project");
        assert!(!a.changes.is_empty(), "{op} {args} changed nothing");
        assert_ne!(changed.to_pretty_json(), base.to_pretty_json());
        let entry = changed.history.last().unwrap();
        assert_eq!((entry.op.as_str(), changed.history.len()), (op, base.history.len() + 1));
        let undone = apply(&ctx, &changed, "undo", json!({})).unwrap().project.unwrap();
        assert_eq!(undone.to_pretty_json(), base.to_pretty_json(), "{op} {args}: undo didn't restore the project");
        assert_eq!(undone, base);
    }
}

#[test]
fn undo_walks_back_to_the_start_and_then_fails() {
    let s = Scratch::new("undo-all");
    let p = fixture(&s);
    let ctx = s.ctx();
    let mut cur = p.clone();
    for _ in 0..p.history.len() { cur = step(&ctx, &cur, "undo", json!({})); }
    assert_eq!(cur.to_pretty_json(), Project::new().to_pretty_json());
    let e = apply(&ctx, &cur, "undo", json!({})).err().unwrap();
    assert_eq!(e.code(), 3, "{e:?}");
    // a project edited by hand so a history path no longer exists
    let mut broken = p.clone();
    broken.timeline = Default::default();
    assert_eq!(apply(&ctx, &broken, "undo", json!({})).err().unwrap().code(), 3);
}

#[test]
fn dry_run_writes_nothing() {
    let s = Scratch::new("dry");
    let p = fixture(&s);
    std::fs::write(s.file(), p.to_pretty_json()).unwrap();
    let before = std::fs::read(s.file()).unwrap();
    for (op, args) in write_cases() {
        let o = run_file(&s.file(), op, args.clone(), true).unwrap_or_else(|e| panic!("{op}: {e:?}"));
        assert!(o.dry_run && !o.written, "{op}");
        assert!(o.applied.project.is_some(), "{op}: the dry run still computes the result");
        assert_eq!(std::fs::read(s.file()).unwrap(), before, "{op} {args} wrote the project");
    }
    assert!(!s.proj().join("audio/outside.wav").exists(), "a dry run copied a file");
    // render --dry-run computes the render but writes no WAV
    let o = run_file(&s.file(), "render", json!({ "output": "out.wav" }), true).unwrap();
    assert_eq!(o.applied.report["dry_run"], true);
    assert!(o.applied.report["frames"].as_u64().unwrap() > 0);
    assert!(!s.proj().join("out.wav").exists());
    // init --dry-run on a new path creates nothing
    let fresh = s.proj().join("new.tapeh.json");
    run_file(&fresh, "init", json!({}), true).unwrap();
    assert!(!fresh.exists());
    // without --dry-run the same ops write, and the copy happens
    let o = run_file(&s.file(), "add-track", json!({ "file": "../outside.wav", "copy": true }), false).unwrap();
    assert!(o.written);
    assert!(s.proj().join("audio/outside.wav").is_file());
    let saved = Project::load_draft(&s.file()).unwrap();
    assert_eq!(saved.tracks.last().unwrap().file, "audio/outside.wav");
    assert_eq!(std::fs::read_to_string(s.file()).unwrap(), saved.to_pretty_json(), "the file is the stable pretty form");
}

#[test]
fn plan_equals_sequential_apply() {
    let s = Scratch::new("plan");
    let p = fixture(&s);
    let ctx = s.ctx();
    let ops: Vec<(&str, Value)> = vec![
        ("set", json!({ "target": "ch/guest/main/gain", "value": -2.5 })),
        ("insert", json!({ "action": "add", "track": "guest", "kind": "voice_clean", "params": { "limit": 18 } })),
        ("info", json!({ "files": false })),
        ("edit", json!({ "action": "cut", "start": "1.5s", "end": "1.6s" })),
        ("undo", json!({})),
        ("edit", json!({ "action": "cut", "start": "1.2s", "end": "1.3s" })),
        ("master", json!({ "target_lufs": -16, "limiter": true })),
    ];
    let mut seq = p.clone();
    for (op, args) in &ops { seq = step(&ctx, &seq, op, args.clone()); }
    let plan_args = json!({ "ops": ops.iter().map(|(op, args)| json!({ "op": op, "args": args })).collect::<Vec<_>>(), "include_project": true });
    let a = apply(&ctx, &p, "plan", plan_args.clone()).unwrap();
    assert!(a.project.is_none(), "plan changes nothing");
    let planned: Project = serde_json::from_value(a.report["project"].clone()).unwrap();
    assert_eq!(planned, seq);
    assert_eq!(a.report["steps"].as_array().unwrap().len(), ops.len());
    assert_eq!(a.report["history_added"], 4); // 6 writes, one undone (and the undo itself isn't recorded)
    let changes = tapehand_ops::history::diff(&tapehand_ops::history::project_value(&p), &tapehand_ops::history::project_value(&seq));
    assert_eq!(a.report["changes"], serde_json::to_value(&changes).unwrap());
    // the plan op through a file writes nothing
    std::fs::write(s.file(), p.to_pretty_json()).unwrap();
    let before = std::fs::read(s.file()).unwrap();
    run_file(&s.file(), "plan", plan_args, false).unwrap();
    assert_eq!(std::fs::read(s.file()).unwrap(), before);
    // a failing step fails the plan with its own code, naming the step
    let e = apply(&ctx, &p, "plan", json!({ "ops": [{ "op": "set", "args": { "target": "ch/host/main/gain", "value": 1 } }, { "op": "remove-track", "args": { "id": "nobody" } }] })).err().unwrap();
    assert!(matches!(&e, OpError::Invalid(m) if m.contains("ops[1]")), "{e:?}");
    for op in ["render", "init", "schema", "plan"] {
        let e = apply(&ctx, &p, "plan", json!({ "ops": [{ "op": op, "args": {} }] })).err().unwrap();
        assert_eq!(e.code(), 2, "{op}: {e:?}");
    }
}

fn validator(schema: &Value) -> jsonschema::Validator {
    assert!(jsonschema::meta::is_valid(schema), "not a valid JSON Schema: {schema}");
    jsonschema::validator_for(schema).unwrap_or_else(|e| panic!("{e}: {schema}"))
}

#[test]
fn schemas_are_valid_json_schema_and_match_the_args() {
    let s = Scratch::new("schema");
    let p = fixture(&s);
    let ctx = s.ctx();
    let names: Vec<&str> = registry().iter().map(|o| o.name).collect();
    for spec in registry() {
        let d = spec.describe();
        assert!(!spec.description.is_empty() && d["name"] == spec.name);
        validator(&spec.args_schema());
        validator(&spec.report_schema());
        // every arguments object rejects unknown fields
        let v = validator(&spec.args_schema());
        assert!(!v.is_valid(&json!({ "no_such_field_xyz": 1 })), "{}: an unknown field passes its schema", spec.name);
    }
    assert_eq!(names.len(), registry().len());
    // every case's arguments (as given, and as recorded in history) fit the op's schema, and the
    // report fits the report schema
    let mut cases = write_cases();
    cases.extend([
        ("info", json!({})), ("history", json!({ "last": 2 })), ("schema", json!({ "op": "set" })),
        ("plan", json!({ "ops": [{ "op": "info" }] })), ("undo", json!({})),
        ("render", json!({ "output": "x.wav", "format": "pcm16" })),
        ("render", json!({ "output": "x.wav", "range": { "start": "0.1s", "end": 9600 } })),
        ("analyze", json!({ "post_insert": true, "files": ["audio/guest.wav"] })),
        ("analyze", json!({ "tracks": ["host"], "master": false, "max_regions": 1 })),
        ("detect", json!({ "kind": "silence", "tracks": ["host", "guest"], "master": true, "threshold_db": -40.0, "min_ms": 100.0, "keep_ms": 50.0 })),
        ("detect", json!({ "kind": "overlap", "signal": "post_insert" })),
        ("detect", json!({ "kind": "clipping", "master": true })),
        ("detect", json!({ "kind": "level-jumps", "threshold_db": 3.0 })),
        ("diff", json!({ "a": "audio/host.wav", "b": "audio/guest.wav", "threshold_db": -60.0, "max_regions": 2 })),
    ]);
    let ctx_dry = tapehand_ops::Ctx { dry_run: true, ..ctx.clone() };
    for (op, args) in cases {
        let spec = tapehand_ops::find(op).unwrap();
        let v = validator(&spec.args_schema());
        assert!(v.is_valid(&args), "{op}: {args} doesn't fit its schema: {:?}", v.iter_errors(&args).map(|e| e.to_string()).collect::<Vec<_>>());
        let a = apply(&ctx_dry, &p, op, args).unwrap();
        assert!(v.is_valid(&a.args), "{op}: the recorded args {} don't fit the schema", a.args);
        let rv = validator(&spec.report_schema());
        assert!(rv.is_valid(&a.report), "{op}: report doesn't fit its schema: {:?}", rv.iter_errors(&a.report).map(|e| e.to_string()).collect::<Vec<_>>());
    }
    // `schema` lists every op
    let all = tapehand_ops::run_detached("schema", json!({}), None).unwrap();
    let listed: Vec<&str> = all["ops"].as_array().unwrap().iter().map(|o| o["name"].as_str().unwrap()).collect();
    assert_eq!(listed, names);
    // kinds as the MCP server will see them
    for (op, kind) in [("info", Kind::Read), ("plan", Kind::Read), ("analyze", Kind::Read), ("detect", Kind::Read), ("diff", Kind::Read), ("set", Kind::Write), ("remove-track", Kind::Destructive), ("render", Kind::Destructive)] {
        assert_eq!(tapehand_ops::find(op).unwrap().kind, kind, "{op}");
    }
}

#[test]
fn errors_map_to_exit_codes() {
    let s = Scratch::new("errors");
    let p = fixture(&s);
    let ctx = s.ctx();
    let code = |op: &str, args: Value| apply(&ctx, &p, op, args).err().map(|e| e.code());
    // 2: malformed or out of domain
    assert_eq!(code("set", json!({ "target": "ch/host/main/gain", "value": 1, "bogus": 1 })), Some(2));
    assert_eq!(code("set", json!({ "target": "not/a/target", "value": 1 })), Some(2));
    assert_eq!(code("set", json!({ "target": "ch/host/fx/bc1/p/drive", "value": 11 })), Some(2), "out of range");
    assert_eq!(code("set", json!({ "target": "ch/host/role", "value": "drums" })), Some(2));
    assert_eq!(code("set", json!({ "target": "ch/host/role", "value": "voice", "at": 0 })), Some(2), "not automatable");
    assert_eq!(code("set", json!({ "target": "ch/host/main/gain", "value": 1, "at": "2" })), Some(2), "ambiguous time");
    assert_eq!(code("set", json!({ "target": "ch/host/main/mute", "value": true, "at": 0, "glide_ms": 10 })), Some(2));
    assert_eq!(code("edit", json!({ "action": "cut", "start": 10, "end": 5 })), Some(2));
    assert_eq!(code("edit", json!({ "action": "trim", "start": 0, "end": 5 })), Some(2));
    assert_eq!(code("insert", json!({ "action": "add", "track": "host", "kind": "ducker" })), Some(2));
    assert_eq!(code("insert", json!({ "action": "add", "track": "host", "kind": "broadcast", "params": { "warmth": 1 } })), Some(2));
    assert_eq!(code("insert", json!({ "action": "add", "track": "host", "kind": "reverb", "params": { "decay": 60 } })), Some(2), "out of range");
    assert_eq!(code("insert", json!({ "action": "add", "track": "host", "kind": "delay", "params": { "ping_pong": 0.5 } })), Some(2), "a switch");
    assert_eq!(code("frobnicate", json!({})), Some(2));
    // 3: doesn't fit the project, or the result breaks a rule
    assert_eq!(code("set", json!({ "target": "ch/nobody/main/gain", "value": 1 })), Some(3));
    assert_eq!(code("set", json!({ "target": "ch/host/main/gain", "value": 30 })), Some(3), "gain over +24 dB");
    assert_eq!(code("add-track", json!({ "file": "audio/host.wav", "id": "host" })), Some(3), "duplicate id");
    assert_eq!(code("add-track", json!({ "file": "../outside.wav" })), Some(3), "outside without copy");
    assert_eq!(code("duck", json!({ "track": "guest", "by": ["bed"] })), Some(3), "a second key set");
    assert_eq!(code("duck", json!({ "track": "host", "by": ["guest"] })), Some(3), "a key can't be ducked");
    assert_eq!(code("bus", json!({ "action": "add", "id": "fx" })), Some(3));
    assert_eq!(code("edit", json!({ "action": "uncut", "start": "1.9s", "end": "1.95s" })), Some(3));
    assert_eq!(code("master", json!({ "ceiling_dbtp": 0.0 })), Some(3));
    // 4: I/O
    assert_eq!(code("add-track", json!({ "file": "audio/missing.wav" })), Some(4));
    assert_eq!(run_file(&s.proj().join("missing.tapeh.json"), "info", json!({}), false).err().unwrap().code(), 4);
    // init refuses to overwrite
    std::fs::write(s.file(), p.to_pretty_json()).unwrap();
    assert_eq!(run_file(&s.file(), "init", json!({}), false).err().unwrap().code(), 3);
    assert!(run_file(&s.file(), "init", json!({ "force": true }), false).unwrap().written);
    assert!(Project::load_draft(&s.file()).unwrap().tracks.is_empty());
}

#[test]
fn history_records_canonical_args_and_changes() {
    let s = Scratch::new("history");
    let p = fixture(&s);
    let ctx = s.ctx();
    let e = p.history.iter().find(|e| e.op == "edit").unwrap();
    // times written as strings are recorded as samples
    assert_eq!(e.args, json!({ "action": "cut", "start": 24000, "end": 36000, "reason": "silence" }));
    assert_eq!(e.undo.len(), 1);
    assert_eq!(e.undo[0].path, "/timeline");
    assert!(e.undo[0].absent, "the timeline was default (absent) before the first edit");
    let a = apply(&ctx, &p, "history", json!({ "last": 2 })).unwrap();
    assert_eq!(a.report["total"], p.history.len());
    let ents = a.report["entries"].as_array().unwrap();
    assert_eq!(ents.len(), 2);
    assert_eq!(ents[1]["op"], "set");
    assert_eq!(ents[1]["index"], p.history.len() - 1);
    // a static set records just the value it changed
    let q = step(&ctx, &p, "set", json!({ "target": "ch/guest/main/pan", "value": -0.3 }));
    let last = q.history.last().unwrap();
    assert_eq!(last.undo.len(), 1);
    assert_eq!((last.undo[0].path.as_str(), last.undo[0].before.clone()), ("/tracks/1/pan", Some(json!(0.0))));
}

#[test]
fn info_summarizes() {
    let s = Scratch::new("info");
    let p = fixture(&s);
    let a = apply(&s.ctx(), &p, "info", json!({})).unwrap();
    let r = &a.report;
    assert_eq!(r["tracks"].as_array().unwrap().len(), 3);
    assert_eq!(r["tracks"][0]["frames"], 96_000);
    assert_eq!(r["tracks"][0]["edited_frames"], 96_000 - 12_000);
    assert_eq!(r["tracks"][1]["channels"], 2);
    assert_eq!(r["edits"]["cuts"], json!([[24000, 36000]]));
    assert_eq!(r["output_frames"], 84_000);
    assert_eq!(r["automation"], 1);
    assert_eq!(r["problems"], json!([]));
    assert_eq!(r["tracks"][2]["duck_by"], json!(["host", "guest"]));
    // an empty project can't render, and says why
    let e = apply(&s.ctx(), &Project::new(), "info", json!({})).unwrap();
    assert!(e.report["problems"][0].as_str().unwrap().contains("at least one track"));
}
