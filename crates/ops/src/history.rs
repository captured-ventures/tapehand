//! Project diffs and undo patches (crate docs, "History and undo").
//!
//! A diff walks two JSON values: objects key by key (sorted), arrays of equal length element by
//! element, and anything else that differs is one change at that path. So a diff's paths are
//! disjoint (none is a prefix of another), and an array that grew or shrank is one change holding
//! the whole old and new array. Paths are RFC 6901 JSON pointers.

use tapehand_project::{Bus, Master, Patch, Project, Timeline, Track};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

/// One changed value.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct Change {
    /// JSON pointer into the project, e.g. `/tracks/0/gain_db`.
    pub path: String,
    /// The value before (absent: the path didn't exist).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<Value>,
    /// The value after (absent: the path was removed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Value>,
}

/// Borrowed view of [Project] without `history`, avoiding O(N) history serialization on every
/// write op and O(N²) work in multi-step `plan` calls.
#[derive(Serialize)]
struct ProjectNoHistory<'a> {
    version: u32,
    sample_rate: u32,
    tracks: &'a [Track],
    #[serde(skip_serializing_if = "slice_is_empty")]
    buses: &'a [Bus],
    #[serde(skip_serializing_if = "Master::is_default")]
    master: &'a Master,
    #[serde(skip_serializing_if = "Timeline::is_default")]
    timeline: &'a Timeline,
}

fn slice_is_empty<T>(s: &[T]) -> bool { s.is_empty() }

/// The project as JSON, without its history.
pub fn project_value(p: &Project) -> Value {
    // Exhaustive destructure so adding a field to Project fails to compile until mirrored here.
    let Project { version, sample_rate, tracks, buses, master, timeline, history: _ } = p;
    serde_json::to_value(ProjectNoHistory {
        version: *version,
        sample_rate: *sample_rate,
        tracks,
        buses,
        master,
        timeline,
    })
    .expect("a project serializes")
}

fn escape(token: &str) -> String { token.replace('~', "~0").replace('/', "~1") }
fn unescape(token: &str) -> String { token.replace("~1", "/").replace("~0", "~") }

/// Every change from `a` to `b` (module docs).
pub fn diff(a: &Value, b: &Value) -> Vec<Change> {
    let mut out = Vec::new();
    walk(a, b, String::new(), &mut out);
    out
}

fn walk(a: &Value, b: &Value, path: String, out: &mut Vec<Change>) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let mut keys: Vec<&String> = x.keys().chain(y.keys()).collect();
            keys.sort();
            keys.dedup();
            for k in keys {
                let p = format!("{path}/{}", escape(k));
                match (x.get(k), y.get(k)) {
                    (Some(u), Some(v)) => walk(u, v, p, out),
                    (u, v) => out.push(Change { path: p, before: u.cloned(), after: v.cloned() }),
                }
            }
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            for (i, (u, v)) in x.iter().zip(y).enumerate() { walk(u, v, format!("{path}/{i}"), out); }
        }
        _ if a != b => out.push(Change { path, before: Some(a.clone()), after: Some(b.clone()) }),
        _ => {}
    }
}

/// The undo patches of a diff: each path's value before.
pub fn undo_patches(changes: &[Change]) -> Vec<Patch> {
    changes.iter().map(|c| Patch { path: c.path.clone(), absent: c.before.is_none(), before: c.before.clone() }).collect()
}

/// Apply undo patches to a project value (history excluded). Errors when a path no longer fits
/// (the file was edited by hand since).
pub fn apply_patches(v: &mut Value, patches: &[Patch]) -> Result<(), String> {
    for p in patches {
        if p.path.is_empty() {
            if p.absent { return Err("cannot remove the whole project".into()); }
            *v = p.before.clone().unwrap_or(Value::Null);
            continue;
        }
        let tokens: Vec<String> = p.path.strip_prefix('/').ok_or_else(|| format!("{:?} is not a JSON pointer", p.path))?.split('/').map(unescape).collect();
        let (last, parents) = tokens.split_last().expect("a non-empty pointer has a token");
        let mut cur = &mut *v;
        for t in parents {
            cur = match cur {
                Value::Object(o) => o.get_mut(t),
                Value::Array(a) => t.parse::<usize>().ok().and_then(|i| a.get_mut(i)),
                _ => None,
            }
            .ok_or_else(|| format!("{} no longer exists", p.path))?;
        }
        match cur {
            Value::Object(o) => {
                if p.absent { o.remove(last); } else { o.insert(last.clone(), p.before.clone().unwrap_or(Value::Null)); }
            }
            Value::Array(a) => {
                let i = last.parse::<usize>().ok().filter(|i| *i < a.len()).ok_or_else(|| format!("{} no longer exists", p.path))?;
                if p.absent { return Err(format!("{}: cannot remove an array element", p.path)); }
                a[i] = p.before.clone().unwrap_or(Value::Null);
            }
            _ => return Err(format!("{} no longer exists", p.path)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn diff_and_undo_round_trip() {
        let a = json!({"a": 1, "b": {"c": [1, 2, 3], "d": "x"}, "e": [1], "k/~": 1});
        let b = json!({"a": 2, "b": {"c": [1, 5, 3]}, "e": [1, 2], "f": true, "k/~": 2});
        let d = diff(&a, &b);
        let paths: Vec<&str> = d.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["/a", "/b/c/1", "/b/d", "/e", "/f", "/k~1~0"]);
        assert_eq!(d[2].after, None);
        assert_eq!(d[4].before, None);
        let mut v = b.clone();
        apply_patches(&mut v, &undo_patches(&d)).unwrap();
        assert_eq!(v, a);
        assert!(diff(&a, &a).is_empty());
        // a path that is gone
        let mut w = json!({});
        assert!(apply_patches(&mut w, &undo_patches(&d)).is_err());
    }

    #[test]
    fn project_value_matches_full_serialization_without_history() {
        let mut p = Project::new();
        p.history.push(tapehand_project::HistoryEntry { op: "set".into(), args: json!({}), undo: Vec::new() });
        let expected = |proj: &Project| {
            let mut v = serde_json::to_value(proj).unwrap();
            v.as_object_mut().unwrap().remove("history");
            v
        };
        assert_eq!(project_value(&p), expected(&p));
        p.master.gain_db = -3.0;
        p.timeline.crossfade_ms = 20.0;
        assert_eq!(project_value(&p), expected(&p));
    }
}
