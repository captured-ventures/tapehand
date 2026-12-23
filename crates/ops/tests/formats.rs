//! MP3, FLAC and AAC files through the op set (`tapehand-media` tests the decoding itself).

mod common;

use common::*;
use tapehand_ops::{apply, Ctx};
use tapehand_project::Project;
use serde_json::{json, Value};

/// Copies files of `tapehand-media`'s tests into the project's `audio/`. They hold 1 s of sound
/// that starts at 0.25 s, at full level.
fn put(s: &Scratch, names: &[&str]) {
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../media/tests/data");
    std::fs::create_dir_all(s.proj().join("audio")).unwrap();
    for n in names { std::fs::copy(data.join(n), s.proj().join("audio").join(n)).unwrap(); }
}

fn report(ctx: &Ctx, p: &Project, op: &str, args: Value) -> Value { apply(ctx, p, op, args.clone()).unwrap_or_else(|e| panic!("{op} {args}: {e:?}")).report }

fn add(s: &Scratch, p: &Project, name: &str) -> (Project, Value) {
    let args = json!({ "file": format!("audio/{name}") });
    (step(&s.ctx(), p, "add-track", args.clone()), report(&s.ctx(), p, "add-track", args))
}

fn render(s: &Scratch, p: &Project) -> (Value, Vec<f32>) {
    let r = report(&s.ctx(), p, "render", json!({ "output": "out.wav" }));
    (r, tapehand_wavio::read_file(s.proj().join("out.wav")).unwrap().channel(0))
}

/// The first sample louder than a quarter of full scale.
fn onset(x: &[f32]) -> usize { x.iter().position(|v| v.abs() > 0.25).expect("sound") }

fn notes(r: &Value) -> Vec<String> { r["notes"].as_array().map(|n| n.iter().map(|x| x.as_str().unwrap().to_string()).collect()).unwrap_or_default() }

#[test]
fn a_flac_renders_as_its_wav_does() {
    let s = Scratch::new("fmt-flac");
    put(&s, &["stereo48.flac"]);
    let a = tapehand_media::decode(&std::fs::read(s.proj().join("audio/stereo48.flac")).unwrap()).unwrap();
    s.wav("same.wav", 2, &a.samples);
    let (flac, r) = add(&s, &Project::new(), "stereo48.flac");
    assert_eq!((&r["format"], &r["source_rate"], &r["channels"], &r["frames"]), (&json!("flac"), &json!(48_000), &json!(2), &json!(48_000)));
    let (wav, r) = add(&s, &Project::new(), "same.wav");
    assert_eq!(r["format"], "f32");
    assert_eq!(render(&s, &flac).0["sha256"], render(&s, &wav).0["sha256"]);
    let d = report(&s.ctx(), &flac, "diff", json!({ "a": "audio/stereo48.flac", "b": "audio/same.wav" }));
    assert_eq!((&d["identical"], &d["same_bytes"]), (&json!(true), &json!(false)));
}

#[test]
fn lossy_files_land_on_the_sample_at_any_rate() {
    let s = Scratch::new("fmt-lossy");
    for (name, format, rate) in [("stereo48.mp3", "mp3", 48_000), ("mono441.mp3", "mp3", 44_100), ("stereo48.m4a", "aac", 48_000), ("mono441.m4a", "aac", 44_100)] {
        put(&s, &[name]);
        let (p, r) = add(&s, &Project::new(), name);
        assert_eq!((&r["format"], &r["source_rate"], &r["frames"]), (&json!(format), &json!(rate), &json!(rate)), "{name}");
        assert_eq!(notes(&r), [""; 0], "{name}");
        let info = report(&s.ctx(), &p, "info", json!({}));
        assert_eq!((&info["tracks"][0]["format"], &info["output_frames"], &info["problems"]), (&json!(format), &json!(48_000), &json!([])), "{name}");
        let (r, x) = render(&s, &p);
        assert_eq!((x.len(), notes(&r)), (48_000, vec![]), "{name}");
        assert!(onset(&x).abs_diff(12_000) <= 12, "{name}: the sound starts at {}", onset(&x));
    }
}

#[test]
fn clips_and_loops_of_a_compressed_file() {
    let s = Scratch::new("fmt-clips");
    put(&s, &["stereo48.m4a", "stereo48.mp3"]);
    let (p, _) = add(&s, &Project::new(), "stereo48.m4a");
    // the sound alone, at 2 s; and the other file at 4 s, looped from its start to its end
    let p = step(&s.ctx(), &p, "clip", json!({ "action": "add", "track": "stereo48", "start": "2s", "from": "250ms" }));
    let r = report(&s.ctx(), &p, "clip", json!({ "action": "add", "track": "stereo48", "file": "audio/stereo48.mp3", "start": "4s", "loop": { "length": "3s" } }));
    assert_eq!((&r["placed"]["file_frames"], &r["placed"]["loop"]["seams"]), (&json!(48_000), &json!(2)), "{r}");
    let p = step(&s.ctx(), &p, "clip", json!({ "action": "add", "track": "stereo48", "file": "audio/stereo48.mp3", "start": "4s", "loop": { "length": "3s" } }));
    let (_, x) = render(&s, &p);
    assert_eq!(x.len(), 7 * 48_000);
    assert!(onset(&x).abs_diff(2 * 48_000) <= 150, "{}", onset(&x)); // it fades in
    for start in [4, 5, 6] {
        let at = start * 48_000;
        assert!(onset(&x[at + 4800..]).abs_diff(12_000 - 4800) <= 12, "the round at {start} s");
    }
}

#[test]
fn what_is_odd_about_a_file_is_said_everywhere_it_matters() {
    let s = Scratch::new("fmt-notes");
    put(&s, &["untagged.mp3"]);
    let (p, r) = add(&s, &Project::new(), "untagged.mp3");
    let odd = |n: &[String]| n.iter().any(|n| n.contains("audio/untagged.mp3: the file doesn't say how much silence"));
    assert!(odd(&notes(&r)), "{r}");
    assert!(odd(&notes(&report(&s.ctx(), &p, "info", json!({}))["tracks"][0])));
    assert!(odd(&notes(&render(&s, &p).0)));
    assert!(odd(&notes(&report(&s.ctx(), &p, "analyze", json!({ "files": ["audio/untagged.mp3"] })))));
    assert!(odd(&notes(&report(&s.ctx(), &p, "diff", json!({ "a": "audio/untagged.mp3", "b": "audio/untagged.mp3" })))));
    assert!(odd(&notes(&report(&s.ctx(), &p, "clip", json!({ "action": "add", "track": "untagged", "file": "audio/untagged.mp3", "start": 0 })))));
}

#[test]
fn the_audio_of_a_video_is_a_track_and_what_cant_be_read_is_refused() {
    let s = Scratch::new("fmt-video");
    put(&s, &["video.mp4", "he.m4a", "surround.m4a"]);
    let (p, r) = add(&s, &Project::new(), "video.mp4");
    assert_eq!((&r["id"], &r["format"]), (&json!("video"), &json!("aac")));
    assert!(onset(&render(&s, &p).1).abs_diff(12_000 + 4768) <= 12, "it starts as late as in the video");
    for (name, needle) in [("he.m4a", "HE-AAC"), ("surround.m4a", "6 channels")] {
        let e = format!("{:?}", apply(&s.ctx(), &p, "add-track", json!({ "file": format!("audio/{name}") })).err().expect("refused"));
        assert!(e.contains("Invalid") && e.contains(needle) && e.contains(name), "{e}");
    }
}
