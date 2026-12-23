//! An eval task prepared in its own folder, solved by hand and checked.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use tapehand_agent::eval::{load_tasks, prepare, Task};
use tapehand_agent::verify::{verify, Check};
use serde_json::Value;

pub struct Dir(pub PathBuf);
impl Drop for Dir {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}

pub fn task(name: &str) -> (Task, Dir, PathBuf) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus/agent");
    let t = load_tasks(&dir).unwrap().into_iter().find(|t| t.name == name).unwrap();
    // tests run side by side, some on the same task
    static N: AtomicU32 = AtomicU32::new(0);
    let d = Dir(std::env::temp_dir().join(format!("tapeh-task-{}-{}-{name}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))));
    let project = prepare(&t, &d.0).unwrap();
    (t, d, project)
}

pub fn checks(t: &Task, project: &Path) -> Vec<Check> {
    verify(project, t.preset, &t.preset.criteria().with_overrides(&t.criteria).unwrap(), &t.forbidden_cuts, None)
}

pub fn run(project: &Path, steps: Vec<(&str, Value)>) {
    for (op, args) in steps { tapehand_ops::run_file(project, op, args.clone(), false).unwrap_or_else(|e| panic!("{op} {args}: {e:?}")); }
}

pub fn failed(c: &[Check]) -> Vec<&str> { c.iter().filter(|c| !c.pass).map(|c| c.name.as_str()).collect() }
