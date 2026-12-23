//! Plugins from the outside: `tapeh` on the command line, `tapeh mcp` and `tapeh auto`, with the test
//! plugins of `crates/test-plugin` "installed" in a folder of their own.

mod common;
#[path = "../../plugin-host/tests/common/mod.rs"]
mod host;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use common::fake_claude;
use host::built;
use tapehand_agent::gen::{Bed, Input, Voice};
use serde_json::{json, Value};

const TAPEH: &str = env!("CARGO_BIN_EXE_tapeh");

struct Scratch(PathBuf);
impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("tapeh-cli-vst-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}

/// An 8 s interview with a music bed, as in the tests of `tapeh auto`.
fn podcast(s: &Scratch) -> PathBuf {
    let input = Input::Podcast {
        seconds: 8.0,
        voices: vec![
            Voice { id: "host".into(), level_db: -18.0, talk: vec![[0.2, 2.6], [5.6, 7.8]], ..Voice::default() },
            Voice { id: "guest".into(), level_db: -26.0, talk: vec![[2.8, 3.2]], f0: Some(190.0), ..Voice::default() },
        ],
        music: Some(Bed { id: "music".into(), level_db: -26.0 }),
        floor_db: -70.0,
        bleed_db: -30.0,
        seed: 1,
    };
    tapehand_agent::gen::generate(&input, &s.0, "show").unwrap()
}

fn tapeh() -> Command {
    let mut c = Command::new(TAPEH);
    c.env("TAPEH_PLUGIN_PATH", &built().folder).env("TAPEH_PLUGIN_HOST", &built().host).env("TAPEH_CLAUDE_BIN", fake_claude()).env("TAPEH_FAKE_SCENARIO", "podcast");
    c
}

fn run(args: &[&str]) -> Output { tapeh().args(args).output().unwrap() }
fn out(o: &Output) -> String { String::from_utf8_lossy(&o.stdout).into_owned() }
fn err(o: &Output) -> String { String::from_utf8_lossy(&o.stderr).into_owned() }
fn ok(args: &[&str]) -> String {
    let o = run(args);
    assert!(o.status.success(), "{args:?}: {}{}", out(&o), err(&o));
    out(&o)
}

#[test]
fn on_the_command_line() {
    let s = Scratch::new("cli");
    let file = podcast(&s);
    let p = file.to_str().unwrap();
    let list = ok(&["plugins", "--search", "tapeh test"]);
    assert!(list.starts_with("3 plugins in ") && list.contains("\n  vst3  Tapeh Test Gain  (tapehand, Fx|Dynamics)  "), "{list}");
    let one = ok(&["plugins", "Tapeh Test Gain"]);
    assert!(one.contains("Tapeh Test Gain 1.2.3 by tapehand") && one.contains("48  Gain: 0.0 dB  [-20.0 dB | -10.0 dB | 0.0 dB | 10.0 dB | 20.0 dB]"), "{one}");
    let added = ok(&["insert", p, "add", "host", "vst3", "--plugin", "Tapeh Test Gain", "--id", "g", "--param", "Gain=-3 dB", "--param", "Look-ahead=0.25"]);
    assert!(added.contains("\nGain: -3.0 dB\nLook-ahead: 250 samples"), "{added}");
    assert!(ok(&["insert", p, "set-param", "host", "g", "Gain", "'-6'"]).contains("\nGain: -6.0 dB"), "a number in quotes is a text");
    assert!(err(&run(&["insert", p, "set-param", "host", "g", "Gain", "-6"])).contains("-6 is outside 0..=1"), "and without them a position");
    let set = ok(&["insert", p, "set-param", "host", "g", "Gain", "-6 dB"]);
    assert!(set.contains("\nGain: -6.0 dB"), "{set}");
    assert!(ok(&["set", p, "ch/host/fx/g/p/Gain", "'-3'"]).contains("\nGain: -3.0 dB"));
    assert!(ok(&["set", p, "ch/host/fx/g/p/Gain", "-2 dB"]).contains("\nGain: -2.0 dB"));
    let r: Value = serde_json::from_str(&ok(&["render", p, "-o", "out.wav", "--json"])).unwrap();
    assert_eq!((&r["plugins"][0]["name"], &r["latency_frames"]), (&json!("Tapeh Test Gain"), &json!(250)));
    // a project whose plugin isn't here says so, and what to do is in the message
    let o = tapeh().env_remove("TAPEH_PLUGIN_PATH").args(["render", p, "-o", "out.wav"]).output().unwrap();
    assert_eq!(o.status.code(), Some(3));
    assert!(err(&o).contains("track \"host\", insert \"g\": the vst3 plugin \"Tapeh Test Gain\"") && err(&o).contains("is not installed here") && err(&o).contains("TAPEH_PLUGIN_PATH"), "{}", err(&o));
    // nor is the helper
    let o = tapeh().env("TAPEH_PLUGIN_HOST", s.0.join("nothing")).args(["render", p, "-o", "out.wav"]).output().unwrap();
    assert!(o.status.code() == Some(3) && err(&o).contains("TAPEH_PLUGIN_HOST"), "{}", err(&o));
}

#[test]
fn clap_plugins_and_their_folders() {
    let s = Scratch::new("clap");
    let file = podcast(&s);
    let p = file.to_str().unwrap();
    // CLAP_PATH is every CLAP host's; the finder looks there too
    let run = |args: &[&str]| {
        let o = tapeh().env_remove("TAPEH_PLUGIN_PATH").env("CLAP_PATH", &built().clap_folder).args(args).output().unwrap();
        assert!(o.status.success(), "{args:?}: {}{}", out(&o), err(&o));
        out(&o)
    };
    let list = run(&["plugins", "--kind", "clap", "--search", "tapeh test"]);
    assert!(list.starts_with("3 plugins in ") && list.contains("\n  clap  Tapeh Test Gain  (tapehand, audio-effect|compressor|stereo)  org.tapehand.test.Gain"), "{list}");
    let one = run(&["plugins", "Tapeh Test Gain", "--kind", "clap"]);
    assert!(one.contains("kind clap, id org.tapehand.test.Gain") && one.contains("48  Gain: 0.0 dB  [-20.0 dB | -10.0 dB | 0.0 dB | 10.0 dB | 20.0 dB]"), "{one}");
    assert!(run(&["insert", p, "add", "host", "clap", "--plugin", "Tapeh Test Gain", "--id", "g", "--param", "Gain=-3 dB"]).contains("\nGain: -3.0 dB"));
    let r: Value = serde_json::from_str(&run(&["render", p, "-o", "out.wav", "--json"])).unwrap();
    assert_eq!(r["plugins"][0]["kind"], "clap");
}

/// Run a server, make these calls one after the other, and return the tools and each result.
fn mcp(project: &Path, extra: &[&str], calls: &[(&str, Value)]) -> (Vec<Value>, Vec<Value>) {
    let mut child = tapeh().arg("mcp").arg(project).args(extra).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut ask = |id: usize, method: &str, params: Value| -> Value {
        writeln!(stdin, "{}", json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).unwrap();
        if method == "initialize" { writeln!(stdin, "{}", json!({ "jsonrpc": "2.0", "method": "notifications/initialized", "params": {} })).unwrap(); }
        loop {
            // stdout is the protocol, whatever a plugin prints
            let v: Value = serde_json::from_str(&lines.next().expect("the server answers").unwrap()).expect("only JSON on stdout");
            if v["id"] == id { return v["result"].clone(); }
        }
    };
    ask(1, "initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "tapeh-test", "version": "0" } }));
    let tools = ask(2, "tools/list", json!({}))["tools"].as_array().unwrap().clone();
    let results = calls.iter().enumerate().map(|(i, (tool, args))| ask(i + 3, "tools/call", json!({ "name": tool, "arguments": args }))).collect();
    drop(stdin);
    child.wait().unwrap();
    (tools, results)
}

fn tool<'a>(tools: &'a [Value], name: &str) -> Option<&'a Value> { tools.iter().find(|t| t["name"] == name) }

#[test]
fn the_mcp_server_runs_them_only_with_the_flag() {
    let s = Scratch::new("mcp");
    let file = podcast(&s);
    let add = json!({ "action": "add", "track": "host", "kind": "vst3", "plugin": "Tapeh Test Gain", "params": { "Gain": "-3 dB", "Fault": "Print" } });
    let (tools, r) = mcp(&file, &[], &[("insert", add.clone()), ("info", json!({}))]);
    assert!(tool(&tools, "plugins").is_none());
    assert!(tool(&tools, "insert").unwrap()["description"].as_str().unwrap().contains("PLUGINS ARE OFF"));
    assert_eq!(r[0]["isError"], true);
    assert!(r[0]["structuredContent"]["error"]["message"].as_str().unwrap().contains("--plugins"), "{}", r[0]);
    assert_eq!(r[1]["structuredContent"]["tracks"][0]["inserts"], json!([]), "nothing was added");

    let preset = json!({ "output": "x.vstpreset", "range": { "start": 0, "end": 4800 } });
    let (tools, r) = mcp(&file, &["--plugins"], &[
        ("plugins", json!({ "plugin": "Tapeh Test Gain" })), ("insert", add), ("render", json!({ "output": "a.wav", "range": { "start": 0, "end": 4800 } })), ("analyze", json!({ "tracks": ["host"], "post_insert": true, "master": false })),
        ("render", preset.clone()),
    ]);
    assert!(!tool(&tools, "insert").unwrap()["description"].as_str().unwrap().contains("PLUGINS ARE OFF"));
    // for a client, a parameter takes a number or a text
    let param = &tool(&tools, "insert").unwrap()["inputSchema"]["properties"]["params"]["additionalProperties"];
    assert_eq!(param["type"], json!(["number", "string"]), "{param}");
    assert!(tool(&tools, "plugins").unwrap()["annotations"]["readOnlyHint"] == true);
    for x in &r { assert_ne!(x["isError"], true, "{x}"); }
    assert_eq!(r[0]["structuredContent"]["params"][0]["title"], "Gain");
    assert_eq!(r[1]["structuredContent"]["report"]["set"][1]["text"], "-3.0 dB");
    assert_eq!(r[2]["structuredContent"]["plugins"][0]["track"], "host");
    let t = &r[3]["structuredContent"]["tracks"][0];
    let peak = |v: &Value| v["sample_peak_dbfs"].as_f64().unwrap();
    assert!((peak(&t["post_insert"]) - peak(&t["source"]) + 3.0).abs() < 0.01, "{t}");

    // the preset of an insert is not to be written over
    let mut project: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    project["tracks"][0]["inserts"][0]["preset"] = "x.vstpreset".into();
    std::fs::write(&file, project.to_string()).unwrap();
    let (_, r) = mcp(&file, &["--plugins"], &[("render", preset)]);
    assert!(r[0]["structuredContent"]["error"]["message"].as_str().unwrap().contains("the preset of insert"), "{}", r[0]);
}

#[test]
fn auto_needs_the_flag_for_a_project_with_plugins() {
    let s = Scratch::new("auto");
    let file = podcast(&s);
    let p = file.to_str().unwrap();
    ok(&["insert", p, "add", "host", "vst3", "--plugin", "Tapeh Test Gain"]);
    let auto = |extra: &[&str]| run(&[&["auto", p, "--goal", "Clean up this interview for release.", "--claude-bin", fake_claude(), "--json"], extra].concat());
    let o = auto(&[]);
    assert_eq!(o.status.code(), Some(2), "{}", err(&o));
    assert!(err(&o).contains("the project uses plugins (Tapeh Test Gain): start with --plugins"), "{}", err(&o));
    assert!(!s.0.join(".tapeh/auto-log.jsonl").exists() && !file.parent().unwrap().join(".tapeh/auto-log.jsonl").exists(), "no session was started");
    // with it the session's server and the checks afterwards run the plugin
    let o = auto(&["--plugins"]);
    assert_eq!(o.status.code(), Some(0), "{}{}", out(&o), err(&o));
    let log = std::fs::read_to_string(file.parent().unwrap().join(".tapeh/auto-log.jsonl")).unwrap();
    let start: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert!(start["event"]["mcp_config"]["mcpServers"]["tapeh"]["args"].as_array().unwrap().contains(&json!("--plugins")), "{start}");
    assert!(start["event"]["prompt"].as_str().unwrap().contains("plugins installed on this computer"));
}
