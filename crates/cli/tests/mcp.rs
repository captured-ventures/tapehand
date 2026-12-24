//! `tapeh mcp`: drive the built binary over stdio with raw JSON-RPC lines (no MCP client library),
//! the way Claude Code does.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use tapehand_wavio::{SampleFormat, WavSpec, SAMPLE_RATE};
use serde_json::{json, Value};

const TAPEH: &str = env!("CARGO_BIN_EXE_tapeh");
const TIMEOUT: Duration = Duration::from_secs(120);

struct Scratch {
    root: PathBuf,
}
impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("tapeh-mcp-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("proj/audio")).unwrap();
        // One second of a 1 kHz tone at -6 dBFS.
        let samples: Vec<f32> = (0..SAMPLE_RATE as usize).map(|i| (0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / SAMPLE_RATE as f64).sin()) as f32).collect();
        let spec = WavSpec { channels: 1, sample_rate: SAMPLE_RATE, format: SampleFormat::F32 };
        tapehand_wavio::write_file(root.join("proj/audio/tone.wav"), &spec, &samples).unwrap();
        std::fs::write(
            root.join("proj/demo.tapeh.json"),
            r#"{"version": 1, "sample_rate": 48000, "tracks": [{"id": "tone", "file": "audio/tone.wav", "gain_db": 0, "pan": 0, "mute": false}]}"#,
        )
        .unwrap();
        Self { root }
    }
    fn proj(&self) -> PathBuf { self.root.join("proj") }
    fn project_file(&self) -> PathBuf { self.proj().join("demo.tapeh.json") }
    fn project(&self) -> Value { serde_json::from_str(&std::fs::read_to_string(self.project_file()).unwrap()).unwrap() }
}
impl Drop for Scratch {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.root); }
}

/// A running `tapeh mcp`, with every stdout line kept.
struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stdout: Vec<String>,
    next_id: u64,
}

impl Server {
    fn start(s: &Scratch, extra: &[&str]) -> Self {
        let mut child = Command::new(TAPEH)
            .arg("mcp")
            .arg(s.project_file())
            .args(extra)
            .current_dir(&s.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let out = child.stdout.take().unwrap();
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for l in BufReader::new(out).lines() {
                let Ok(l) = l else { break };
                if tx.send(l).is_err() { break; }
            }
        });
        // Drain stderr (logs) so the server never blocks on it.
        let err = child.stderr.take().unwrap();
        std::thread::spawn(move || for _ in BufReader::new(err).lines() {});
        let mut srv = Server { child, stdin, lines, stdout: Vec::new(), next_id: 1 };
        let init = srv.request(
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "tapeh-test", "version": "0"}}),
        );
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18", "{init}");
        assert_eq!(init["result"]["serverInfo"]["name"], "tapeh", "{init}");
        assert!(init["result"]["capabilities"]["tools"].is_object(), "{init}");
        srv.notify("notifications/initialized", json!({}));
        srv
    }

    fn send(&mut self, msg: Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
    }

    fn notify(&mut self, method: &str, params: Value) { self.send(json!({"jsonrpc": "2.0", "method": method, "params": params})); }

    /// Send a request and wait for its response (other lines are kept, not answered).
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let line = self.lines.recv_timeout(TIMEOUT).unwrap_or_else(|_| panic!("no response to {method} (stdout so far: {:?})", self.stdout));
            self.stdout.push(line.clone());
            let v: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {line}"));
            if v["id"] == id { return v; }
        }
    }

    /// `tools/call`: the result (a tool result, error or not).
    fn call(&mut self, tool: &str, args: Value) -> Value {
        let r = self.request("tools/call", json!({"name": tool, "arguments": args}));
        assert!(r.get("error").is_none(), "{tool}: protocol error {r}");
        r["result"].clone()
    }

    /// Close stdin; the server exits 0. Every stdout line must have been a JSON-RPC message, one
    /// response per request.
    fn finish(mut self) -> Vec<String> {
        drop(self.stdin.take());
        let deadline = std::time::Instant::now() + TIMEOUT;
        let status = loop {
            if let Some(st) = self.child.try_wait().unwrap() { break st; }
            assert!(std::time::Instant::now() < deadline, "tapeh mcp did not exit after stdin closed");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "tapeh mcp exited with {status:?}");
        while let Ok(l) = self.lines.recv_timeout(Duration::from_secs(5)) { self.stdout.push(l); }
        for l in &self.stdout {
            let v: Value = serde_json::from_str(l).unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {l:?}"));
            assert_eq!(v["jsonrpc"], "2.0", "not a JSON-RPC message: {l}");
            assert!(v.get("result").is_some() || v.get("error").is_some() || v.get("method").is_some(), "not a JSON-RPC message: {l}");
        }
        assert_eq!(self.stdout.len() as u64, self.next_id - 1, "one response per request and nothing else: {:?}", self.stdout);
        self.stdout
    }
}

fn text_json(result: &Value) -> Value {
    let t = result["content"][0]["text"].as_str().unwrap_or_else(|| panic!("no text content: {result}"));
    serde_json::from_str(t).unwrap()
}

#[test]
fn tools_list_and_calls() {
    let s = Scratch::new("calls");
    let mut srv = Server::start(&s, &[]);

    // Every registry op is a tool with an object schema and the right hints.
    let list = srv.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap_or_else(|| panic!("{list}")).clone();
    // (plugins are off without --plugins)
    let ops: Vec<_> = tapehand_ops::registry().iter().filter(|o| o.name != "plugins").collect();
    assert_eq!(tools.len(), ops.len());
    for op in ops {
        let t = tools.iter().find(|t| t["name"] == op.name).unwrap_or_else(|| panic!("no tool {}", op.name));
        let said = t["description"].as_str().unwrap();
        assert!(if op.name == "insert" { said.starts_with(op.description) && said.contains("PLUGINS ARE OFF") } else { said == op.description }, "{}: {said}", op.name);
        let schema = &t["inputSchema"];
        assert_eq!(schema["type"], "object", "{}: {schema}", op.name);
        for k in ["oneOf", "anyOf", "allOf"] { assert!(schema.get(k).is_none(), "{}: root {k}", op.name); }
        // The op's own argument names are all there.
        let props = schema["properties"].as_object().unwrap();
        for name in op.args_schema()["properties"].as_object().into_iter().flat_map(|p| p.keys()) {
            assert!(props.contains_key(name), "{}: no property {name}", op.name);
        }
        let a = &t["annotations"];
        match op.kind {
            tapehand_ops::Kind::Read => assert_eq!(a["readOnlyHint"], true, "{}", op.name),
            tapehand_ops::Kind::Write => assert_eq!((&a["readOnlyHint"], &a["destructiveHint"]), (&json!(false), &json!(false)), "{}", op.name),
            tapehand_ops::Kind::Destructive => assert_eq!(a["destructiveHint"], true, "{}", op.name),
        }
    }
    let edit = tools.iter().find(|t| t["name"] == "edit").unwrap();
    assert_eq!(edit["inputSchema"]["properties"]["action"]["enum"], json!(["cut", "keep_only", "uncut"]));
    assert!(edit["inputSchema"]["properties"]["dry_run"].is_object());

    // A read op.
    let r = srv.call("info", json!({}));
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(r["structuredContent"]["tracks"][0]["id"], "tone");
    assert_eq!(r["structuredContent"]["tracks"][0]["frames"], SAMPLE_RATE as u64);
    assert_eq!(text_json(&r), r["structuredContent"]);

    // A write op changes the project file; a dry run doesn't.
    let r = srv.call("set", json!({"target": "ch/tone/main/gain", "value": -3, "dry_run": true}));
    assert_eq!(r["structuredContent"]["written"], false, "{r}");
    assert_eq!(s.project()["tracks"][0]["gain_db"], 0.0);
    let r = srv.call("set", json!({"target": "ch/tone/main/gain", "value": -6}));
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(r["structuredContent"]["written"], true);
    assert_eq!(r["structuredContent"]["changes"][0]["path"], "/tracks/0/gain_db");
    assert_eq!(s.project()["tracks"][0]["gain_db"], -6.0);
    assert_eq!(s.project()["history"].as_array().unwrap().len(), 1);

    // Errors are tool results with the exit-code class.
    let r = srv.call("set", json!({"target": "ch/nobody/main/gain", "value": 1}));
    assert_eq!(r["isError"], true, "{r}");
    assert_eq!(r["structuredContent"]["error"]["code"], 3);
    assert_eq!(r["structuredContent"]["error"]["kind"], "validation");
    let r = srv.call("set", json!({"target": "ch/tone/main/gain", "value": -6, "bogus": 1}));
    assert_eq!(r["structuredContent"]["error"]["code"], 2, "{r}");

    // Paths outside the project directory are refused before the op runs.
    let outside = s.root.join("escape.wav");
    for bad in ["../escape.wav".to_string(), outside.to_string_lossy().into_owned()] {
        let r = srv.call("render", json!({"output": bad}));
        assert_eq!(r["isError"], true, "{r}");
        assert_eq!(r["structuredContent"]["error"]["code"], 2);
        assert!(r["structuredContent"]["error"]["message"].as_str().unwrap().contains("outside the project directory"), "{r}");
    }
    assert!(!outside.exists());
    // the same for a list of files that are only read
    let r = srv.call("detect", json!({ "kind": "loop", "files": ["../x.wav"] }));
    assert!(r["isError"] == true && r.to_string().contains("outside the project directory"), "{r}");
    // An output may not overwrite the project file or a track's audio.
    let tone = std::fs::read(s.proj().join("audio/tone.wav")).unwrap();
    std::fs::write(s.proj().join("other.tapeh.json"), "{}").unwrap();
    for (out, what) in [("audio/tone.wav", "audio file of track"), ("other.tapeh.json", "another project"), ("demo.tapeh.json", "the project file"), (".tapeh/x.wav", ".tapeh")] {
        let r = srv.call("render", json!({"output": out, "range": null}));
        assert_eq!(r["structuredContent"]["error"]["code"], 2, "{r}");
        assert!(r["structuredContent"]["error"]["message"].as_str().unwrap().contains(what), "{r}");
    }
    assert_eq!(std::fs::read(s.proj().join("audio/tone.wav")).unwrap(), tone);
    assert_eq!(std::fs::read(s.proj().join("other.tapeh.json")).unwrap(), b"{}");

    // No gate without --auto-mode: a full render runs.
    let r = srv.call("render", json!({"output": "mix.wav"}));
    assert_eq!(r["isError"], false, "{r}");
    assert!(s.proj().join("mix.wav").exists());
    let sha = r["structuredContent"]["sha256"].clone();

    // Resources.
    let r = srv.request("resources/read", json!({"uri": "tapeh://project"}));
    let p: Value = serde_json::from_str(r["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(p["tracks"][0]["gain_db"], -6.0);
    let r = srv.request("resources/read", json!({"uri": "tapeh://render/latest"}));
    let rep: Value = serde_json::from_str(r["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(rep["sha256"], sha);

    // An unknown tool is a protocol error.
    let r = srv.request("tools/call", json!({"name": "nope", "arguments": {}}));
    assert!(r["error"].is_object(), "{r}");

    srv.finish();
}

#[test]
fn approval_gate_in_auto_mode() {
    let s = Scratch::new("gate");
    let mut srv = Server::start(&s, &["--auto-mode", "--max-cut-seconds", "0.5"]);
    let pending_file = s.proj().join(".tapeh/pending.json");
    // A call that is held doesn't run, so its output is checked before it is put on the list.
    for out in ["audio/tone.wav", "demo.tapeh.json", ".tapeh/x.wav"] {
        let r = srv.call("render", json!({"output": out}));
        assert_eq!(r["structuredContent"]["error"]["code"], 2, "{r}");
    }
    assert!(!pending_file.exists());

    // A full render is not run; it is queued.
    let r = srv.call("render", json!({"output": "final.wav"}));
    assert_eq!(r["isError"], false, "{r}");
    let c = &r["structuredContent"];
    assert_eq!(c["status"], "needs_approval", "{r}");
    assert_eq!(c["kind"], "full_render");
    assert_eq!(c["pending_id"], "p1");
    // Nobody asks the user after this session, so the agent is told how they can answer.
    let next = c["next"].as_str().unwrap();
    for t in [format!("tell them to run `tapeh requests \"{}\"`", s.project_file().display()), "waits as request p1".into(), "don't give it yourself".into()] { assert!(next.contains(&t), "{t}: {next}"); }
    assert!(!next.contains("will be asked") && !next.contains("tapeh approve"), "{next}");
    assert!(!s.proj().join("final.wav").exists());
    let pending: Value = serde_json::from_str(&std::fs::read_to_string(&pending_file).unwrap()).unwrap();
    assert_eq!(pending["items"][0]["op"], "render");
    assert_eq!(pending["items"][0]["project"], "demo.tapeh.json");
    assert_eq!(pending["items"][0]["args"]["output"], "final.wav");
    // Asking again doesn't queue it twice.
    let r = srv.call("render", json!({"output": "final.wav"}));
    assert_eq!(r["structuredContent"]["pending_id"], "p1");

    // A call the op would reject is an error, not a queued item.
    let r = srv.call("render", json!({"outptu": "final.wav"}));
    assert_eq!(r["structuredContent"]["error"]["code"], 2, "{r}");
    let r = srv.call("render", json!({}));
    assert_eq!(r["structuredContent"]["error"]["code"], 2, "{r}");

    // A dry run is never gated (it writes nothing).
    let r = srv.call("render", json!({"output": "final.wav", "dry_run": true}));
    assert_eq!(r["structuredContent"]["dry_run"], true, "{r}");
    assert!(!s.proj().join("final.wav").exists());

    // A preview (range) runs.
    let list = srv.request("tools/list", json!({}));
    let render = list["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "render").unwrap().clone();
    assert!(render["description"].as_str().unwrap().contains("APPROVAL GATE"));
    assert!(render["inputSchema"]["properties"]["range"].is_object(), "{render}");
    let r = srv.call("render", json!({"output": "preview.wav", "range": {"start": 0, "end": "0.25s"}}));
    assert_eq!(r["isError"], false, "{r}");
    assert!(r["structuredContent"].get("status").is_none(), "{r}");
    assert!(s.proj().join("preview.wav").exists());
    assert!(!pending_file.exists() || std::fs::read_to_string(&pending_file).unwrap().matches("\"id\"").count() == 1);

    // A cut longer than --max-cut-seconds is queued (times as samples), a short one runs.
    let r = srv.call("edit", json!({"action": "cut", "start": "0.1s", "end": "0.9s", "reason": "test"}));
    let c = &r["structuredContent"];
    assert_eq!(c["status"], "needs_approval", "{r}");
    assert_eq!(c["kind"], "long_cut");
    assert_eq!(c["args"]["start"], 4800);
    assert_eq!(c["args"]["end"], 43200);
    assert_eq!(c["regions"][0]["start"], 4800);
    assert!(s.project()["timeline"]["edits"].as_array().is_none_or(|e| e.is_empty()));
    let r = srv.call("edit", json!({"action": "cut", "start": "0.1s", "end": "0.3s"}));
    assert_eq!(r["structuredContent"]["written"], true, "{r}");
    assert_eq!(s.project()["timeline"]["edits"].as_array().unwrap().len(), 1);
    // A short cut next to it that makes one region longer than the limit is gated too.
    let r = srv.call("edit", json!({"action": "cut", "start": "0.3s", "end": "0.65s"}));
    assert_eq!(r["structuredContent"]["kind"], "long_cut", "{r}");
    assert_eq!(r["structuredContent"]["regions"][0]["start"], 4800);
    assert_eq!(r["structuredContent"]["regions"][0]["end"], 31200);
    assert_eq!(s.project()["timeline"]["edits"].as_array().unwrap().len(), 1);
    // keep_only cuts to the end of time, but only the audio it removes counts: 0.6..1.0 s is 0.4 s.
    let r = srv.call("edit", json!({"action": "keep_only", "start": 0, "end": "0.6s"}));
    assert_eq!(r["structuredContent"]["written"], true, "{r}");
    let r = srv.call("undo", json!({}));
    assert_eq!(r["structuredContent"]["written"], true, "{r}");

    // init --force on the served project would replace it.
    let r = srv.call("init", json!({"force": true}));
    assert_eq!(r["structuredContent"]["kind"], "replace_project", "{r}");
    assert_eq!(s.project()["tracks"][0]["id"], "tone");

    let pending: Value = serde_json::from_str(&std::fs::read_to_string(&pending_file).unwrap()).unwrap();
    let kinds: Vec<&str> = pending["items"].as_array().unwrap().iter().map(|i| i["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["full_render", "long_cut", "long_cut", "replace_project"]);
    srv.finish();
}

#[test]
fn yes_turns_the_gate_off() {
    let s = Scratch::new("yes");
    let mut srv = Server::start(&s, &["--auto-mode", "--yes"]);
    let r = srv.call("render", json!({"output": "final.wav"}));
    assert_eq!(r["isError"], false, "{r}");
    assert!(r["structuredContent"].get("status").is_none(), "{r}");
    assert!(s.proj().join("final.wav").exists());
    assert!(!s.proj().join(".tapeh").exists());
    srv.finish();
}

#[test]
fn gate_counts_long_or_most_of_program_ranges_as_full_renders() {
    let s = Scratch::new("range");
    // The program is 1 s; previews longer than 0.3 s count as full renders.
    let mut srv = Server::start(&s, &["--auto-mode", "--max-preview-seconds", "0.3"]);
    for (end, why) in [("1s", "100%"), ("0.95s", "95%"), ("5s", "past the end: 100%")] {
        let r = srv.call("render", json!({"output": "almost.wav", "range": {"start": 0, "end": end}}));
        let c = &r["structuredContent"];
        assert_eq!(c["status"], "needs_approval", "{why}: {r}");
        assert_eq!(c["kind"], "full_render", "{why}: {r}");
        assert!(c["share"].as_f64().unwrap() >= 0.9, "{why}: {r}");
        assert_eq!(c["program_frames"], SAMPLE_RATE as u64, "{why}: {r}");
    }
    assert!(!s.proj().join("almost.wav").exists());
    // 40% of the program, but longer than --max-preview-seconds.
    let r = srv.call("render", json!({"output": "long.wav", "range": {"start": "0.5s", "end": "0.9s"}}));
    assert_eq!(r["structuredContent"]["kind"], "full_render", "{r}");
    assert!(r["structuredContent"]["reason"].as_str().unwrap().contains("40%"), "{r}");
    // A short preview still runs, into a folder that doesn't exist yet (created inside the project).
    let r = srv.call("render", json!({"output": "renders/previews/p1.wav", "range": {"start": "0.1s", "end": "0.35s"}}));
    assert_eq!(r["isError"], false, "{r}");
    assert!(r["structuredContent"].get("status").is_none(), "{r}");
    assert!(s.proj().join("renders/previews/p1.wav").exists());
    // A dry run creates no folder.
    let r = srv.call("render", json!({"output": "dry/x.wav", "range": {"start": 0, "end": "0.1s"}, "dry_run": true}));
    assert_eq!(r["structuredContent"]["dry_run"], true, "{r}");
    assert!(!s.proj().join("dry").exists());
    let pending: Value = serde_json::from_str(&std::fs::read_to_string(s.proj().join(".tapeh/pending.json")).unwrap()).unwrap();
    assert_eq!(pending["items"].as_array().unwrap().len(), 4);
    srv.finish();

    // Without the gate a full-length range runs, and makes its folder too.
    let mut srv = Server::start(&s, &[]);
    let r = srv.call("render", json!({"output": "out/full.wav", "range": {"start": 0, "end": "1s"}}));
    assert_eq!(r["isError"], false, "{r}");
    assert!(s.proj().join("out/full.wav").exists());
    srv.finish();
}

/// What counts is the audio in the file, not the length its header states.
#[test]
fn gate_measures_the_audio_a_flac_file_has() {
    let clean = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../media/tests/data/stereo48.flac")).unwrap(); // 1 s
    let project = |name: &str, flac: &[u8]| {
        let s = Scratch::new(name);
        std::fs::write(s.proj().join("audio/a.flac"), flac).unwrap();
        std::fs::write(s.project_file(), r#"{"version": 1, "sample_rate": 48000, "tracks": [{"id": "a", "file": "audio/a.flac"}]}"#).unwrap();
        s
    };

    // Cut off in the middle: less than half a second is left of the second its header states.
    let s = project("flac-cut", &clean[..clean.len() / 2]);
    let mut srv = Server::start(&s, &["--auto-mode"]);
    let r = srv.call("render", json!({"output": "all.wav", "range": {"start": 0, "end": "0.5s"}}));
    assert_eq!(r["structuredContent"]["kind"], "full_render", "{r}");
    assert!(r["structuredContent"]["program_frames"].as_u64().unwrap() < 24_000, "{r}");
    assert!(!s.proj().join("all.wav").exists());
    srv.finish();

    // The header states a tenth of a second (the last 36 bits before the checksum in the first block).
    let mut short = clean.clone();
    short[21] &= 0xF0;
    short[22..26].copy_from_slice(&4800u32.to_be_bytes());
    let s = project("flac-short", &short);
    let played = tapehand_media::decode_file(s.proj().join("audio/a.flac")).unwrap().frames() as u64;
    let mut srv = Server::start(&s, &["--auto-mode", "--max-cut-seconds", "0.05"]);
    let info = srv.call("info", json!({"files": true}));
    assert_eq!(info["structuredContent"]["tracks"][0]["frames"], played, "{info}");
    let r = srv.call("edit", json!({"action": "cut", "start": "0.2s", "end": "0.9s"}));
    assert_eq!(r["structuredContent"]["status"], "needs_approval", "{r}");
    srv.finish();
}

#[test]
fn gate_counts_the_cut_total_of_the_session() {
    let s = Scratch::new("total");
    let mut srv = Server::start(&s, &["--auto-mode", "--max-cut-seconds", "0.5", "--max-cut-total-seconds", "0.5"]);
    let edits = |s: &Scratch| s.project()["timeline"]["edits"].as_array().map_or(0, Vec::len);
    // 0.2 s, then 0.2 s more: 0.4 s in total, under the limit.
    let r = srv.call("edit", json!({"action": "cut", "start": "0.1s", "end": "0.3s"}));
    assert_eq!(r["structuredContent"]["written"], true, "{r}");
    let r = srv.call("edit", json!({"action": "cut", "start": "0.5s", "end": "0.7s"}));
    assert_eq!(r["structuredContent"]["written"], true, "{r}");
    // Each region is short, but this one brings the total to 0.55 s.
    let r = srv.call("edit", json!({"action": "cut", "start": "0.8s", "end": "0.95s"}));
    let c = &r["structuredContent"];
    assert_eq!(c["status"], "needs_approval", "{r}");
    assert_eq!(c["kind"], "cut_total", "{r}");
    assert!((c["total_s"].as_f64().unwrap() - 0.55).abs() < 1e-9, "{r}");
    assert!((c["this_call_s"].as_f64().unwrap() - 0.15).abs() < 1e-9, "{r}");
    assert_eq!(c["args"]["start"], 38400, "{r}");
    assert_eq!(edits(&s), 2);
    // Restoring material lowers the total: now it fits.
    let r = srv.call("edit", json!({"action": "uncut", "start": "0.1s", "end": "0.3s"}));
    assert_eq!(r["structuredContent"]["written"], true, "{r}");
    let r = srv.call("edit", json!({"action": "cut", "start": "0.8s", "end": "0.95s"}));
    assert_eq!(r["structuredContent"]["written"], true, "{r}");
    // keep_only removes everything outside 0.15..0.9 s: clipped to the 1 s source (0.9..0.95 is
    // cut already), that is 0.15 + 0.05 s of new material, 0.55 s in total with the 0.2 + 0.15 s
    // cut already: gated as a total.
    let r = srv.call("edit", json!({"action": "keep_only", "start": "0.15s", "end": "0.9s"}));
    assert_eq!(r["structuredContent"]["kind"], "cut_total", "{r}");
    assert!((r["structuredContent"]["total_s"].as_f64().unwrap() - 0.55).abs() < 1e-9, "{r}");
    assert!((r["structuredContent"]["this_call_s"].as_f64().unwrap() - 0.2).abs() < 1e-9, "{r}");
    // keep_only from 0.1 s: exactly 0.5 s in total, which is allowed (more than the limit is gated).
    let r = srv.call("edit", json!({"action": "keep_only", "start": "0.1s", "end": "0.9s", "dry_run": true}));
    assert_eq!(r["structuredContent"]["dry_run"], true, "{r}");
    // A dry run is never gated.
    let r = srv.call("edit", json!({"action": "keep_only", "start": "0.15s", "end": "0.9s", "dry_run": true}));
    assert_eq!(r["structuredContent"]["dry_run"], true, "{r}");
    srv.finish();

    // One call over the total on its own (its regions are each under --max-cut-seconds):
    // keep_only of the middle cuts 0.3 s at each end.
    let s = Scratch::new("total1");
    let mut srv = Server::start(&s, &["--auto-mode", "--max-cut-seconds", "0.5", "--max-cut-total-seconds", "0.5"]);
    let r = srv.call("edit", json!({"action": "keep_only", "start": "0.3s", "end": "0.7s"}));
    assert_eq!(r["structuredContent"]["kind"], "cut_total", "{r}");
    assert!((r["structuredContent"]["this_call_s"].as_f64().unwrap() - 0.6).abs() < 1e-9, "{r}");
    assert!(s.project()["timeline"]["edits"].as_array().is_none_or(|e| e.is_empty()));
    srv.finish();

    // The total counts from when the server started: cuts made before don't count.
    let mut srv = Server::start(&s, &["--auto-mode", "--max-cut-seconds", "0.5", "--max-cut-total-seconds", "0.5"]);
    drop(srv.call("edit", json!({"action": "cut", "start": "0.1s", "end": "0.4s"})));
    srv.finish();
    let mut srv = Server::start(&s, &["--auto-mode", "--max-cut-seconds", "0.5", "--max-cut-total-seconds", "0.5"]);
    let r = srv.call("edit", json!({"action": "cut", "start": "0.5s", "end": "0.8s"}));
    assert_eq!(r["structuredContent"]["written"], true, "{r}");
    srv.finish();
}

/// `tapeh <args>` in the project's folder: exit code, the report, and what a person is shown.
fn tapeh(s: &Scratch, args: &[&str]) -> (i32, Value, String) {
    let run = |json: &[&str]| Command::new(TAPEH).args(args).args(json).current_dir(s.proj()).output().unwrap();
    let o = run(&["--json"]);
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    (o.status.code().unwrap(), serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{args:?}: {e}: {err}")), err)
}

fn waiting(s: &Scratch) -> Vec<String> {
    let (code, r, _) = tapeh(s, &["requests", "demo.tapeh.json"]);
    assert_eq!(code, 0, "{r}");
    r["requests"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_string()).collect()
}

/// Hold these calls, in a session of their own.
fn hold(s: &Scratch, calls: &[(&str, Value)]) {
    let mut srv = Server::start(s, &["--auto-mode", "--max-cut-seconds", "0.1"]);
    for (tool, args) in calls {
        let r = srv.call(tool, args.clone());
        assert_eq!(r["structuredContent"]["status"], "needs_approval", "{tool} {args}: {r}");
    }
    srv.finish();
}

#[test]
fn the_user_approves_or_rejects_after_the_session() {
    let s = Scratch::new("requests");
    let list = |json: bool| {
        let mut c = Command::new(TAPEH);
        c.args(["requests", "demo.tapeh.json"]).current_dir(s.proj());
        if json { c.arg("--json"); }
        String::from_utf8(c.output().unwrap().stdout).unwrap()
    };
    assert_eq!(list(false).trim(), "nothing is waiting for your approval");
    hold(&s, &[("render", json!({ "output": "renders/final.wav" })), ("edit", json!({ "action": "cut", "start": "0.2s", "end": "0.6s" })), ("render", json!({ "output": "renders/other.wav" }))]);
    assert_eq!(waiting(&s), ["p1", "p2", "p3"]);
    let text = list(false);
    for t in ["3 requests are waiting", "p1 render (full_render) output renders/final.wav", "a full render (no range)", "tapeh approve \"demo.tapeh.json\" p1", "tapeh reject \"demo.tapeh.json\" p1", "p2 edit (long_cut) cut 0.20..0.60 s"] {
        assert!(text.contains(t), "{t}: {text}");
    }

    assert!(text.contains(r#"arguments: {"output":"renders/final.wav"}"#), "{text}");

    // A dry run says what it would do and changes nothing.
    let (code, r, _) = tapeh(&s, &["approve", "demo.tapeh.json", "p1", "--dry-run"]);
    assert_eq!((code, &r["executed"], &r["result"]["dry_run"]), (0, &json!(false), &json!(true)), "{r}");
    tapeh(&s, &["reject", "demo.tapeh.json", "p1", "--dry-run"]);
    assert!(!s.proj().join("renders").exists());
    assert_eq!(waiting(&s), ["p1", "p2", "p3"]);

    // Approved: it runs, and leaves the list.
    let (code, r, _) = tapeh(&s, &["approve", "demo.tapeh.json", "p1"]);
    assert_eq!(code, 0, "{r}");
    assert_eq!((&r["decision"], &r["executed"], &r["result"]["frames"]), (&json!("approved"), &json!(true), &json!(48_000)), "{r}");
    assert!(s.proj().join("renders/final.wav").is_file());
    assert_eq!(waiting(&s), ["p2", "p3"]);
    let (code, r, _) = tapeh(&s, &["approve", "demo.tapeh.json", "p2"]);
    assert_eq!((code, &r["result"]["written"]), (0, &json!(true)), "{r}");
    assert_eq!(s.project()["timeline"]["edits"].as_array().unwrap().len(), 1);

    // Rejected: nothing runs, and it leaves the list.
    let (code, r, _) = tapeh(&s, &["reject", "demo.tapeh.json", "p3"]);
    assert_eq!((code, &r["decision"], &r["executed"]), (0, &json!("rejected"), &json!(false)), "{r}");
    assert!(!s.proj().join("renders/other.wav").exists());
    assert!(waiting(&s).is_empty());

    // An answered one is gone, and its id isn't given to another request.
    let (code, r, _) = tapeh(&s, &["approve", "demo.tapeh.json", "p1"]);
    assert_eq!(code, 3, "{r}");
    assert!(r["error"]["message"].as_str().unwrap().contains("no request \"p1\""), "{r}");
    hold(&s, &[("render", json!({ "output": "renders/final.wav" }))]);
    assert_eq!(waiting(&s), ["p4"]);
    // A mistyped project isn't an empty list.
    for args in [&["requests", "dmo.tapeh.json"][..], &["approve", "dmo.tapeh.json", "p4"], &["reject", "dmo.tapeh.json", "p4"]] {
        let (code, r, _) = tapeh(&s, args);
        assert_eq!(code, 4, "{r}");
        assert!(r["error"]["message"].as_str().unwrap().contains("there is no project file"), "{r}");
    }
}

/// What an agent writes can't clear the line and show another one in its place.
#[test]
fn a_request_cannot_draw_on_the_terminal() {
    let s = Scratch::new("requests-escape");
    hold(&s, &[("render", json!({ "output": "a.wav\u{1b}[2K\rp1 render output b.wav", "bus": "x\u{9b}2K" }))]);
    let o = Command::new(TAPEH).args(["requests", "demo.tapeh.json"]).current_dir(s.proj()).output().unwrap();
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(text.contains("a.wav?[2K?p1 render"), "{text:?}");
    assert!(!text.chars().any(|c| c.is_control() && c != '\n' && c != '\r') && !text.contains("wav\r"), "{text:?}");
}

#[test]
fn a_held_undo_is_dropped() {
    let s = Scratch::new("requests-undo");
    let op = |op: &str, args: Value| tapehand_ops::run_file(&s.project_file(), op, args, false).unwrap();
    op("edit", json!({ "action": "cut", "start": "0.2s", "end": "0.6s" }));
    op("edit", json!({ "action": "uncut", "start": "0.2s", "end": "0.6s" }));
    hold(&s, &[("undo", json!({}))]); // it would bring the cut back
    op("set", json!({ "target": "mix/main/gain", "value": -3 }));
    let before = s.project();
    let (code, r, _) = tapeh(&s, &["approve", "demo.tapeh.json", "p1"]);
    assert_eq!((code, &r["decision"], &r["executed"]), (0, &json!("dropped"), &json!(false)), "{r}");
    assert_eq!(s.project(), before, "the change made since is not undone");
    assert!(waiting(&s).is_empty());
}

/// The list is a file anyone can edit: what it says is checked like a call from the agent.
#[test]
fn an_edited_request_is_refused() {
    let s = Scratch::new("requests-edited");
    hold(&s, &[("render", json!({ "output": "renders/final.wav" }))]);
    let list = s.proj().join(".tapeh/pending.json");
    let held = std::fs::read_to_string(&list).unwrap();
    let before = || (std::fs::read(s.proj().join("audio/tone.wav")).unwrap(), std::fs::read(s.project_file()).unwrap());
    let was = before();
    let outside = s.root.join("elsewhere");
    std::fs::create_dir_all(&outside).unwrap();
    let there = outside.join("x.wav");
    for (output, what) in [
        ("../elsewhere/x.wav", "outside the project directory"),
        (there.to_str().unwrap(), "outside the project directory"),
        ("audio/tone.wav", "the audio file of track"),
        ("demo.tapeh.json", "the project file"),
        (".tapeh/pending.json", "in .tapeh"),
    ] {
        let mut v: Value = serde_json::from_str(&held).unwrap();
        v["items"][0]["args"]["output"] = output.into();
        std::fs::write(&list, v.to_string()).unwrap();
        let (code, r, _) = tapeh(&s, &["approve", "demo.tapeh.json", "p1"]);
        assert_eq!(code, 2, "{output}: {r}");
        let m = r["error"]["message"].as_str().unwrap();
        assert!(m.contains(what) && m.contains("still waiting"), "{output}: {m}");
        assert_eq!(before(), was, "{output}");
        assert!(!there.exists());
        assert_eq!(waiting(&s), ["p1"]);
    }
    // Another op than the agent could have asked for is not a way round it either.
    std::fs::write(&list, held.replace("\"render\"", "\"nonsense\"")).unwrap();
    assert_eq!(tapeh(&s, &["approve", "demo.tapeh.json", "p1"]).0, 2);

    // A folder the user allows, as for the server.
    let mut v: Value = serde_json::from_str(&held).unwrap();
    v["items"][0]["args"]["output"] = there.to_str().unwrap().into();
    std::fs::write(&list, v.to_string()).unwrap();
    let (code, r, _) = tapeh(&s, &["approve", "demo.tapeh.json", "p1", "--allow-paths", outside.to_str().unwrap()]);
    assert_eq!(code, 0, "{r}");
    assert!(there.is_file());
}
