//! Calls held by the approval gate: `<project dir>/.tapeh/pending.json`.
//!
//! ```json
//! {"version": 1, "items": [{"id": "p1", "project": "show.tapeh.json", "op": "render",
//!   "args": {"output": "out/show.wav"}, "kind": "full_render", "reason": "...", "details": {}}]}
//! ```
//!
//! `project` is the project file's name (one directory can hold several projects); `op` and
//! `args` are what to run once approved (`tapeh op <op> <project> --args '<args>'`; for a long cut
//! the arguments as applied, times in samples); `kind` is `full_render`, `long_cut`, `cut_total`
//! or `replace_project`; `details` holds the cut `regions` for `long_cut`, the totals for
//! `cut_total` and the range's share of the program for a `full_render` with a range. An item equal in project,
//! op and arguments to one already there is not added again (its id is returned). Ids are `p1`,
//! `p2`, ... in order. `tapeh auto` reads the file after the session, asks the user, and removes
//! what it handled. The file is written atomically.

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
    pub items: Vec<Item>,
}

/// `<dir>/.tapeh/pending.json`.
pub fn file(dir: &Path) -> PathBuf { dir.join(".tapeh").join("pending.json") }

/// The pending items (none if the file doesn't exist).
pub fn load(dir: &Path) -> Result<Pending, OpError> {
    let f = file(dir);
    match std::fs::read_to_string(&f) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| OpError::Invalid(format!("{} is not a pending file: {e}", f.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Pending { version: 1, items: Vec::new() }),
        Err(e) => Err(OpError::Io(format!("cannot read {}: {e}", f.display()))),
    }
}

/// Write the pending items (atomically; the file is removed when there are none).
pub fn save(dir: &Path, p: &Pending) -> Result<PathBuf, OpError> {
    let f = file(dir);
    if p.items.is_empty() {
        return match std::fs::remove_file(&f) {
            Ok(()) => Ok(f),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(f),
            Err(e) => Err(OpError::Io(format!("cannot remove {}: {e}", f.display()))),
        };
    }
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
    let next = p.items.iter().filter_map(|i| i.id.strip_prefix('p')?.parse::<u64>().ok()).max().unwrap_or(0) + 1;
    item.id = format!("p{next}");
    let id = item.id.clone();
    p.items.push(item);
    save(dir, &p)?;
    Ok((id, f))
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
        assert!(!file(&dir).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
