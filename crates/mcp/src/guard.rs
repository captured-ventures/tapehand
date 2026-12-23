//! The path guard and the approval gate's helpers.

use std::path::{Component, Path, PathBuf};

use tapehand_ops::OpError;
use tapehand_project::{Project, MAX_TIME};
use serde_json::{json, Value};

/// `p` made absolute (against the current directory) and normalized lexically (`.` dropped,
/// `..` popped; symlinks are not followed).
pub fn absolute(p: &Path) -> PathBuf { normalize(&std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())) }

/// Lexical normalization.
pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                // Never pop past the root or the drive.
                if matches!(out.components().next_back(), Some(Component::Normal(_))) { out.pop(); }
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

fn same(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    if cfg!(windows) { a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase() } else { a == b }
}

/// `p` is `base` or inside it (both absolute and normalized; case-insensitive on Windows).
pub fn within(p: &Path, base: &Path) -> bool {
    let mut pc = p.components();
    base.components().all(|b| pc.next().is_some_and(|c| same(c.as_os_str(), b.as_os_str())))
}

/// Could this string, used as a path, leave the directory it is joined to? (A drive or UNC
/// prefix, a root, or a `..` component; on Windows `\x` and `C:x` count, though neither is
/// absolute.)
fn may_escape(s: &str) -> bool {
    Path::new(s).components().any(|c| matches!(c, Component::Prefix(_) | Component::RootDir | Component::ParentDir))
}

/// Refuse any string argument that, taken as a path relative to the project directory, lands
/// outside it and outside every allowed directory. Every string in the arguments is checked
/// (nested ones too: `plan` steps), so ops added later are covered without knowing which of
/// their arguments are paths. Plain names, addresses (`ch/host/main/gain`) and time strings
/// never trip it; free text only if it starts with `/`, `\`, a drive (`C:`), or has a `..`
/// segment.
pub fn check_paths(args: &Value, dir: &Path, allow: &[PathBuf]) -> Result<(), OpError> {
    fn walk(v: &Value, at: &mut String, dir: &Path, allow: &[PathBuf]) -> Result<(), OpError> {
        match v {
            Value::String(s) if may_escape(s) => {
                let resolved = normalize(&dir.join(s));
                if within(&resolved, dir) || allow.iter().any(|a| within(&resolved, a)) { return Ok(()); }
                Err(OpError::Usage(format!(
                    "{}: {s:?} is outside the project directory {} (the MCP server only reads and writes files inside it; \
                     use a path relative to the project directory, or start the server with --allow-paths <dir>)",
                    if at.is_empty() { "/" } else { at.as_str() },
                    dir.display()
                )))
            }
            Value::Array(a) => {
                for (i, x) in a.iter().enumerate() {
                    let n = at.len();
                    at.push_str(&format!("/{i}"));
                    walk(x, at, dir, allow)?;
                    at.truncate(n);
                }
                Ok(())
            }
            Value::Object(m) => {
                for (k, x) in m {
                    let n = at.len();
                    at.push('/');
                    at.push_str(k);
                    walk(x, at, dir, allow)?;
                    at.truncate(n);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    walk(args, &mut String::new(), dir, allow)
}

fn same_path(a: &Path, b: &Path) -> bool { within(a, b) && within(b, a) }

/// For ops that write an output file (render): refuse a string argument that names the project
/// file, a track's audio file, a plugin insert's preset or anything under `.tapeh/` (overwriting
/// them is not undoable).
pub fn check_outputs(args: &Value, dir: &Path, project_file: &Path, project: Option<&Project>) -> Result<(), OpError> {
    let Some(m) = args.as_object() else { return Ok(()) };
    let state = dir.join(".tapeh");
    for (k, v) in m {
        let Some(s) = v.as_str() else { continue };
        let p = normalize(&dir.join(s));
        let hit = if same_path(&p, project_file) {
            Some("the project file".to_string())
        } else if within(&p, &state) {
            Some("the server's state directory .tapeh".to_string())
        } else {
            project.and_then(|pr| {
                let plays = |t: &tapehand_project::Track| std::iter::once(t.file.as_str()).chain(t.clips.iter().filter_map(|c| c.file.as_deref())).any(|f| same_path(&p, &normalize(&dir.join(f))));
                let preset = |i: &tapehand_project::Insert| i.preset.as_ref().is_some_and(|f| same_path(&p, &normalize(&dir.join(f))));
                pr.tracks.iter().find(|t| plays(t)).map(|t| format!("the audio file of track {:?}", t.id))
                    .or_else(|| pr.tracks.iter().flat_map(|t| &t.inserts).chain(pr.buses.iter().flat_map(|b| &b.inserts)).find(|i| preset(i)).map(|i| format!("the preset of insert {:?}", i.id)))
            })
        };
        if let Some(what) = hit {
            return Err(OpError::Usage(format!("{k}: {s:?} is {what}; write the output to another file")));
        }
    }
    Ok(())
}

/// A light check of the arguments against the tool's input schema (unknown properties when the
/// schema forbids them, missing required ones), for calls the gate queues without running the op.
pub fn check_shape(op: &str, args: &Value, schema: &serde_json::Map<String, Value>) -> Result<(), OpError> {
    let m = args.as_object().ok_or_else(|| OpError::Usage(format!("{op}: arguments must be a JSON object")))?;
    let props = schema.get("properties").and_then(Value::as_object);
    if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
        if let Some(k) = m.keys().find(|k| !props.is_some_and(|p| p.contains_key(*k))) {
            return Err(OpError::Usage(format!("{op}: invalid arguments: unknown field `{k}`")));
        }
    }
    for r in schema.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        if !m.contains_key(r) { return Err(OpError::Usage(format!("{op}: invalid arguments: missing field `{r}`"))); }
    }
    Ok(())
}

/// Merged `[start, end)` cut coverage of a project's timeline (source samples).
pub fn coverage(p: &Project) -> Vec<(u64, u64)> {
    let mut v: Vec<(u64, u64)> = p.timeline.edits.iter().map(|e| (e.start, e.end)).filter(|(s, e)| s < e).collect();
    v.sort();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (s, e) in v {
        match out.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    out
}

/// What `after` cuts that `before` doesn't (both merged and sorted).
pub fn newly_cut(before: &[(u64, u64)], after: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    for &(s, e) in after {
        let mut cur = s;
        for &(bs, be) in before {
            if be <= cur || bs >= e { continue; }
            if bs > cur { out.push((cur, bs)); }
            cur = cur.max(be);
            if cur >= e { break; }
        }
        if cur < e { out.push((cur, e)); }
    }
    out
}

/// The contiguous cut regions of `after` that hold newly cut material and are longer than `max`
/// samples, each clipped to the source length when it is known (`keep_only` cuts to the 24 h
/// limit; what matters is the audio removed). Measuring the merged region, not only the new
/// part, means a long cut made of several short adjacent ones is caught at the call that makes
/// it long (cuts separated by a gap, however small, are separate regions).
pub fn long_cuts(before: &Project, after: &Project, max: u64, source_len: impl FnOnce() -> Option<u64>) -> Vec<(u64, u64)> {
    let new = newly_cut(&coverage(before), &coverage(after));
    let touched: Vec<(u64, u64)> = coverage(after).into_iter().filter(|&(s, e)| new.iter().any(|&(ns, ne)| ns < e && ne > s)).collect();
    if !touched.iter().any(|(s, e)| e - s > max) { return Vec::new(); }
    let len = source_len().unwrap_or(MAX_TIME);
    touched.into_iter().map(|(s, e)| (s, e.min(len))).filter(|(s, e)| e > s && e - s > max).collect()
}

/// The total length of `regions` (sorted, disjoint), each clipped to the source length when the
/// unclipped total is above `limit` (only then is the source length asked for: `keep_only` cuts to
/// the 24 h limit, and what counts is the audio removed).
pub fn total_cut(regions: &[(u64, u64)], limit: u64, source_len: impl FnOnce() -> Option<u64>) -> u64 {
    let raw: u64 = regions.iter().map(|(s, e)| e.saturating_sub(*s)).sum();
    if raw <= limit { return raw; }
    let len = source_len().unwrap_or(MAX_TIME);
    regions.iter().map(|&(s, e)| e.min(len).saturating_sub(s)).sum()
}

/// `[start, end)` samples as JSON with seconds.
pub fn region_json(rate: u32, (s, e): (u64, u64)) -> Value {
    let r = rate as f64;
    json!({ "start": s, "end": e, "start_s": s as f64 / r, "end_s": e as f64 / r, "duration_s": (e - s) as f64 / r })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf { absolute(&std::env::temp_dir().join("tapeh-guard").join("proj")) }

    #[test]
    fn plain_strings_pass() {
        let d = dir();
        let args = json!({"output": "out/mix.wav", "target": "ch/host/main/gain", "start": "1:02.500", "end": "12.5s",
            "reason": "long silence... trimmed", "ops": [{"op": "add-track", "args": {"file": "audio/../audio/a.wav"}}]});
        check_paths(&args, &d, &[]).unwrap();
    }

    #[test]
    fn escaping_paths_are_refused() {
        let d = dir();
        let outside = absolute(&std::env::temp_dir().join("elsewhere").join("x.wav"));
        for bad in [json!({"output": "../x.wav"}), json!({"output": outside.to_string_lossy()}), json!({"ops": [{"args": {"file": "a/../../b.wav"}}]})] {
            let e = check_paths(&bad, &d, &[]).unwrap_err();
            assert_eq!(e.code(), 2, "{e}");
            assert!(e.message().contains("outside the project directory"), "{e}");
        }
        if cfg!(windows) {
            assert!(check_paths(&json!({"f": "\\x.wav"}), &d, &[]).is_err());
            assert!(check_paths(&json!({"f": "C:x.wav"}), &d, &[]).is_err());
        }
        // Allowed directories, and an absolute path inside the project.
        check_paths(&json!({"output": outside.to_string_lossy()}), &d, &[outside.parent().unwrap().to_path_buf()]).unwrap();
        check_paths(&json!({"output": d.join("mix.wav").to_string_lossy()}), &d, &[]).unwrap();
    }

    #[test]
    fn cut_totals() {
        assert_eq!(total_cut(&[(0, 10), (20, 25)], 100, || panic!("not needed")), 15);
        assert_eq!(total_cut(&[(0, 10), (20, 1000)], 100, || Some(30)), 20);
        assert_eq!(total_cut(&[(0, 10), (40, 1000)], 100, || Some(30)), 10);
        assert_eq!(total_cut(&[], 0, || None), 0);
    }

    #[test]
    fn new_cut_regions() {
        assert_eq!(newly_cut(&[], &[(10, 20)]), vec![(10, 20)]);
        assert_eq!(newly_cut(&[(12, 15)], &[(10, 20)]), vec![(10, 12), (15, 20)]);
        assert_eq!(newly_cut(&[(0, 30)], &[(0, 30)]), vec![]);
        assert_eq!(newly_cut(&[(5, 12), (18, 25)], &[(0, 30)]), vec![(0, 5), (12, 18), (25, 30)]);
    }
}
