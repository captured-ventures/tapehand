//! Claude Code's `--output-format stream-json` events: a summary of the run and a compact
//! progress line per event for stderr.
//!
//! The events read (others are logged, not interpreted): `system`/`init` (the tools and MCP
//! servers the session got), `assistant` messages (text and `tool_use` blocks), `user` messages
//! (`tool_result` blocks) and the final `result` (`subtype`, `is_error`, `num_turns`,
//! `total_cost_usd`, `duration_ms`, `result`). Missing fields are tolerated: the format belongs
//! to Claude Code and may change.

use std::collections::{BTreeSet, HashMap};

use serde_json::{json, Value};

/// The MCP server name tapeh registers; its tools are `mcp__tapeh__<op>`.
pub const SERVER: &str = "tapeh";
pub const TOOL_PREFIX: &str = "mcp__tapeh__";

/// A tool call seen in the stream.
#[derive(Clone, Debug)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
    /// None until its result arrives.
    pub is_error: Option<bool>,
    /// The approval kind when the server queued the call.
    pub needs_approval: Option<String>,
}

/// What the stream said, as far as tapeh cares.
#[derive(Debug, Default)]
pub struct Summary {
    pub init: Option<Value>,
    pub calls: Vec<ToolCall>,
    index: HashMap<String, usize>,
    /// Tool calls to anything but the tapeh server (should be impossible with the flags used).
    pub violations: Vec<String>,
    /// Distinct assistant messages.
    pub assistant_messages: usize,
    seen_messages: BTreeSet<String>,
    pub last_text: Option<String>,
    pub result: Option<Value>,
    pub events: usize,
    pub unparsed: usize,
}

fn short(v: &Value, n: usize) -> String {
    let s = match v {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    };
    let s = s.replace(['\n', '\r'], " ");
    if s.chars().count() > n { format!("{}...", s.chars().take(n).collect::<String>()) } else { s }
}

/// The text of a tool result's content (a string, or an array of text blocks).
fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

impl Summary {
    /// Record one event; returns the progress lines it produces.
    pub fn handle(&mut self, v: &Value) -> Vec<String> {
        self.events += 1;
        let mut lines = Vec::new();
        match v["type"].as_str().unwrap_or("") {
            "system" if v["subtype"] == "init" => {
                let servers: Vec<String> = v["mcp_servers"].as_array().into_iter().flatten()
                    .map(|s| format!("{} ({})", s["name"].as_str().unwrap_or("?"), s["status"].as_str().unwrap_or("?")))
                    .collect();
                let tools = v["tools"].as_array().map_or(0, Vec::len);
                lines.push(format!(
                    "session started: model {}, {} tool{}, MCP: {}",
                    v["model"].as_str().unwrap_or("?"),
                    tools,
                    if tools == 1 { "" } else { "s" },
                    if servers.is_empty() { "none".into() } else { servers.join(", ") }
                ));
                let foreign: Vec<String> = v["tools"].as_array().into_iter().flatten().filter_map(Value::as_str)
                    .filter(|t| !t.starts_with(TOOL_PREFIX)).map(String::from).collect();
                if !foreign.is_empty() {
                    lines.push(format!("warning: the session also offers non-tapeh tools: {} (calls to them are reported)", foreign.join(", ")));
                }
                self.init = Some(v.clone());
            }
            "assistant" => {
                let msg = &v["message"];
                match msg["id"].as_str() {
                    Some(id) => { if self.seen_messages.insert(id.to_string()) { self.assistant_messages += 1; } }
                    None => self.assistant_messages += 1,
                }
                for b in msg["content"].as_array().into_iter().flatten() {
                    match b["type"].as_str() {
                        Some("text") => {
                            let t = b["text"].as_str().unwrap_or("").trim();
                            if !t.is_empty() {
                                self.last_text = Some(t.to_string());
                                lines.push(format!("claude: {}", short(&Value::from(t), 160)));
                            }
                        }
                        Some("tool_use") => {
                            let name = b["name"].as_str().unwrap_or("?").to_string();
                            let id = b["id"].as_str().unwrap_or("").to_string();
                            let shown = name.strip_prefix(TOOL_PREFIX).unwrap_or(&name).to_string();
                            if name.starts_with(TOOL_PREFIX) {
                                lines.push(format!("-> {shown} {}", short(&b["input"], 140)));
                            } else {
                                self.violations.push(name.clone());
                                lines.push(format!("!! call to a non-tapeh tool: {name} {}", short(&b["input"], 140)));
                            }
                            self.index.insert(id.clone(), self.calls.len());
                            self.calls.push(ToolCall { id, name, input: b["input"].clone(), is_error: None, needs_approval: None });
                        }
                        _ => {}
                    }
                }
            }
            "user" => {
                for b in v["message"]["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "tool_result") {
                    let id = b["tool_use_id"].as_str().unwrap_or("");
                    let is_error = b["is_error"].as_bool().unwrap_or(false);
                    let text = result_text(&b["content"]);
                    let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                    let approval = (parsed["status"] == "needs_approval").then(|| parsed["kind"].as_str().unwrap_or("?").to_string());
                    let line = if let Some(k) = &approval {
                        format!("<- needs approval ({k}), queued as {}", parsed["pending_id"].as_str().unwrap_or("?"))
                    } else if is_error {
                        format!("<- error: {}", short(&parsed["error"]["message"].as_str().map_or(Value::from(text.clone()), Value::from), 160))
                    } else {
                        format!("<- {}", short(&Value::from(text.clone()), 120))
                    };
                    lines.push(line);
                    if let Some(&i) = self.index.get(id) {
                        self.calls[i].is_error = Some(is_error);
                        self.calls[i].needs_approval = approval;
                    }
                }
            }
            "result" => {
                lines.push(format!(
                    "finished: {}{}, {} turns, cost {}, {:.0} s",
                    v["subtype"].as_str().unwrap_or("?"),
                    if v["is_error"] == true { " (error)" } else { "" },
                    v["num_turns"],
                    v["total_cost_usd"].as_f64().map_or("unknown".to_string(), |c| format!("${c:.4}")),
                    v["duration_ms"].as_f64().unwrap_or(0.0) / 1000.0
                ));
                self.result = Some(v.clone());
            }
            _ => {}
        }
        lines
    }

    pub fn unparsed_line(&mut self) { self.unparsed += 1; }

    /// The result event's interesting fields (null when Claude never sent one).
    pub fn result_json(&self) -> Value {
        match &self.result {
            Some(r) => json!({
                "subtype": r["subtype"], "is_error": r["is_error"], "num_turns": r["num_turns"],
                "total_cost_usd": r["total_cost_usd"], "duration_ms": r["duration_ms"], "summary": r["result"],
            }),
            None => Value::Null,
        }
    }

    pub fn cost_usd(&self) -> Option<f64> { self.result.as_ref().and_then(|r| r["total_cost_usd"].as_f64()) }
    pub fn turns(&self) -> Option<u64> { self.result.as_ref().and_then(|r| r["num_turns"].as_u64()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_of_a_stream() {
        let mut s = Summary::default();
        let lines = s.handle(&json!({"type": "system", "subtype": "init", "model": "m", "tools": ["mcp__tapeh__info", "Bash"],
            "mcp_servers": [{"name": "tapeh", "status": "connected"}]}));
        assert!(lines[0].contains("tapeh (connected)"), "{lines:?}");
        assert!(lines[1].contains("Bash"), "{lines:?}");
        s.handle(&json!({"type": "assistant", "message": {"id": "m1", "content": [
            {"type": "text", "text": "Looking first."},
            {"type": "tool_use", "id": "t1", "name": "mcp__tapeh__render", "input": {"output": "x.wav"}}]}}));
        s.handle(&json!({"type": "assistant", "message": {"id": "m1", "content": [
            {"type": "tool_use", "id": "t2", "name": "Bash", "input": {"command": "ls"}}]}}));
        let l = s.handle(&json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1",
            "content": [{"type": "text", "text": "{\"status\":\"needs_approval\",\"kind\":\"full_render\",\"pending_id\":\"p1\"}"}]}]}}));
        assert_eq!(l, ["<- needs approval (full_render), queued as p1"]);
        s.handle(&json!({"type": "result", "subtype": "success", "num_turns": 3, "total_cost_usd": 0.25, "duration_ms": 1000, "result": "done"}));
        assert_eq!(s.assistant_messages, 1);
        assert_eq!(s.calls.len(), 2);
        assert_eq!(s.calls[0].needs_approval.as_deref(), Some("full_render"));
        assert_eq!(s.violations, ["Bash"]);
        assert_eq!(s.cost_usd(), Some(0.25));
        assert_eq!(s.turns(), Some(3));
        assert_eq!(s.last_text.as_deref(), Some("Looking first."));
    }
}
