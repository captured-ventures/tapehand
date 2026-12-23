//! Requests: calls held by the approval gate until the user answers, in
//! `<project dir>/.tapeh/pending.json`.
//!
//! ```json
//! {"version": 1, "last": 1, "items": [{"id": "p1", "project": "show.tapeh.json", "op": "render",
//!   "args": {"output": "out/show.wav"}, "kind": "full_render", "reason": "...", "details": {}}]}
//! ```
//!
//! `project` is the project file's name (one directory can hold several projects); `op` and
//! `args` are what to run once approved (for a long cut the arguments as applied, times in
//! samples); `kind` is `full_render`, `long_cut`, `cut_total`
//! or `replace_project`; `details` holds the cut `regions` for `long_cut`, the totals for
//! `cut_total` and the range's share of the program for a `full_render` with a range. An item equal in project,
//! op and arguments to one already there is not added again (its id is returned). Ids are `p1`,
//! `p2`, ... in order; `last` is the last number given, because an id is never used again: a
//! `tapeh approve` typed earlier must not approve something the user hasn't seen.
//!
//! `tapeh auto` asks about them after its session. Otherwise the user answers with `tapeh requests`,
//! `tapeh approve` and `tapeh reject`. An answered one leaves the list. The file is written
//! atomically.

use std::path::{Path, PathBuf};

use tapehand_ops::OpError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Item {
    pub id: String,
    pub project: String,
    pub op: String,
    pub args: Value,
    pub kind: String,
    pub reason: String,
    #[serde(default)]
    pub details: Value,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Pending {
    pub version: u32,
    /// The number in the last id given (missing in files from before it was kept).
    #[serde(default)]
    pub last: u64,
    pub items: Vec<Item>,
}

/// `<dir>/.tapeh/pending.json`.
pub fn file(dir: &Path) -> PathBuf { dir.join(".tapeh").join("pending.json") }

/// The pending items (none if the file doesn't exist).
pub fn load(dir: &Path) -> Result<Pending, OpError> {
    let f = file(dir);
    match std::fs::read_to_string(&f) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| OpError::Invalid(format!("{} is not a pending file: {e}", f.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Pending { version: 1, last: 0, items: Vec::new() }),
        Err(e) => Err(OpError::Io(format!("cannot read {}: {e}", f.display()))),
    }
}

/// Write the pending items (atomically).
pub fn save(dir: &Path, p: &Pending) -> Result<PathBuf, OpError> {
    let f = file(dir);
    let parent = f.parent().expect("pending file has a directory");
    std::fs::create_dir_all(parent).map_err(|e| OpError::Io(format!("cannot create {}: {e}", parent.display())))?;
    let mut text = serde_json::to_string_pretty(p).expect("JSON prints");
    text.push('\n');
    tapehand_ops::write_atomic(&f, text.as_bytes())?;
    Ok(f)
}

/// Remove the items with these ids (the rest are kept, in order).
pub fn remove(dir: &Path, ids: &[String]) -> Result<(), OpError> {
    let mut p = load(dir)?;
    // so that a file without `last` doesn't give these ids again
    p.last = ids.iter().filter_map(|i| i.strip_prefix('p')?.parse().ok()).fold(p.last, u64::max);
    p.items.retain(|i| !ids.contains(&i.id));
    save(dir, &p).map(|_| ())
}

/// Add an item (its id is assigned); returns the id and the file.
pub fn add(dir: &Path, mut item: Item) -> Result<(String, PathBuf), OpError> {
    let f = file(dir);
    let mut p = load(dir)?;
    if let Some(old) = p.items.iter().find(|i| i.project == item.project && i.op == item.op && i.args == item.args) {
        return Ok((old.id.clone(), f));
    }
    p.last = p.items.iter().filter_map(|i| i.id.strip_prefix('p')?.parse().ok()).fold(p.last, u64::max).saturating_add(1);
    item.id = format!("p{}", p.last);
    let id = item.id.clone();
    p.items.push(item);
    save(dir, &p)?;
    Ok((id, f))
}

/// `tapeh <verb> "<project>" [id]`, to be pasted into a shell.
///
/// Double quotes are the only ones cmd, PowerShell and Bash share. On Windows it could be any of the
/// three, so a path with something special inside them in one of these (`$`, a backtick, cmd's
/// `%NAME%`, a typographic quote: PowerShell takes those for `"`) is left for the user to fill in: a
/// folder's name must never become a command. Elsewhere the shell knows single quotes.
pub fn command(verb: &str, project: &Path, id: Option<&str>) -> String {
    let path = project.display().to_string();
    let special = |extra: &str| path.chars().any(|c| "$`\"".contains(c) || extra.contains(c) || c.is_control());
    let quoted = if cfg!(windows) {
        if special("\u{201c}\u{201d}\u{201e}") || path.matches('%').count() > 1 { "<project>".to_string() } else { format!("\"{path}\"") }
    } else if special("\\!") {
        format!("'{}'", path.replace('\'', r"'\''"))
    } else {
        format!("\"{path}\"")
    };
    let mut s = format!("tapeh {verb} {quoted}");
    if let Some(id) = id { s.push_str(&format!(" {id}")); }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_dedupes_and_numbers() {
        let dir = std::env::temp_dir().join(format!("tapeh-pending-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let item = |op: &str, out: &str| Item {
            id: String::new(),
            project: "a.tapeh.json".into(),
            op: op.into(),
            args: serde_json::json!({ "output": out }),
            kind: "full_render".into(),
            reason: "r".into(),
            details: Value::Null,
        };
        assert_eq!(add(&dir, item("render", "x.wav")).unwrap().0, "p1");
        assert_eq!(add(&dir, item("render", "y.wav")).unwrap().0, "p2");
        assert_eq!(add(&dir, item("render", "x.wav")).unwrap().0, "p1");
        assert_eq!(load(&dir).unwrap().items.len(), 2);
        remove(&dir, &["p1".to_string()]).unwrap();
        let left = load(&dir).unwrap();
        assert_eq!(left.items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["p2"]);
        // Ids keep counting up after a removal.
        assert_eq!(add(&dir, item("render", "z.wav")).unwrap().0, "p3");
        remove(&dir, &["p2".to_string(), "p3".to_string()]).unwrap();
        assert!(load(&dir).unwrap().items.is_empty());
        // ... and when the list was empty: an id is never used again.
        assert_eq!(add(&dir, item("render", "x.wav")).unwrap().0, "p4");
        // A file from before `last` was kept.
        std::fs::write(file(&dir), r#"{"version": 1, "items": [{"id": "p7", "project": "a.tapeh.json", "op": "render", "args": {}, "kind": "full_render", "reason": "r"}]}"#).unwrap();
        remove(&dir, &["p7".to_string()]).unwrap();
        assert_eq!(add(&dir, item("render", "x.wav")).unwrap().0, "p8");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_command_to_paste() {
        let c = |p: &str| command("approve", Path::new(p), Some("p1"));
        assert_eq!(c("my show/a.tapeh.json"), "tapeh approve \"my show/a.tapeh.json\" p1");
        assert_eq!(c("Bob's show/a.tapeh.json"), "tapeh approve \"Bob's show/a.tapeh.json\" p1");
        assert_eq!(command("requests", Path::new("a.tapeh.json"), None), "tapeh requests \"a.tapeh.json\"");
        assert_eq!(c("50% off/a.tapeh.json"), "tapeh approve \"50% off/a.tapeh.json\" p1");
        // A folder's name can't run anything, whichever shell it is pasted into.
        let (dollar, backtick, both) = (c("$(calc)/a.tapeh.json"), c("`calc`/a.tapeh.json"), c("Bob's $(calc)/a.tapeh.json"));
        if cfg!(windows) {
            for s in [dollar, backtick, both, c("a\u{201d}; calc/a.tapeh.json"), c("%PATH%/a.tapeh.json")] { assert_eq!(s, "tapeh approve <project> p1"); }
        } else {
            assert_eq!(dollar, "tapeh approve '$(calc)/a.tapeh.json' p1");
            assert_eq!(backtick, "tapeh approve '`calc`/a.tapeh.json' p1");
            assert_eq!(both, r"tapeh approve 'Bob'\''s $(calc)/a.tapeh.json' p1");
        }
    }
}
