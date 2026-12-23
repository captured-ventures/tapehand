//! `info`: a project summary.

use tapehand_project::{resolve, Bus, Insert, Master, Mono, Project, Role, Send};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::render::{clip_report, edit_list, place, program_end, ClipReport};
use crate::{Ctx, Done, Kind, Op, OpError};

pub struct Info;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Read the track files for their lengths (default true). False: project data only.
    #[serde(default = "yes")]
    pub files: bool,
}
impl Default for Args {
    fn default() -> Self { Self { files: true } }
}
fn yes() -> bool { true }

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    pub tracks: Vec<TrackInfo>,
    pub buses: Vec<Bus>,
    pub master: Master,
    pub edits: EditsInfo,
    /// Automation entries.
    pub automation: usize,
    /// History entries (undo steps).
    pub history: usize,
    /// The fixed program length, samples (absent: the longest track plus the tail).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub length: Option<u64>,
    /// Render length: the fixed length, or the longest track after edits plus the tail (when the files were read).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_frames: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_duration_s: Option<f64>,
    /// What would stop a render (empty: it can render).
    pub problems: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct TrackInfo {
    pub id: String,
    pub file: String,
    pub role: Role,
    pub mono: Mono,
    pub gain_db: f64,
    pub pan: f64,
    pub mute: bool,
    pub inserts: Vec<Insert>,
    pub sends: Vec<Send>,
    pub duck_by: Vec<String>,
    /// The clips as placed (absent: the track plays its whole file from the start).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<ClipReport>,
    /// Of the file: `pcm16`, `pcm24`, `f32` (WAV), `mp3`, `flac` or `aac` (clips from several files: the first one's).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<u16>,
    /// Length at 48 kHz before edits: the file's, or where the last clip ends.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<u64>,
    /// The file's own length (clips from several files: the first one's).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<f64>,
    /// Length after edits, at 48 kHz.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited_frames: Option<u64>,
    /// The file no longer matches the SHA-256 recorded when it was added
    /// (absent when files weren't read, or no hash was recorded).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_since_added: Option<bool>,
    /// The file couldn't be read or decoded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// What is odd about its files (one may start late, a damaged part was silenced, ...).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct EditsInfo {
    /// Edits as stored.
    pub count: usize,
    /// Cuts after normalization, `[start, end)` source samples.
    pub cuts: Vec<[u64; 2]>,
    pub crossfade_ms: f64,
}

impl Op for Info {
    const NAME: &'static str = "info";
    const DESCRIPTION: &'static str = "Summarize the project: each track (file, role, levels, inserts, sends, ducking, clips as placed with their loops, file format and sample rate, length before and after edits), \
        buses (with their inserts; return: added to the main mix), master settings, the normalized cuts, automation and history counts, the render length, and any problems that would stop a render. \
        files=false skips reading the audio files.";
    const KIND: Kind = Kind::Read;
    type Args = Args;
    type Report = Report;

    fn run(ctx: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let (edits, _) = edit_list(p);
        let end = program_end(p, &edits);
        let mut problems: Vec<String> = match p.validate() {
            Ok(()) => Vec::new(),
            Err(tapehand_project::ProjectError::Invalid(v)) => v,
            Err(e) => vec![e.to_string()],
        };
        problems.extend(crate::builtins::check(p));
        let mut tracks = Vec::new();
        let mut longest: Option<u64> = Some(0);
        for t in &p.tracks {
            let mut ti = TrackInfo {
                id: t.id.clone(), file: t.file.clone(), role: t.role, mono: t.mono, gain_db: t.gain_db, pan: t.pan, mute: t.mute,
                inserts: t.inserts.clone(), sends: t.sends.clone(), duck_by: t.duck_by.clone(), clips: Vec::new(),
                format: None, source_rate: None, channels: None, frames: None, duration_s: None, edited_frames: None, changed_since_added: None, error: None, notes: Vec::new(),
            };
            if a.files {
                let mut lengths: Vec<(&str, u64)> = Vec::new(); // file, frames at 48 kHz
                for f in t.files() {
                    let path = resolve(&ctx.dir, f);
                    let w = match tapehand_media::decode_file(&path) {
                        Ok(w) => w,
                        Err(e) => { ti.error = Some(format!("{}: {e}", path.display())); break; }
                    };
                    if t.recorded_hashes(f).next().is_some() {
                        let hash = match crate::render::sha256_file(&path) {
                            Ok(h) => h,
                            Err(e) => { ti.error = Some(format!("{}: {e}", path.display())); break; }
                        };
                        for h in t.recorded_hashes(f) { ti.changed_since_added = Some(ti.changed_since_added == Some(true) || *h != hash); }
                    }
                    if lengths.is_empty() {
                        ti.format = Some(w.format.into());
                        ti.source_rate = Some(w.sample_rate);
                        ti.duration_s = Some(w.frames() as f64 / w.sample_rate as f64);
                    }
                    ti.channels = ti.channels.max(Some(w.channels));
                    ti.notes.extend(w.notes.iter().map(|n| format!("{f}: {n}")));
                    lengths.push((f, tapehand_wavio::resampled_len(w.frames(), w.sample_rate, tapehand_wavio::SAMPLE_RATE) as u64));
                }
                if ti.error.is_none() {
                    let mut frames = if t.clips.is_empty() { lengths[0].1 } else { 0 };
                    for c in &t.clips {
                        let f = c.file.as_deref().unwrap_or(&t.file);
                        let n = lengths.iter().find(|(x, _)| *x == f).map_or(0, |(_, n)| *n);
                        match place(c, n, end) {
                            Ok(pl) => {
                                frames = frames.max(pl.end());
                                ti.clips.push(clip_report(&c.id, f, &pl, n).0);
                            }
                            Err(m) => { problems.push(format!("track {:?}: clip {:?}: {m}", t.id, c.id)); longest = None; }
                        }
                    }
                    let e = edits.output_len(frames);
                    ti.frames = Some(frames);
                    ti.edited_frames = Some(e);
                    longest = longest.map(|l| l.max(e));
                }
                if let Some(e) = &ti.error {
                    problems.push(format!("track {:?}: {e}", t.id));
                    longest = None;
                }
            }
            tracks.push(ti);
        }
        let output_frames = if a.files && !p.tracks.is_empty() {
            longest.map(|l| p.timeline.length.unwrap_or(l + tapehand_timeline::ms_to_samples(p.master.tail_ms) as u64))
        } else {
            None
        };
        let report = Report {
            tracks,
            buses: p.buses.clone(),
            master: p.master.clone(),
            edits: EditsInfo { count: p.timeline.edits.len(), cuts: edits.cuts().iter().map(|c| [c.start, c.end]).collect(), crossfade_ms: p.timeline.crossfade_ms },
            automation: p.timeline.automation.len(),
            history: p.history.len(),
            length: p.timeline.length,
            output_frames,
            output_duration_s: output_frames.map(|f| f as f64 / 48_000.0),
            problems,
        };
        Ok(Done::read(report))
    }
}
