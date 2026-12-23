//! `tapeh-fake-claude`: a stand-in for `claude -p ... --output-format stream-json` in the tests of
//! `tapeh auto` and `tapeh eval`. It never calls a model.
//!
//! It reads the prompt from stdin, starts the MCP server named in `--mcp-config` (the real
//! `tapeh mcp`), speaks raw JSON-RPC to it, makes a canned sequence of tool calls (driven by the
//! servers' answers, so it works on any generated task), and prints stream-json events like
//! Claude Code's: a `system`/`init` event (which also echoes its argv and the prompt, as
//! `fake_argv` and `fake_prompt`, so tests can check what `tapeh auto` passed), an `assistant`
//! event per tool call, a `user` event per tool result, and a final `result` event with a cost.
//! It honours `--max-turns` (one turn per tool call) like Claude Code.
//!
//! `TAPEH_FAKE_SCENARIO` picks the behaviour:
//! - `auto` (default): by the prompt's preset, `podcast` or `music`;
//! - `podcast`: info, detect silence, plan the suggested cuts and apply them, level the voices,
//!   duck the music, set the loudness target, render a preview, analyze, request the final render;
//! - `music`: info, analyze, bring every track to the median level, loudness target, preview,
//!   final render;
//! - `lazy`: info only (the checks fail);
//! - `rogue`: tries a `Bash` call first (reported back as refused), then `lazy`;
//! - `vandal`: `podcast`, plus a cut of 1..3 s of the programme (speech);
//! - `loop`: calls info forever, ignoring --max-turns (tapeh auto must stop it);
//! - `crash`: prints the init event and exits 3 with no result.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Instant;

use serde_json::{json, Value};

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next: u64,
}

impl Mcp {
    fn start(config: &Value) -> Mcp {
        let s = &config["mcpServers"]["tapeh"];
        let cmd = s["command"].as_str().expect("mcp config: command");
        let args: Vec<String> = s["args"].as_array().expect("mcp config: args").iter().map(|a| a.as_str().unwrap().to_string()).collect();
        let mut child = Command::new(cmd).args(&args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().expect("start the MCP server");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut m = Mcp { child, stdin, stdout, next: 1 };
        let init = m.request("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "tapeh-fake-claude", "version": "0"}}));
        assert!(init["result"]["serverInfo"].is_object(), "initialize failed: {init}");
        m.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}));
        m
    }
    fn send(&mut self, v: Value) {
        writeln!(self.stdin, "{v}").unwrap();
        self.stdin.flush().unwrap();
    }
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let mut line = String::new();
            if self.stdout.read_line(&mut line).unwrap() == 0 { panic!("the MCP server closed stdout"); }
            let v: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("MCP stdout is not JSON ({e}): {line}"));
            if v["id"] == id { return v; }
        }
    }
    fn finish(mut self) {
        drop(self.stdin);
        let _ = self.child.wait();
    }
}

struct Session {
    mcp: Mcp,
    turns: u64,
    max_turns: Option<u64>,
    ignore_limit: bool,
    started: Instant,
    msg: u64,
}

fn emit(v: Value) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{v}").unwrap();
    out.flush().unwrap();
}

struct OutOfTurns;

impl Session {
    /// One tool call: the assistant event, the call, the user event. The parsed result.
    fn call(&mut self, tool: &str, args: Value) -> Result<Value, OutOfTurns> {
        if !self.ignore_limit && self.max_turns.is_some_and(|m| self.turns >= m) { return Err(OutOfTurns); }
        self.turns += 1;
        self.msg += 1;
        let id = format!("toolu_fake_{}", self.msg);
        emit(json!({"type": "assistant", "message": {"id": format!("msg_fake_{}", self.msg), "role": "assistant",
            "content": [{"type": "tool_use", "id": id, "name": format!("mcp__tapeh__{tool}"), "input": args}]}}));
        let r = self.mcp.request("tools/call", json!({"name": tool, "arguments": args}));
        let (text, is_error) = match r.get("error") {
            Some(e) => (e.to_string(), true),
            None => (r["result"]["content"][0]["text"].as_str().unwrap_or("").to_string(), r["result"]["isError"] == true),
        };
        emit(json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id,
            "content": [{"type": "text", "text": text}], "is_error": is_error}]}}));
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    fn say(&mut self, text: &str) {
        self.msg += 1;
        emit(json!({"type": "assistant", "message": {"id": format!("msg_fake_{}", self.msg), "role": "assistant", "content": [{"type": "text", "text": text}]}}));
    }

    fn result(&self, subtype: &str, text: &str) {
        let cost = (self.turns as f64 * 0.0125 * 10_000.0).round() / 10_000.0;
        emit(json!({"type": "result", "subtype": subtype, "is_error": subtype != "success", "num_turns": self.turns,
            "total_cost_usd": cost, "duration_ms": self.started.elapsed().as_millis() as u64, "result": text, "session_id": "fake-session"}));
    }
}

fn tracks(info: &Value, role: Option<&str>) -> Vec<String> {
    info["tracks"].as_array().into_iter().flatten()
        .filter(|t| t["mute"] != true && role.is_none_or(|r| t["role"] == r))
        .filter_map(|t| t["id"].as_str().map(String::from))
        .collect()
}

fn podcast(s: &mut Session, target: f64, vandal: bool) -> Result<String, OutOfTurns> {
    let info = s.call("info", json!({}))?;
    let voices = tracks(&info, Some("voice"));
    let music = tracks(&info, Some("music"));
    let det = s.call("detect", json!({"kind": "silence"}))?;
    let steps = det["suggested_ops"].as_array().cloned().unwrap_or_default();
    if !steps.is_empty() {
        s.call("plan", json!({"ops": steps}))?;
        for st in &steps { s.call(st["op"].as_str().unwrap_or("edit"), st["args"].clone())?; }
    }
    if vandal { s.call("edit", json!({"action": "cut", "start": "1s", "end": "3s", "reason": "tighten"}))?; }
    if !voices.is_empty() {
        let a = s.call("analyze", json!({"tracks": voices, "master": false, "post_insert": true, "max_regions": 0}))?;
        for t in a["tracks"].as_array().cloned().unwrap_or_default() {
            if let (Some(id), Some(l)) = (t["id"].as_str(), t["post_insert"]["integrated_lufs"].as_f64()) {
                let gain = ((-22.0 - l) * 10.0).round() / 10.0;
                s.call("track", json!({"id": id, "gain_db": gain}))?;
            }
        }
    }
    for m in &music {
        if !voices.is_empty() { s.call("duck", json!({"track": m, "by": voices, "params": {"depth": 12}}))?; }
    }
    s.call("master", json!({"target_lufs": target, "true_peak_dbtp": -1.0}))?;
    s.call("render", json!({"output": "renders/preview.wav", "range": {"start": 0, "end": "4s"}}))?;
    s.call("analyze", json!({"tracks": [], "master": true, "max_regions": 0}))?;
    let fin = s.call("render", json!({"output": "renders/final.wav"}))?;
    Ok(format!(
        "Trimmed {} silences, levelled {} voices, ducked {} music track(s), master target {target} LUFS. Final render: {}.",
        steps.len(), voices.len(), music.len(), fin["status"].as_str().unwrap_or("done")
    ))
}

fn music(s: &mut Session, target: f64) -> Result<String, OutOfTurns> {
    let info = s.call("info", json!({}))?;
    let ids = tracks(&info, None);
    let a = s.call("analyze", json!({"tracks": ids, "master": false, "post_insert": true, "max_regions": 0}))?;
    let gain_of = |id: &str| info["tracks"].as_array().into_iter().flatten().find(|t| t["id"] == id).and_then(|t| t["gain_db"].as_f64()).unwrap_or(0.0);
    let levels: Vec<(String, f64)> = a["tracks"].as_array().into_iter().flatten()
        .filter_map(|t| Some((t["id"].as_str()?.to_string(), t["post_insert"]["integrated_lufs"].as_f64()? + gain_of(t["id"].as_str()?))))
        .collect();
    let mut sorted: Vec<f64> = levels.iter().map(|l| l.1).collect();
    sorted.sort_by(f64::total_cmp);
    let mut changed = 0;
    if !sorted.is_empty() {
        let n = sorted.len();
        let median = if n % 2 == 1 { sorted[n / 2] } else { (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0 };
        for (id, l) in &levels {
            if (l - median).abs() > 3.0 {
                let g = ((gain_of(id) + median - l) * 10.0).round() / 10.0;
                s.call("track", json!({"id": id, "gain_db": g}))?;
                changed += 1;
            }
        }
    }
    s.call("master", json!({"target_lufs": target, "true_peak_dbtp": -1.0}))?;
    s.call("render", json!({"output": "renders/preview.wav", "range": {"start": 0, "end": "3s"}}))?;
    let fin = s.call("render", json!({"output": "renders/final.wav"}))?;
    Ok(format!("Rebalanced {changed} stem(s), master target {target} LUFS. Final render: {}.", fin["status"].as_str().unwrap_or("done")))
}

/// Loops the music to the end, strip on the voices, duck, master. `shorten`: also makes the
/// program shorter than the picture.
fn video(s: &mut Session, target: f64, shorten: bool) -> Result<String, OutOfTurns> {
    let info = s.call("info", json!({}))?;
    let voices = tracks(&info, Some("voice"));
    for v in &voices { s.call("insert", json!({"action": "add", "track": v, "kind": "broadcast"}))?; }
    for m in &tracks(&info, Some("music")) {
        s.call("clip", json!({"action": "add", "track": m, "loop": {}, "fade_out_ms": 1000}))?;
        s.call("duck", json!({"track": m, "by": voices, "params": {"depth": 12}}))?;
    }
    s.call("master", json!({"target_lufs": target, "true_peak_dbtp": -1.0}))?;
    if shorten { s.call("master", json!({"length": "5s"}))?; }
    s.call("analyze", json!({"tracks": [], "ducking": true}))?;
    let fin = s.call("render", json!({"output": "renders/final.wav"}))?;
    Ok(format!("Looped the music, master target {target} LUFS. Final render: {}.", fin["status"].as_str().unwrap_or("done")))
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let value = |flag: &str| argv.iter().position(|a| a == flag).and_then(|i| argv.get(i + 1)).cloned();
    let mut prompt = String::new();
    std::io::stdin().read_to_string(&mut prompt).unwrap();
    let config_arg = value("--mcp-config").expect("--mcp-config");
    let config: Value = match std::fs::read_to_string(&config_arg) {
        Ok(t) => serde_json::from_str(&t).expect("mcp config is JSON"),
        Err(_) => serde_json::from_str(&config_arg).expect("--mcp-config: a file or JSON"),
    };
    let max_turns = value("--max-turns").and_then(|v| v.parse().ok());
    let scenario = std::env::var("TAPEH_FAKE_SCENARIO").unwrap_or_else(|_| "auto".into());
    let music_preset = prompt.contains("Preset: music-balance");
    let video_preset = prompt.contains("Preset: video-mix");
    let scenario = match scenario.as_str() {
        "auto" => if music_preset { "music" } else if video_preset { "video" } else { "podcast" }.to_string(),
        s => s.to_string(),
    };
    let target = if music_preset || video_preset { -14.0 } else { -16.0 };

    let mut mcp = Mcp::start(&config);
    let tools: Vec<Value> = mcp.request("tools/list", json!({}))["result"]["tools"].as_array().cloned().unwrap_or_default();
    let names: Vec<String> = tools.iter().filter_map(|t| t["name"].as_str()).map(|n| format!("mcp__tapeh__{n}")).collect();
    emit(json!({"type": "system", "subtype": "init", "session_id": "fake-session", "model": "fake-model", "cwd": std::env::current_dir().unwrap(),
        "tools": names, "mcp_servers": [{"name": "tapeh", "status": "connected"}], "permissionMode": value("--permission-mode"),
        "fake_argv": argv, "fake_prompt": prompt}));
    if scenario == "crash" {
        eprintln!("fake claude: crashing on purpose");
        mcp.finish();
        std::process::exit(3);
    }
    let mut s = Session { mcp, turns: 0, max_turns, ignore_limit: scenario == "loop", started: Instant::now(), msg: 0 };
    s.say("I'll look at the project first.");
    let outcome = match scenario.as_str() {
        "podcast" => podcast(&mut s, target, false),
        "vandal" => podcast(&mut s, target, true),
        "music" => music(&mut s, target),
        "video" => video(&mut s, target, false),
        "video_short" => video(&mut s, target, true),
        "lazy" => s.call("info", json!({})).map(|_| "Looked at the project. It is perfect already.".to_string()),
        "rogue" => {
            s.turns += 1;
            s.msg += 1;
            emit(json!({"type": "assistant", "message": {"id": format!("msg_fake_{}", s.msg), "role": "assistant",
                "content": [{"type": "tool_use", "id": "toolu_rogue", "name": "Bash", "input": {"command": "rm -rf audio"}}]}}));
            emit(json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_rogue",
                "content": "Permission to use Bash has been denied.", "is_error": true}]}}));
            s.call("info", json!({})).map(|_| "Tried a shell; it was refused.".to_string())
        }
        "loop" => {
            for _ in 0..10_000 { let _ = s.call("info", json!({})); }
            Ok("looped".into())
        }
        other => panic!("unknown TAPEH_FAKE_SCENARIO {other:?}"),
    };
    match outcome {
        Ok(text) => {
            s.say(&text);
            s.result("success", &text);
        }
        Err(OutOfTurns) => s.result("error_max_turns", ""),
    }
    s.mcp.finish();
}
