//! `add-track`: add an audio file as a track.
//!
//! **References, doesn't copy (decided Stage 4a).** The project stores the file's path relative
//! to the project directory (forward slashes) and the file's SHA-256, so a project folder stays
//! self-contained and portable without duplicating audio. A file outside the project directory
//! needs `copy: true`: it is then copied to `audio/<name>` when the op is committed (not on a dry
//! run or in `plan`; undo leaves the copy in place). The file is decoded once to check it is a
//! supported format ([tapehand_media]) and to report its length; resampling to 48 kHz happens at render, as before.

use std::path::{Component, Path};

use tapehand_project::{is_valid_id, Clip, Mono, Project, Role, Track};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Ctx, Done, Effect, Kind, Op, OpError};

pub struct AddTrack;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Audio file: WAV, MP3, FLAC, AAC (M4A, or the audio of an MP4/MOV video); mono or stereo.
    /// Relative paths are relative to the project directory.
    pub file: String,
    /// Track id `[a-z0-9_-]{1,32}` (default: from the file name, made unique).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mono: Option<Mono>,
    /// Fader gain, dB (default 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
    /// -1 (left) ..= 1 (right), default 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan: Option<f64>,
    /// Play the file from this point on the timeline instead of from the start (one clip; see the clip op).
    #[serde(default, skip_serializing_if = "Option::is_none", with = "tapehand_project::opt_time")]
    #[schemars(schema_with = "tapehand_project::opt_time_schema")]
    pub start: Option<u64>,
    /// Copy the file to `audio/<name>` in the project directory (needed for a file outside it).
    #[serde(default)]
    pub copy: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    pub id: String,
    /// The path stored in the project (relative to its directory).
    pub file: String,
    pub sha256: String,
    /// `pcm16`, `pcm24`, `f32` (WAV), `mp3`, `flac` or `aac`.
    pub format: String,
    pub source_rate: u32,
    pub channels: u16,
    /// Frames at the file's own rate.
    pub frames: u64,
    pub duration_s: f64,
    /// The file is (or, on a dry run, would be) copied into the project.
    pub copied: bool,
    /// What is odd about the file (it may start late, a damaged part was silenced, ...).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// `path` relative to `dir` with forward slashes, if it is inside it (both canonicalized).
fn relative_inside(dir: &Path, path: &Path) -> Option<String> {
    let d = dir.canonicalize().ok()?;
    let p = path.canonicalize().ok()?;
    let rel = p.strip_prefix(&d).ok()?;
    let parts: Vec<String> = rel.components().map(|c| match c {
        Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
        _ => None,
    }).collect::<Option<_>>()?;
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// A track id from a file name: lowercase, other characters as `_`, at most 32, unique.
fn default_id(p: &Project, file: &Path) -> String {
    let stem = file.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut base: String = stem.chars().map(|c| if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' { c } else { '_' }).take(28).collect();
    if base.is_empty() { base = "track".into(); }
    let mut id = base.clone();
    let mut n = 2;
    while p.tracks.iter().any(|t| t.id == id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// An audio file taken into the project: checked, hashed, and its project-relative path.
pub(crate) struct Attached {
    pub file: String,
    pub sha256: String,
    pub format: &'static str,
    pub source_rate: u32,
    pub channels: u16,
    pub frames: usize,
    pub effects: Vec<Effect>,
    /// About the file, each naming it.
    pub notes: Vec<String>,
}

/// Read and check `file` (relative to the project directory, or absolute) and work out how the
/// project refers to it, copying it into `audio/` when asked (as an [Effect]).
pub(crate) fn attach(ctx: &Ctx, file: &str, copy: bool) -> Result<Attached, OpError> {
    if file.trim().is_empty() { return Err(OpError::Usage("file: empty".into())); }
    let src = ctx.dir.join(file);
    let bytes = std::fs::read(&src).map_err(|e| OpError::Io(format!("cannot read {}: {e}", src.display())))?;
    let audio = tapehand_media::decode(&bytes).map_err(|e| OpError::Invalid(format!("{}: {e}", src.display())))?;
    let sha256: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    let mut effects = Vec::new();
    let file = if copy {
        let name = src.file_name().ok_or_else(|| OpError::Usage(format!("{} is not a file path", src.display())))?.to_string_lossy().into_owned();
        let rel = format!("audio/{name}");
        let dest = ctx.dir.join("audio").join(&name);
        match std::fs::read(&dest) {
            Ok(have) if have == bytes => {} // already there
            Ok(_) => return Err(OpError::Invalid(format!("{rel} already exists in the project with different content"))),
            Err(_) => effects.push(Effect::CopyFile { from: src.clone(), to: dest }),
        }
        rel
    } else {
        relative_inside(&ctx.dir, &src).ok_or_else(|| OpError::Invalid(format!(
            "{} is outside the project directory {} (move it in, or pass copy to copy it to audio/)", src.display(), ctx.dir.display())))?
    };
    let notes = audio.notes.iter().map(|n| format!("{file}: {n}")).collect();
    Ok(Attached { file, sha256, format: audio.format, source_rate: audio.sample_rate, channels: audio.channels, frames: audio.frames(), effects, notes })
}

impl Op for AddTrack {
    const NAME: &'static str = "add-track";
    const DESCRIPTION: &'static str = "Add an audio file as a track: WAV (PCM 16/24 or float 32), MP3, FLAC, or AAC-LC (M4A, .aac, or the audio of an MP4 or MOV video); mono or stereo, any rate (resampled to 48 kHz at render). \
        The silence that MP3 and AAC encoders add is taken off when the file states it; notes says when it doesn't. \
        The file is referenced by its path relative to the project directory and its SHA-256 is recorded; a file outside the project directory needs copy=true \
        (copied to audio/<name>). Optional: id (default from the file name), role (voice|music|sfx|other), mono (none|left|right|sum: how a stereo file is read), \
        gain_db, pan (-1..1), start (where on the timeline the file starts, default 0; to trim, loop or place several files on one track use clip).";
    const KIND: Kind = Kind::Write;
    type Args = Args;
    type Report = Report;

    fn run(ctx: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let att = attach(ctx, &a.file, a.copy)?;
        let id = match a.id {
            Some(id) => {
                if !is_valid_id(&id) { return Err(OpError::Usage(format!("id: {id:?} must match [a-z0-9_-]{{1,32}}"))); }
                if p.tracks.iter().any(|t| t.id == id) { return Err(OpError::Invalid(format!("track {id:?} already exists"))); }
                id
            }
            None => default_id(p, Path::new(&a.file)),
        };
        let mut next = p.clone();
        next.tracks.push(Track {
            id: id.clone(),
            file: att.file.clone(),
            sha256: Some(att.sha256.clone()),
            role: a.role.unwrap_or_default(),
            gain_db: a.gain_db.unwrap_or(0.0),
            pan: a.pan.unwrap_or(0.0),
            mono: a.mono.unwrap_or_default(),
            clips: a.start.map(|start| Clip { id: "clip-1".into(), start, file: None, sha256: None, from: 0, to: None, gain_db: 0.0, fade_in_ms: 0.0, fade_out_ms: 0.0, looped: None }).into_iter().collect(),
            ..Track::default()
        });
        let frames = att.frames as u64;
        let report = Report {
            id,
            file: att.file,
            sha256: att.sha256,
            format: att.format.into(),
            source_rate: att.source_rate,
            channels: att.channels,
            frames,
            duration_s: frames as f64 / att.source_rate as f64,
            copied: a.copy,
            notes: att.notes,
        };
        Ok(Done { project: Some(next), report, effects: att.effects })
    }
}
