//! MCP tools from the op registry: names, input schemas, annotations.

use tapehand_ops::{Kind, OpSpec, Scope};
use rmcp::model::{Tool, ToolAnnotations};
use serde_json::{json, Map, Value};

/// The argument the server adds to the tools of ops that write (it is not an op argument).
pub const DRY_RUN: &str = "dry_run";

/// The tool name of an op: the op name, with any character outside the MCP tool-name alphabet
/// (`A-Z a-z 0-9 _ - .`) replaced by `_`. Today's op names (`add-track`) are already valid, so
/// tool names equal op names, and `plan` steps use the same names.
pub fn tool_name(op: &str) -> String {
    op.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') { c } else { '_' }).collect()
}

/// An op that writes files other than the project (render): destructive, doesn't change the
/// project file.
pub fn writes_output(op: &OpSpec) -> bool { op.kind == Kind::Destructive && !op.changes_project }

/// The server adds `dry_run` to ops that write something (project or output file), unless the op
/// has an argument of that name itself.
pub fn takes_dry_run(op: &OpSpec, schema: &Map<String, Value>) -> bool {
    op.kind != Kind::Read && op.scope != Scope::None && !schema.get("properties").and_then(Value::as_object).is_some_and(|p| p.contains_key(DRY_RUN))
}

/// Annotations by kind. read: read-only. write: not destructive. destructive: destructive.
/// Idempotent: false for ops that change the project (each call appends a history entry, even
/// one that changes nothing else); true for ops that only write an output file (deterministic,
/// same arguments give the same bytes: render). Nothing is open-world (local files only).
pub fn annotations(op: &OpSpec) -> ToolAnnotations {
    let a = ToolAnnotations::new().open_world(false);
    match op.kind {
        Kind::Read => a.read_only(true),
        k => a.read_only(false).destructive(k == Kind::Destructive).idempotent(!op.changes_project),
    }
}

/// The tool for an op. `note` is appended to the description (the approval gate in auto mode).
pub fn tool(op: &OpSpec, note: Option<&str>) -> Tool {
    let mut schema = input_schema(op.args_schema());
    if takes_dry_run(op, &schema) {
        let props = schema.entry("properties").or_insert_with(|| json!({})).as_object_mut().expect("properties is an object");
        props.insert(
            DRY_RUN.into(),
            json!({"type": "boolean", "default": false, "description": "Apply in memory and report what would change; write nothing (added by the MCP server)."}),
        );
    }
    let mut description = op.description.to_string();
    if let Some(n) = note {
        description.push_str("\n\n");
        description.push_str(n);
    }
    Tool::new(tool_name(op.name), description, schema).annotate(annotations(op))
}

/// An op's argument schema as an MCP input schema: a root `type: object` with no root
/// combinator (MCP needs the object, and the Claude API rejects root `oneOf` / `anyOf` /
/// `allOf`). Tagged enums (`edit`, `insert`, `bus`: a root `oneOf` of objects) are flattened:
/// the union of the variants' properties, the tag as an `enum` of the variants' constants,
/// `required` the properties every variant requires, and each variant's own description and
/// requirements listed in the schema description. The op still checks the arguments exactly
/// (serde), so nothing is lost but up-front validation.
pub fn input_schema(schema: Value) -> Map<String, Value> {
    let mut s = match schema {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    s.remove("title");
    let combinator = ["oneOf", "anyOf"].into_iter().find(|k| s.get(*k).is_some_and(Value::is_array));
    if let Some(k) = combinator {
        let variants = s.remove(k).and_then(|v| match v { Value::Array(a) => Some(a), _ => None }).unwrap_or_default();
        let defs = s.get("$defs").cloned().unwrap_or(Value::Null);
        let variants: Vec<Map<String, Value>> = variants.into_iter().filter_map(|v| resolve(v, &defs)).collect();
        flatten(&mut s, variants);
    }
    s.remove("allOf");
    s.insert("type".into(), "object".into());
    s.entry("properties").or_insert_with(|| json!({}));
    s
}

/// A variant, with a `$ref` into `$defs` followed.
fn resolve(v: Value, defs: &Value) -> Option<Map<String, Value>> {
    let mut m = match v {
        Value::Object(m) => m,
        _ => return None,
    };
    if let Some(r) = m.remove("$ref") {
        let name = r.as_str()?.strip_prefix("#/$defs/")?;
        let mut target = defs.get(name)?.as_object()?.clone();
        for (k, v) in m { target.insert(k, v); }
        m = target;
    }
    Some(m)
}

fn strip_description(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(m) = v.as_object_mut() { m.remove("description"); }
    v
}

fn flatten(s: &mut Map<String, Value>, variants: Vec<Map<String, Value>>) {
    let empty = Map::new();
    let props_of = |v: &Map<String, Value>| v.get("properties").and_then(Value::as_object).cloned().unwrap_or_else(|| empty.clone());
    let required_of = |v: &Map<String, Value>| -> Vec<String> {
        v.get("required").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
    };
    // Property names in first-seen order, with every variant's schema for it.
    let mut names: Vec<String> = Vec::new();
    let mut seen: std::collections::HashMap<String, Vec<Value>> = Default::default();
    for v in &variants {
        for (k, p) in props_of(v) {
            if !seen.contains_key(&k) { names.push(k.clone()); }
            seen.entry(k).or_default().push(p);
        }
    }
    // The tag: a property every variant has, as a constant.
    let tag = names.iter().find(|n| variants.iter().all(|v| props_of(v).get(n.as_str()).is_some_and(|p| p.get("const").is_some()))).cloned();
    let mut props = Map::new();
    for n in &names {
        let schemas = &seen[n];
        let merged = if Some(n) == tag.as_ref() {
            let consts: Vec<Value> = schemas.iter().filter_map(|p| p.get("const").cloned()).collect();
            let mut m = json!({ "enum": consts });
            if let Some(t) = schemas[0].get("type") { m["type"] = t.clone(); }
            m
        } else {
            let mut distinct: Vec<Value> = Vec::new();
            for p in schemas {
                if !distinct.iter().any(|d| strip_description(d) == strip_description(p)) { distinct.push(p.clone()); }
            }
            if distinct.len() == 1 {
                // Keep a description if any variant gave one.
                let mut one = distinct.remove(0);
                if one.get("description").is_none() {
                    if let Some(d) = schemas.iter().find_map(|p| p.get("description")) { one["description"] = d.clone(); }
                }
                one
            } else {
                json!({ "anyOf": distinct })
            }
        };
        props.insert(n.clone(), merged);
    }
    let mut required: Vec<String> = variants.first().map(required_of).unwrap_or_default();
    for v in &variants[1.min(variants.len())..] {
        let r = required_of(v);
        required.retain(|x| r.contains(x));
    }
    // Which variant needs what, for the reader.
    let mut text = s.get("description").and_then(Value::as_str).unwrap_or("").to_string();
    if !variants.is_empty() {
        if !text.is_empty() { text.push_str("\n\n"); }
        text.push_str("One of these forms");
        if let Some(t) = &tag { text.push_str(&format!(" (by {t})")); }
        text.push(':');
        for v in &variants {
            let p = props_of(v);
            let head = match &tag {
                Some(t) => format!("{t}={}", p.get(t).and_then(|x| x.get("const")).map(|c| c.as_str().map(String::from).unwrap_or_else(|| c.to_string())).unwrap_or_default()),
                None => "form".to_string(),
            };
            let req: Vec<String> = required_of(v).into_iter().filter(|r| Some(r) != tag.as_ref()).collect();
            let opt: Vec<&String> = p.keys().filter(|k| Some(*k) != tag.as_ref() && !req.contains(k)).collect();
            text.push_str(&format!("\n- {head}"));
            if let Some(d) = v.get("description").and_then(Value::as_str) { text.push_str(&format!(": {}", d.replace('\n', " "))); }
            if !req.is_empty() { text.push_str(&format!(" Required: {}.", req.join(", "))); }
            if !opt.is_empty() { text.push_str(&format!(" Optional: {}.", opt.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "))); }
        }
    }
    if !text.is_empty() { s.insert("description".into(), text.into()); }
    s.insert("properties".into(), Value::Object(props));
    s.insert("required".into(), json!(required));
    if !variants.is_empty() && variants.iter().all(|v| v.get("additionalProperties") == Some(&Value::Bool(false))) {
        s.insert("additionalProperties".into(), false.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_op_schema_is_a_plain_object() {
        for op in tapehand_ops::registry() {
            let s = input_schema(op.args_schema());
            assert_eq!(s["type"], "object", "{}", op.name);
            for k in ["oneOf", "anyOf", "allOf"] { assert!(!s.contains_key(k), "{}: root {k}", op.name); }
            assert!(s["properties"].is_object(), "{}", op.name);
        }
    }

    #[test]
    fn tagged_enum_is_flattened() {
        let s = input_schema(tapehand_ops::find("edit").unwrap().args_schema());
        let action = &s["properties"]["action"];
        assert_eq!(action["enum"], json!(["cut", "keep_only", "uncut"]));
        assert_eq!(s["required"], json!(["action", "start", "end"]));
        assert!(s["properties"]["reason"].is_object());
        assert_eq!(s["additionalProperties"], false);
        let d = s["description"].as_str().unwrap();
        assert!(d.contains("action=uncut"), "{d}");
    }

    #[test]
    fn names_and_annotations() {
        assert_eq!(tool_name("add-track"), "add-track");
        assert_eq!(tool_name("a b/c"), "a_b_c");
        let info = annotations(tapehand_ops::find("info").unwrap());
        assert_eq!(info.read_only_hint, Some(true));
        let set = annotations(tapehand_ops::find("set").unwrap());
        assert_eq!((set.read_only_hint, set.destructive_hint, set.idempotent_hint), (Some(false), Some(false), Some(false)));
        let render = annotations(tapehand_ops::find("render").unwrap());
        assert_eq!((render.destructive_hint, render.idempotent_hint), (Some(true), Some(true)));
        let edit = annotations(tapehand_ops::find("edit").unwrap());
        assert_eq!((edit.destructive_hint, edit.idempotent_hint), (Some(true), Some(false)));
    }
}
