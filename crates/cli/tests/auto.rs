//! `tapeh auto` and `tapeh eval` against `tapeh-fake-claude` (never the real `claude`: every command
//! here sets `TAPEH_CLAUDE_BIN` to the fake, or to a path that doesn't exist, and passes
//! `--claude-bin` too).

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::fake_claude;
use tapehand_agent::gen::{Bed, Input, Line, VideoMusic, Voice};
use serde_json::Value;

const TAPEH: &str = env!("CARGO_BIN_EXE_tapeh");

struct Scratch {
    root: PathBuf,
}
impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("tapeh-auto-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Scratch { root }
    }
}
impl Drop for Scratch {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.root); }
}

/// An 8 s two-voice interview with a 2.4 s pause and a music bed.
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
    tapehand_agent::gen::generate(&input, &s.root, "show").unwrap()
}

/// `tapeh` with the fake claude (env and flag), the given scenario and arguments.
fn tapeh(args: &[&str], scenario: &str) -> Output {
    let mut c = Command::new(TAPEH);
    c.args(args).env("TAPEH_CLAUDE_BIN", fake_claude()).env("TAPEH_FAKE_SCENARIO", scenario);
    if args.first().is_some_and(|a| *a == "auto" || *a == "eval") && !args.contains(&"--claude-bin") {
        c.args(["--claude-bin", fake_claude()]);
    }
    c.output().unwrap()
}

fn auto(project: &Path, scenario: &str, extra: &[&str]) -> (Option<i32>, Value, String) {
    let p = project.to_string_lossy().into_owned();
    let mut args = vec!["auto", p.as_str(), "--goal", "Clean up this interview for release.", "--json"];
    args.extend_from_slice(extra);
    let o = tapeh(&args, scenario);
    let stderr = String::from_utf8_lossy(&o.stderr).into_owned();
    let report: Value = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {}\nstderr: {stderr}", String::from_utf8_lossy(&o.stdout)));
    (o.status.code(), report, stderr)
}

fn check<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["checks"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap_or_else(|| panic!("no check {name}: {report}"))
}

fn log_lines(project: &Path) -> Vec<Value> {
    let f = project.parent().unwrap().join(".tapeh/auto-log.jsonl");
    std::fs::read_to_string(f).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// The `next` of every call that was held in the last run, as Claude got it.
fn what_claude_was_told(project: &Path) -> String {
    let log = log_lines(project);
    let run = log.last().unwrap()["run"].clone();
    let told: Vec<String> = log.iter().filter(|l| l["run"] == run && l["event"]["type"] == "user")
        .filter_map(|l| serde_json::from_str::<Value>(l["event"]["message"]["content"][0]["content"][0]["text"].as_str()?).ok()?["next"].as_str().map(String::from))
        .collect();
    assert!(!told.is_empty(), "no call was held");
    told.join("\n")
}

/// The requests on the list, answered ones gone.
fn requests(project: &Path) -> Vec<Value> {
    let p = project.to_string_lossy().into_owned();
    let o = tapeh(&["requests", &p, "--json"], "");
    let v: Value = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&o.stderr)));
    v["requests"].as_array().unwrap().clone()
}

#[test]
fn auto_runs_end_to_end_verifies_and_leaves_approvals_pending() {
    let s = Scratch::new("pass");
    let project = podcast(&s);
    let (code, r, stderr) = auto(&project, "podcast", &["--max-turns", "25", "--max-budget-usd", "0.3", "--model", "fake-sonnet", "--max-cut-seconds", "20"]);
    assert_eq!(code, Some(0), "{r}\n{stderr}");
    assert_eq!(r["pass"], true, "{r}");
    let names: Vec<&str> = r["checks"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["loudness", "true_peak", "silence", "voice_balance", "music_ducked"]);
    assert!((check(&r, "loudness")["measured"]["integrated_lufs"].as_f64().unwrap() + 16.0).abs() <= 0.5, "{r}");
    assert!(check(&r, "music_ducked")["measured"]["attenuation_db"].as_f64().unwrap() >= 4.0, "{r}");
    // Turns and cost from the result event.
    assert_eq!(r["claude"]["result"]["subtype"], "success");
    assert!(r["turns"].as_u64().unwrap() >= 10, "{r}");
    assert!(r["cost_usd"].as_f64().unwrap() > 0.0, "{r}");
    assert_eq!(r["tool_violations"], serde_json::json!([]));
    // The final render was gated; nobody to ask (no terminal): it stays pending and is listed.
    assert_eq!(r["gated_calls"][0]["kind"], "full_render", "{r}");
    assert_eq!(r["approvals"][0]["decision"], "left_pending", "{r}");
    assert_eq!(r["pending"][0]["op"], "render", "{r}");
    let dir = project.parent().unwrap();
    assert!(dir.join(".tapeh/pending.json").exists());
    assert!(!dir.join("renders/final.wav").exists());
    assert!(dir.join("renders/preview.wav").exists(), "the preview with range ran");
    // Claude isn't told that somebody will ask, because here nobody does.
    assert!(!what_claude_was_told(&project).contains("will be asked"));
    // Progress on stderr.
    assert!(stderr.contains("-> detect"), "{stderr}");
    assert!(stderr.contains("needs approval (full_render)"), "{stderr}");
    // The temporary MCP config is gone.
    let configs: Vec<_> = std::fs::read_dir(dir.join(".tapeh")).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().ends_with(".mcp.json")).collect();
    assert!(configs.is_empty());

    // The log: one run id, timestamps, tapeh's own events around Claude's stream.
    let log = log_lines(&project);
    let run = r["run_id"].as_str().unwrap();
    assert!(log.iter().all(|l| l["run"] == run && l["ts"].as_str().is_some_and(|t| t.ends_with('Z'))));
    let types: Vec<String> = log.iter().map(|l| format!("{}:{}", l["source"].as_str().unwrap(), l["event"]["type"].as_str().unwrap_or(""))).collect();
    assert_eq!(types.first().unwrap(), "tapeh:run_start");
    assert_eq!(types.last().unwrap(), "tapeh:run_end");
    for t in ["claude:system", "claude:assistant", "claude:user", "claude:result", "tapeh:claude_exit", "tapeh:verify", "tapeh:approval"] {
        assert!(types.iter().any(|x| x == t), "no {t} in the log: {types:?}");
    }
    // The flags passed to claude (the fake echoes its argv and the prompt).
    let init = &log.iter().find(|l| l["event"]["type"] == "system").unwrap()["event"];
    let argv: Vec<&str> = init["fake_argv"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
    let after = |f: &str| argv[argv.iter().position(|a| *a == f).unwrap_or_else(|| panic!("no {f} in {argv:?}")) + 1];
    assert_eq!(argv[0], "-p");
    assert_eq!(after("--max-turns"), "25");
    assert_eq!(after("--max-budget-usd"), "0.3");
    assert_eq!(after("--model"), "fake-sonnet");
    assert_eq!(after("--output-format"), "stream-json");
    assert_eq!(after("--tools"), "", "no built-in tools");
    assert_eq!(after("--allowedTools"), "mcp__tapeh__*");
    assert_eq!(after("--permission-mode"), "dontAsk");
    for f in ["--strict-mcp-config", "--verbose", "--restricted"] { assert!(argv.contains(&f), "{f}: {argv:?}"); }
    let prompt = init["fake_prompt"].as_str().unwrap();
    assert!(prompt.contains("Clean up this interview for release."), "{prompt}");
    assert!(prompt.contains("Preset: podcast-clean"));
    assert!(prompt.contains("-16 LUFS"));
    let start = &log[0]["event"];
    let mcp_args: Vec<&str> = start["mcp_config"]["mcpServers"]["tapeh"]["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
    assert_eq!(&mcp_args[..1], ["mcp"]);
    assert!(mcp_args.contains(&"--auto-mode"));
    assert!(!mcp_args.contains(&"--yes"));
    assert_eq!(mcp_args[mcp_args.iter().position(|a| *a == "--max-cut-seconds").unwrap() + 1], "20");

    // A second run appends to the log under a new run id; the old pending item is still listed.
    let (code, r2, _) = auto(&project, "lazy", &[]);
    assert_eq!(code, Some(0), "the project still passes: {r2}");
    assert_ne!(r2["run_id"], r["run_id"]);
    assert_eq!(r2["approvals"][0]["from_this_run"], false, "{r2}");
    let log2 = log_lines(&project);
    assert!(log2.len() > log.len());
    assert_eq!(log2[log.len()]["event"]["type"], "run_start");
}

#[test]
fn auto_reports_failed_checks_with_exit_5() {
    let s = Scratch::new("fail");
    let project = podcast(&s);
    let (code, r, _) = auto(&project, "lazy", &[]);
    assert_eq!(code, Some(5), "{r}");
    assert_eq!(r["pass"], false);
    assert_eq!(r["exit_code"], 5);
    // Claude claimed it was fine; the checks say otherwise.
    assert!(r["claude"]["result"]["summary"].as_str().unwrap().contains("perfect"), "{r}");
    for name in ["loudness", "silence", "voice_balance", "music_ducked"] {
        assert_eq!(check(&r, name)["pass"], false, "{name}: {r}");
    }
    assert!(r["pending"].as_array().unwrap().is_empty());
    // Human output.
    let p = project.to_string_lossy().into_owned();
    let o = tapeh(&["auto", &p, "--goal", "x"], "lazy");
    assert_eq!(o.status.code(), Some(5));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.starts_with("FAIL: "), "{out}");
    assert!(out.contains("FAIL silence"), "{out}");
    assert!(out.contains("not trusted"), "{out}");
}

#[test]
fn approvals_from_answers_run_through_the_ops_and_verify_again() {
    let s = Scratch::new("answers");
    let project = podcast(&s);
    let dir = project.parent().unwrap().to_path_buf();
    // Declined: dropped, nothing rendered.
    let (code, r, _) = auto(&project, "podcast", &["--answers", "n"]);
    assert_eq!(code, Some(0), "{r}");
    assert_eq!(r["approvals"][0]["decision"], "declined", "{r}");
    assert!(r["pending"].as_array().unwrap().is_empty());
    assert!(requests(&project).is_empty());
    assert!(!dir.join("renders/final.wav").exists());
    assert!(r["checks_before_approvals"].is_null());
    // Here the question does come, and Claude is told so.
    assert!(what_claude_was_told(&project).contains("the user will be asked to approve it after this session"));
    // Approved: the final render runs (the CLI's op path) and the checks run again.
    let (code, r, stderr) = auto(&project, "podcast", &["--answers", "y"]);
    assert_eq!(code, Some(0), "{r}\n{stderr}");
    let a = &r["approvals"][0];
    assert_eq!(a["decision"], "approved", "{r}");
    assert_eq!(a["executed"], true, "{r}");
    assert!(a["result"]["sha256"].as_str().is_some(), "{r}");
    assert!(dir.join("renders/final.wav").exists());
    assert!(requests(&project).is_empty());
    assert!(r["checks_before_approvals"].is_array(), "{r}");
    assert!(stderr.contains("verifying again"), "{stderr}");
}

/// Run a line in the shells there are here, the way a pasted one arrives: on the shell's stdin.
/// Each must do what `done` checks, on a project made by `fresh`.
fn paste(line: &str, dir: &Path, fresh: impl Fn(), done: impl Fn() -> bool) {
    use std::io::Write;
    use std::process::Stdio;
    let shells: &[(&str, &[&str])] = if cfg!(windows) { &[("powershell", &["-NoProfile", "-Command", "-"]), ("cmd", &["/Q", "/K"])] } else { &[("bash", &["--norc"]), ("sh", &[])] };
    let bin = Path::new(TAPEH).parent().unwrap();
    let path = std::env::join_paths(std::iter::once(bin.to_path_buf()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
    for (shell, args) in shells {
        fresh();
        let mut c = Command::new(shell).args(*args).env("PATH", &path).current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(format!("{line}\r\n").replace("\r\n", if cfg!(windows) { "\r\n" } else { "\n" }).as_bytes()).unwrap();
        let o = c.wait_with_output().unwrap();
        assert!(done(), "{shell}: {line}\n{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    }
}

/// Nobody was there to ask: the user answers later with the command they were shown, and the next
/// run has nothing old to list. The project's folder has a space in its name.
#[test]
fn a_request_auto_left_is_answered_later() {
    let s = Scratch::new("bob's show");
    let project = podcast(&s);
    let p = project.to_string_lossy().into_owned();
    let (_, r, stderr) = auto(&project, "podcast", &[]);
    assert_eq!(r["approvals"][0]["decision"], "left_pending", "{r}");
    let waiting = requests(&project);
    assert_eq!(waiting, r["pending"].as_array().unwrap().clone());
    let line = format!("tapeh approve \"{p}\" {}", waiting[0]["id"].as_str().unwrap());
    assert!(stderr.contains(&format!("left pending (run it with: {line})")), "{stderr}");
    // the report for people says it too
    let o = tapeh(&["auto", &p, "--goal", "x"], "lazy");
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(out.lines().any(|l| l.trim() == line), "{line}: {out}");

    let list = project.parent().unwrap().join(".tapeh/pending.json");
    let held = std::fs::read(&list).unwrap();
    let render = project.parent().unwrap().join("renders/final.wav");
    let fresh = || { std::fs::write(&list, &held).unwrap(); let _ = std::fs::remove_file(&render); };
    paste(&line, &std::env::temp_dir(), fresh, || render.exists() && requests(&project).is_empty());
    assert!(project.parent().unwrap().join("renders/final.wav").exists());
    assert!(requests(&project).is_empty());
    let (_, r, _) = auto(&project, "lazy", &[]);
    assert!(r["approvals"].as_array().unwrap().is_empty() && r["pending"].as_array().unwrap().is_empty(), "{r}");
}

/// Nobody to ask, but nothing to decide either: a held undo can't run any more.
#[test]
fn a_held_undo_leaves_the_list_without_a_terminal() {
    let s = Scratch::new("undo");
    let project = podcast(&s);
    let dir = project.parent().unwrap().to_path_buf();
    std::fs::create_dir_all(dir.join(".tapeh")).unwrap();
    let item = |id: &str, op: &str, args: Value, kind: &str| serde_json::json!({ "id": id, "project": "show.tapeh.json", "op": op, "args": args, "kind": kind, "reason": "held earlier" });
    let list = serde_json::json!({ "version": 1, "last": 2, "items": [
        item("p1", "undo", serde_json::json!({}), "long_cut"),
        item("p2", "render", serde_json::json!({ "output": "renders/final.wav" }), "full_render"),
    ] });
    std::fs::write(dir.join(".tapeh/pending.json"), list.to_string()).unwrap();
    let before = std::fs::read(&project).unwrap();
    let (_, r, stderr) = auto(&project, "lazy", &[]);
    let decisions: Vec<(&str, &str)> = r["approvals"].as_array().unwrap().iter().map(|a| (a["id"].as_str().unwrap(), a["decision"].as_str().unwrap())).collect();
    assert_eq!(decisions, [("p1", "dropped"), ("p2", "left_pending")], "{r}\n{stderr}");
    let ids = |v: &[Value]| v.iter().map(|i| i["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(ids(r["pending"].as_array().unwrap()), ["p2"], "{r}");
    assert_eq!(ids(&requests(&project)), ["p2"]);
    assert_eq!(std::fs::read(&project).unwrap(), before, "nothing was undone");
    // Gone from the list, it can still be found in the log.
    assert!(log_lines(&project).iter().any(|l| l["event"]["type"] == "approval" && l["event"]["item"]["id"] == "p1" && l["event"]["item"]["decision"] == "dropped"));
    // The next run has only the other one left.
    let (_, r, _) = auto(&project, "lazy", &[]);
    assert_eq!(ids(r["approvals"].as_array().unwrap()), ["p2"], "{r}");
}

#[test]
fn yes_turns_the_gate_off() {
    let s = Scratch::new("yes");
    let project = podcast(&s);
    let (code, r, _) = auto(&project, "podcast", &["--yes"]);
    assert_eq!(code, Some(0), "{r}");
    assert_eq!(r["gated_calls"], serde_json::json!([]), "{r}");
    assert!(r["pending"].as_array().unwrap().is_empty());
    let dir = project.parent().unwrap();
    assert!(dir.join("renders/final.wav").exists(), "the final render ran during the session");
    assert!(!dir.join(".tapeh/pending.json").exists());
    let log = log_lines(&project);
    let args = &log[0]["event"]["mcp_config"]["mcpServers"]["tapeh"]["args"];
    assert!(args.as_array().unwrap().iter().any(|a| a == "--yes"), "{args}");
    let init = &log.iter().find(|l| l["event"]["type"] == "system").unwrap()["event"];
    assert!(init["fake_prompt"].as_str().unwrap().contains("approval gate is off"));
}

#[test]
fn a_missing_claude_is_exit_4_with_an_install_hint() {
    let s = Scratch::new("missing");
    let project = podcast(&s);
    let p = project.to_string_lossy().into_owned();
    let nowhere = s.root.join("no-such-dir").join("claude");
    let nowhere = nowhere.to_string_lossy().into_owned();
    // The flag.
    let o = tapeh(&["auto", &p, "--goal", "x", "--claude-bin", &nowhere], "podcast");
    assert_eq!(o.status.code(), Some(4));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("not found") && err.contains("npm install -g @anthropic-ai/claude-code"), "{err}");
    // The environment variable (no flag), with --json.
    let o = Command::new(TAPEH).args(["auto", &p, "--goal", "x", "--json"]).env("TAPEH_CLAUDE_BIN", &nowhere).output().unwrap();
    assert_eq!(o.status.code(), Some(4));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["error"]["code"], 4, "{v}");
    // eval finds out before generating anything.
    let o = tapeh(&["eval", "--dir", &corpus_agent(), "--claude-bin", &nowhere], "podcast");
    assert_eq!(o.status.code(), Some(4));
    // Bad arguments are usage errors.
    let o = tapeh(&["auto", &p, "--goal", "x", "--max-budget-usd", "0"], "podcast");
    assert_eq!(o.status.code(), Some(2));
    let o = tapeh(&["auto", &p, "--goal", "  "], "podcast");
    assert_eq!(o.status.code(), Some(2));
    assert!(!project.parent().unwrap().join(".tapeh/auto-log.jsonl").exists(), "nothing ran");
}

#[test]
fn non_tapeh_tools_turn_limits_and_crashes_are_reported() {
    let s = Scratch::new("odd");
    let project = podcast(&s);
    // A call to a non-tapeh tool is reported (Claude Code refuses it with the flags used).
    let (code, r, stderr) = auto(&project, "rogue", &[]);
    assert_eq!(code, Some(5), "{r}");
    assert_eq!(r["tool_violations"], serde_json::json!(["Bash"]), "{r}");
    assert!(stderr.contains("non-tapeh tool: Bash"), "{stderr}");
    // A session that ignores --max-turns is stopped by tapeh.
    let (code, r, _) = auto(&project, "loop", &["--max-turns", "2"]);
    assert_eq!(code, Some(5), "{r}");
    assert_eq!(r["claude"]["stopped_by"], "turn_limit", "{r}");
    // Stopped long before the fake's 10 000 calls (how many more arrive before the kill lands varies).
    assert!(r["claude"]["assistant_messages"].as_u64().unwrap() < 1000, "{r}");
    // The fake honours --max-turns like Claude Code: the result says so.
    let (code, r, _) = auto(&project, "podcast", &["--max-turns", "3"]);
    assert_eq!(code, Some(5), "{r}");
    assert_eq!(r["claude"]["result"]["subtype"], "error_max_turns", "{r}");
    assert_eq!(r["turns"], 3);
    // Claude dies without a result: still verified, the exit status and stderr are reported.
    let (code, r, _) = auto(&project, "crash", &[]);
    assert_eq!(code, Some(5), "{r}");
    assert_eq!(r["claude"]["exit_code"], 3, "{r}");
    assert!(r["claude"]["result"].is_null());
    assert!(r["claude"]["stderr_tail"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("crashing on purpose")), "{r}");
    assert!(r["checks"].as_array().unwrap().len() >= 4);
}

/// The picture is given: `video-mix` holds the run to the length and cuts the project started with.
#[test]
fn a_video_mix_keeps_the_length_and_the_cuts() {
    let s = Scratch::new("video");
    let line = |id: &str, at: f64| Line { id: id.into(), seconds: 2.0, level_db: -22.0, f0: None, at_s: Some(at) };
    let input = Input::Video { lines: vec![line("a", 0.5), line("b", 5.0)], music: VideoMusic { bars: 2, bpm: 120.0, level_db: -24.0, sides_db: None, lead_in_s: 0.0, cut_after: 0.5, tail_s: None }, seed: 3 };
    let project = tapehand_agent::gen::generate(&input, &s.root, "show").unwrap();
    // it starts with a cut of its own, which is fine
    for (op, args) in [
        ("master", serde_json::json!({ "length": "8s" })),
        ("edit", serde_json::json!({ "action": "cut", "start": "3s", "end": "3.5s" })),
    ] { tapehand_ops::run_file(&project, op, args, false).unwrap(); }
    let start = std::fs::read(&project).unwrap();

    let (code, r, stderr) = auto(&project, "auto", &["--preset", "video-mix"]);
    assert_eq!(code, Some(0), "{r}\n{stderr}");
    let names: Vec<&str> = r["checks"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["loudness", "true_peak", "length", "in_sync", "voice_strip", "voice_balance", "music_ducked"]);
    assert_eq!(check(&r, "length")["measured"]["required"], 384_000);
    assert!(check(&r, "music_ducked")["measured"]["voice_band_db"].as_f64().unwrap() >= 6.0, "{r}");

    std::fs::write(&project, &start).unwrap();
    let (code, r, _) = auto(&project, "video_short", &["--preset", "video-mix"]);
    assert_eq!(code, Some(5), "{r}");
    assert_eq!(check(&r, "length")["pass"], false, "{r}");

    std::fs::write(&project, &start).unwrap();
    let (code, r, _) = auto(&project, "vandal", &["--preset", "video-mix"]);
    assert_eq!(code, Some(5), "{r}");
    assert_eq!(check(&r, "in_sync")["pass"], false, "{r}");
}

fn corpus_agent() -> String { Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus/agent").to_string_lossy().into_owned() }

#[test]
fn eval_runs_tasks_with_the_fake_and_reports_pass_rate_turns_and_cost() {
    let dir = corpus_agent();
    let o = tapeh(&["eval", "--dir", &dir, "--only", "podcast_hot_voices", "--only", "music_hot_drums", "--json"], "auto");
    let stderr = String::from_utf8_lossy(&o.stderr);
    let r: Value = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {stderr}"));
    assert_eq!(o.status.code(), Some(0), "{r}\n{stderr}");
    assert_eq!(r["total"], 2);
    let names: Vec<&str> = r["tasks"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["music_hot_drums", "podcast_hot_voices"]);
    for t in r["tasks"].as_array().unwrap() {
        assert_eq!(t["pass"], true, "{t}");
        assert!(t["turns"].as_u64().unwrap() > 3, "{t}");
        assert!(t["cost_usd"].as_f64().unwrap() > 0.0, "{t}");
    }
    assert_eq!(r["pass_rate"], 1.0);
    let total: f64 = r["tasks"].as_array().unwrap().iter().map(|t| t["cost_usd"].as_f64().unwrap()).sum();
    assert!((r["total_cost_usd"].as_f64().unwrap() - total).abs() < 1e-9, "{r}");
    assert!(r["mean_turns"].as_f64().unwrap() > 3.0);
    assert!(r["work_dir"].is_null(), "removed without --keep");

    // A podcast task where the agent cuts speech fails on the forbidden regions; --min-pass-rate
    // turns that into exit 5.
    let o = tapeh(&["eval", "--dir", &dir, "--only", "podcast_hot_voices", "--min-pass-rate", "1", "--json"], "vandal");
    assert_eq!(o.status.code(), Some(5));
    let r: Value = serde_json::from_slice(&o.stdout).unwrap();
    let t = &r["tasks"][0];
    assert_eq!(t["pass"], false, "{t}");
    let f = t["checks"].as_array().unwrap().iter().find(|c| c["name"] == "forbidden_cuts").unwrap();
    assert_eq!(f["pass"], false, "{f}");
    assert_eq!(r["pass_rate"], 0.0);
}

#[test]
fn eval_baseline_checks_tasks_without_claude() {
    let dir = corpus_agent();
    let s = Scratch::new("baseline");
    let work = s.root.join("work").to_string_lossy().into_owned();
    // A claude that doesn't exist: --dry-run never looks for it.
    let o = Command::new(TAPEH)
        .args(["eval", "--dir", &dir, "--only", "music_quiet_balanced", "--only", "podcast_solo_long_pause", "--dry-run", "--keep", "--work-dir", &work, "--json"])
        .env("TAPEH_CLAUDE_BIN", s.root.join("nope").to_string_lossy().as_ref())
        .output()
        .unwrap();
    let r: Value = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&o.stderr)));
    assert_eq!(o.status.code(), Some(0), "{r}");
    assert_eq!(r["baseline"], true);
    // The untouched tasks are not solved already.
    for t in r["tasks"].as_array().unwrap() {
        assert_eq!(t["pass"], false, "{t}");
        assert!(t["cost_usd"].is_null());
    }
    let solo = r["tasks"].as_array().unwrap().iter().find(|t| t["name"] == "podcast_solo_long_pause").unwrap();
    let silence = solo["checks"].as_array().unwrap().iter().find(|c| c["name"] == "silence").unwrap();
    assert_eq!(silence["pass"], false, "{silence}");
    // --keep keeps the generated projects.
    assert!(Path::new(&work).join("podcast_solo_long_pause/podcast_solo_long_pause.tapeh.json").is_file());
    assert!(Path::new(&work).join("podcast_solo_long_pause/audio/host.wav").is_file());
}
