//! What a path names, and the files an output may not replace.
//!
//! An op that writes a file replaces what is there, and `undo` can't bring that back. So an output
//! may not be the project file, a file the project plays, a plugin preset, anything in `.tapeh/` or
//! another project ([check_output]). Every other file may be replaced: rendering twice to the same
//! name is normal. That includes audio only another project plays, because it can be a render of
//! this one that has to be made again.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use tapehand_project::{Insert, Project, Track};

use crate::OpError;

/// The folder next to the project where the MCP server and `tapeh auto` keep their files.
pub const STATE_DIR: &str = ".tapeh";

/// `p` made absolute (against the current directory) and normalized by its text (`.` dropped,
/// `..` popped; links are not followed).
pub fn absolute(p: &Path) -> PathBuf { normalize(&full(p)) }

/// `p` made absolute, naming the same file: on Unix a `..` stays, because after a link it leads to
/// the parent of the folder linked to.
fn full(p: &Path) -> PathBuf { std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()) }

/// Normalization by the text of the path alone.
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

fn same_name(a: &OsStr, b: &OsStr) -> bool {
    if cfg!(windows) { a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase() } else { a == b }
}

/// `p` is `base` or inside it, going by their text (both absolute and normalized; upper and lower
/// case are the same on Windows).
pub fn within(p: &Path, base: &Path) -> bool {
    let mut pc = p.components();
    base.components().all(|b| pc.next().is_some_and(|c| same_name(c.as_os_str(), b.as_os_str())))
}

/// Both exist and are the same file or folder, whatever they are called. The text of a path can't
/// tell: a folder may be a link, and most Macs don't tell upper from lower case.
#[cfg(unix)]
fn same_on_disk(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    id(a).is_some_and(|x| id(b) == Some(x))
}

#[cfg(not(unix))]
fn same_on_disk(a: &Path, b: &Path) -> bool {
    // Two results of `canonicalize`: they have a prefix of their own (`\\?\`), so one can't be
    // compared with an ordinary path.
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    real(a).is_some_and(|x| real(b).is_some_and(|y| within(&x, &y) && within(&y, &x)))
}

/// `p` with its links followed as far as it exists; the rest, which is still to be made, as given.
fn real(p: &Path) -> PathBuf {
    p.ancestors()
        .find_map(|a| Some(std::fs::canonicalize(a).ok()?.join(p.strip_prefix(a).ok()?)))
        .unwrap_or_else(|| p.to_path_buf())
}

/// Is `p` this file? By name, so that a file that isn't there counts too, or on disk.
pub fn is_file(p: &Path, file: &Path) -> bool {
    let (a, b) = (absolute(p), absolute(file));
    (within(&a, &b) && within(&b, &a)) || same_on_disk(p, &full(file))
}

/// Is `p` this folder, or in it?
fn is_in(p: &Path, folder: &Path) -> bool { within(&absolute(p), &absolute(folder)) || real(p).ancestors().any(|a| same_on_disk(a, folder)) }

/// Is there a project file here? By the name it has on disk, which can differ from the one in `p`
/// (upper and lower case, a link, a short name on Windows). Not by reading it: a project somebody
/// is repairing by hand is one too.
fn is_project(p: &Path) -> bool {
    p.is_file() && real(p).file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().ends_with(".tapeh.json"))
}

/// Refuse to write to `output` (relative to the project folder `dir`, or absolute) when it is a file
/// the project needs, or another project. `arg` is the argument's name, for the message. Without `project` (it can't be
/// read) its audio and presets aren't known.
pub fn check_output(dir: &Path, project_file: Option<&Path>, project: Option<&Project>, arg: &str, output: &str) -> Result<(), OpError> {
    // `dir` may be relative: `tapeh render show.tapeh.json` gives "."
    let dir = full(dir);
    let out = full(&dir.join(output));
    let names = |file: &str| is_file(&out, &dir.join(file));
    let what = if project_file.is_some_and(|f| is_file(&out, f)) {
        Some("the project file".to_string())
    } else if is_in(&out, &dir.join(STATE_DIR)) {
        Some(format!("in {STATE_DIR}, where tapehand keeps its own files"))
    } else if is_project(&out) {
        Some("another project".to_string())
    } else {
        project.and_then(|p| {
            let plays = |t: &&Track| names(&t.file) || t.clips.iter().filter_map(|c| c.file.as_deref()).any(names);
            let has_preset = |i: &&Insert| i.preset.as_deref().is_some_and(names);
            let mut inserts = p.tracks.iter().flat_map(|t| &t.inserts).chain(p.buses.iter().flat_map(|b| &b.inserts));
            p.tracks.iter().find(plays).map(|t| format!("the audio file of track {:?}", t.id))
                .or_else(|| inserts.find(has_preset).map(|i| format!("the preset of insert {:?}", i.id)))
        })
    };
    match what {
        Some(what) => Err(OpError::Usage(format!("{arg}: {output:?} is {what}; write the output to another file"))),
        None => Ok(()),
    }
}
