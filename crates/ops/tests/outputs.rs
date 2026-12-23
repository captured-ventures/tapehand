//! A render doesn't replace a file the project needs, however its path is written.

mod common;

use std::io::Write;
use std::path::Path;

use common::*;
use tapehand_ops::{apply, Ctx, OpError};
use tapehand_project::Project;
use serde_json::json;

/// A project of its own files: a track, a clip that plays another file, and a preset on the track
/// and one on a bus. (The plugin isn't installed: an output is refused before anything is loaded.)
const EVERYTHING: &str = r#"{
  "version": 1, "sample_rate": 48000,
  "tracks": [{ "id": "vo", "file": "audio/line1.wav",
    "clips": [{ "id": "c1", "start": 0 }, { "id": "c2", "start": 48000, "file": "audio/line2.wav" }],
    "inserts": [{ "id": "comp", "kind": "clap", "plugin": { "id": "x.y.z", "name": "Z" }, "preset": "presets/vo.preset" }] }],
  "buses": [{ "id": "room", "return": true,
    "inserts": [{ "id": "verb", "kind": "clap", "plugin": { "id": "x.y.z", "name": "Z" }, "preset": "presets/room.preset" }] }]
}"#;

fn try_render(ctx: &Ctx, p: &Project, output: &str) -> Result<(), OpError> { apply(ctx, p, "render", json!({ "output": output })).map(|_| ()) }

/// Refused as an argument that can't be used, saying what the file is.
fn refused(ctx: &Ctx, p: &Project, output: &str, what: &str) {
    let e = try_render(ctx, p, output).expect_err(output);
    assert_eq!(e.code(), 2, "{output}: {e}");
    assert!(e.message().contains(what) && e.message().contains("write the output to another file"), "{output}: {e}");
}

/// Every file under `dir` with what is in it.
fn contents(dir: &Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap()) {
        // not `e.file_type()`: a link to a folder is not to be walked into
        if e.file_type().unwrap().is_dir() { out.extend(contents(&e.path())); } else { out.push((e.path(), std::fs::read(e.path()).unwrap_or_default())); }
    }
    out.sort();
    out
}

/// Make `link` lead to the folder `target`. On Windows a junction, which needs no special rights.
fn link_folder(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        // mklink takes a `/` for a switch; put together from its parts, a path has none
        let plain = |p: &Path| p.components().collect::<std::path::PathBuf>();
        let o = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(plain(link)).arg(plain(target)).output().unwrap();
        assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    }
}

/// One track `host` with a second of sound.
fn one_track(s: &Scratch) -> Project {
    s.wav("host.wav", 1, &sine(220.0, -12.0, 48_000));
    let p = step(&s.ctx(), &Project::new(), "add-track", json!({ "file": "audio/host.wav" }));
    std::fs::write(s.file(), p.to_pretty_json()).unwrap();
    p
}

#[test]
fn an_output_is_never_a_file_the_project_needs() {
    let s = Scratch::new("outputs");
    let p = Project::from_json(EVERYTHING).unwrap();
    std::fs::write(s.file(), EVERYTHING).unwrap();
    std::fs::create_dir_all(s.proj().join("presets")).unwrap();
    std::fs::create_dir_all(s.proj().join(".tapeh")).unwrap();
    // None of them is sound: were anything loaded before the check, the error would be another.
    for f in ["audio/line1.wav", "audio/line2.wav", "presets/vo.preset", "presets/room.preset", ".tapeh/pending.json"] {
        std::fs::write(s.proj().join(f), f).unwrap();
    }
    let before = contents(&s.proj());
    let absolute = s.proj().join("audio/line2.wav");
    for ctx in [s.ctx(), Ctx { dry_run: true, ..s.ctx() }] {
        for (output, what) in [
            ("demo.tapeh.json", "is the project file"),
            ("audio/line1.wav", "is the audio file of track \"vo\""),
            ("audio/line2.wav", "is the audio file of track \"vo\""),
            ("./audio/../audio//line1.wav", "is the audio file of track \"vo\""),
            (absolute.to_str().unwrap(), "is the audio file of track \"vo\""),
            ("presets/vo.preset", "is the preset of insert \"comp\""),
            ("presets/room.preset", "is the preset of insert \"verb\""),
            (".tapeh/pending.json", "is in .tapeh"),
            (".tapeh/new.wav", "is in .tapeh"),
            (".tapeh/new/x.wav", "is in .tapeh"),
            (".tapeh", "is in .tapeh"),
        ] {
            refused(&ctx, &p, output, what);
        }
    }
    // A file that is missing is still the one the project names.
    std::fs::remove_file(s.proj().join("audio/line1.wav")).unwrap();
    refused(&s.ctx(), &p, "audio/line1.wav", "is the audio file of track");
    std::fs::write(s.proj().join("audio/line1.wav"), "audio/line1.wav").unwrap();
    assert_eq!(contents(&s.proj()), before);
}

/// A folder can hold several projects.
#[test]
fn an_output_is_never_another_project() {
    let s = Scratch::new("outputs-other");
    let p = one_track(&s);
    std::fs::create_dir_all(s.proj().join("ads")).unwrap();
    link_folder(&s.proj().join("ads"), &s.proj().join("more"));
    s.wav("theirs.wav", 1, &sine(330.0, -12.0, 4800));
    let theirs = step(&s.ctx(), &Project::new(), "add-track", json!({ "file": "audio/theirs.wav" }));
    std::fs::write(s.proj().join("other.tapeh.json"), theirs.to_pretty_json()).unwrap();
    std::fs::write(s.proj().join("ads/spot.tapeh.json"), "{ half repaired").unwrap();
    let before = contents(&s.proj());
    for ctx in [s.ctx(), Ctx { dry_run: true, ..s.ctx() }] {
        for output in ["other.tapeh.json", "./ads/../other.tapeh.json", "ads/spot.tapeh.json", "more/spot.tapeh.json"] { refused(&ctx, &p, output, "is another project"); }
        if s.proj().join("OTHER.TAPEH.JSON").exists() { refused(&ctx, &p, "OTHER.TAPEH.JSON", "is another project"); }
    }
    assert_eq!(contents(&s.proj()), before);
    // What the other one plays may be a render of this one, to be made again.
    try_render(&s.ctx(), &p, "audio/theirs.wav").unwrap();
    // The end of the name decides, not a part of it.
    std::fs::write(s.proj().join("other.tapeh.json.wav"), "an earlier render").unwrap();
    try_render(&s.ctx(), &p, "other.tapeh.json.wav").unwrap();
}

#[test]
fn any_other_file_may_be_replaced() {
    let s = Scratch::new("outputs-ok");
    let p = one_track(&s);
    // twice: the second one replaces an earlier render
    for output in ["out/mix.wav", "out/mix.wav", "audio/mix.wav", "tapeh/x.wav", ".tapeh.wav"] {
        try_render(&s.ctx(), &p, output).unwrap_or_else(|e| panic!("{output}: {e}"));
        assert!(s.proj().join(output).is_file(), "{output}");
    }
    std::fs::write(s.proj().join("old.wav"), "an earlier render").unwrap();
    try_render(&s.ctx(), &p, "old.wav").unwrap();
    assert!(std::fs::read(s.proj().join("old.wav")).unwrap().starts_with(b"RIFF"));
}

#[test]
fn a_linked_folder_does_not_hide_what_the_file_is() {
    let s = Scratch::new("outputs-links");
    let p = one_track(&s);
    std::fs::create_dir_all(s.proj().join("audio/takes")).unwrap();
    std::fs::create_dir_all(s.proj().join(".tapeh")).unwrap();
    for (link, target) in [("sounds", "audio"), ("deep", "audio/takes"), ("state", ".tapeh"), ("here", ".")] { link_folder(&s.proj().join(target), &s.proj().join(link)); }
    let before = contents(&s.proj());
    refused(&s.ctx(), &p, "sounds/host.wav", "is the audio file of track \"host\"");
    refused(&s.ctx(), &p, "here/demo.tapeh.json", "is the project file");
    refused(&s.ctx(), &p, "here/sounds/host.wav", "is the audio file of track \"host\"");
    refused(&s.ctx(), &p, "state/new.wav", "is in .tapeh");
    refused(&s.ctx(), &p, "state/new/x.wav", "is in .tapeh");
    // On Unix `deep/..` is the parent of the folder linked to; Windows takes it off the text first.
    if cfg!(unix) { refused(&s.ctx(), &p, "deep/../host.wav", "is the audio file of track \"host\""); }
    assert_eq!(contents(&s.proj()), before);
    // A link is no reason to refuse another file.
    try_render(&s.ctx(), &p, "sounds/mix.wav").unwrap();
    assert!(s.proj().join("audio/mix.wav").is_file());
}

/// The track's own file can be the link, and the recording it leads to the output.
#[cfg(unix)]
#[test]
fn a_recording_behind_a_link_is_the_recording() {
    let s = Scratch::new("outputs-file-link");
    let p = one_track(&s);
    let recording = s.root.join("recording.wav");
    std::fs::rename(s.proj().join("audio/host.wav"), &recording).unwrap();
    std::os::unix::fs::symlink(&recording, s.proj().join("audio/host.wav")).unwrap();
    let before = std::fs::read(&recording).unwrap();
    refused(&s.ctx(), &p, recording.to_str().unwrap(), "is the audio file of track \"host\"");
    assert_eq!(std::fs::read(&recording).unwrap(), before);
}

/// Windows and most Macs take `AUDIO/HOST.WAV` for `audio/host.wav`; Linux makes a new file.
#[test]
fn upper_and_lower_case_as_the_disk_sees_them() {
    let s = Scratch::new("outputs-case");
    let p = one_track(&s);
    std::fs::create_dir_all(s.proj().join(".tapeh")).unwrap();
    let before = std::fs::read(s.proj().join("audio/host.wav")).unwrap();
    let same = s.proj().join("AUDIO/HOST.WAV").exists();
    // Not println!, which a passing test keeps to itself: the log should say which half was tested.
    writeln!(std::io::stderr(), "outputs-case: upper and lower case are {} here", if same { "the same" } else { "different" }).unwrap();
    assert!(same || !cfg!(windows));
    if same {
        refused(&s.ctx(), &p, "AUDIO/HOST.WAV", "is the audio file of track \"host\"");
        refused(&s.ctx(), &p, "Demo.Tapeh.JSON", "is the project file");
        refused(&s.ctx(), &p, ".TAPEH/new.wav", "is in .tapeh");
    } else {
        try_render(&s.ctx(), &p, "AUDIO/HOST.WAV").unwrap();
    }
    assert_eq!(std::fs::read(s.proj().join("audio/host.wav")).unwrap(), before);
}
