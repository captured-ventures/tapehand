//! The render: project -> tracks (resampled to 48 kHz, clips placed, edited) -> offline engine (mono modes,
//! inserts, sends, buses and effect returns, ducking, master gain / mute / limiter / tail;
//! automation scheduled, latency compensated) -> WAV. The `render` op ([crate::ops::render]) calls [render]; `analyze`
//! and `detect` use [load] (the edited sources) and [mix] (the master in memory).
//!
//! Defaults keep the Stage 3 render bit-identical: nothing is sent to the engine for a setting at
//! its default, and track routing for the ducker is only touched when some track has `duck_by`.
//!
//! # Clips and program length
//!
//! A track with `clips` is laid out first (`tapehand_timeline::clips`: placed, trimmed, looped,
//! faded and summed on the pre-edit timeline), then edited like any other track. With
//! `timeline.length` the program is exactly that long: longer tracks are cut off there (noted),
//! and a shorter mix runs on so effects ring out into silence (`master.tail_ms` then has nothing
//! to add).
//!
//! # Loudness targets: two passes (spec §6.4)
//!
//! With `master.loudness` set (main mix only), the render runs:
//! 1. **Measure:** the mix with the master as set but **without** the limiter; its integrated
//!    loudness `I1` (BS.1770 / R128, the engine's meter).
//! 2. **Apply:** a static gain `G = target − I1` (clamped to ±[MAX_LOUDNESS_GAIN_DB]) on the master
//!    fader, on top of `master.gain_db` and of every `mix/main/gain` automation value (so the
//!    gain survives master automation), and the true-peak limiter at the ceiling
//!    `min(loudness.true_peak_dbtp, limiter.ceiling_dbtp)` limited to the limiter's −6..=−1 dBTP.
//!    Measure again: `I2`.
//! 3. **Correct (only when needed):** if `|target − I2| > ` [CORRECTION_LU] (the limiter took
//!    loudness off peaky material, or pass 1 hit the soft clip), one more render with
//!    `G += target − I2`. This is the final render either way.
//!
//! The report gives the target, `I1`, the gain, the achieved loudness and true-peak **of the
//! file as written** (after quantization), and pass / fail: ±[LOUDNESS_TOLERANCE_LU] LU and
//! true-peak ≤ the requested `true_peak_dbtp`. A requested ceiling above −1 dBTP is limited at
//! −1 (stricter); one below −6 can't be reached by the limiter (reported as a fail). A mix with
//! nothing above the −70 LUFS gate is rendered normally, reported `applied: false`. Every pass is
//! deterministic, so the result is too. A `range` render (a preview) uses the full program's
//! gain and reports the full program's loudness.

use std::collections::{BTreeSet, HashMap};
use std::io::{self, BufWriter, Read, Write};
use std::path::Path;
use std::sync::Arc;

use tapehand_analysis::Signal;
use tapehand_engine::tapehand_core::db_to_gain;
use tapehand_engine::offline::{BufferSource, PreMaster, Rendered, Renderer};
use tapehand_engine::{BusId, ChannelId, Command, InputMode, SendTap};
use tapehand_project::{resolve, Clip, Mono, Project, Tap, Track, MAX_CLIP_END};
use tapehand_timeline::clips::{Loop, Placed};
use tapehand_timeline::{ms_to_samples, Cut, EditList};
use tapehand_media::MediaError;
use tapehand_wavio::{SampleFormat, WavSpec};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::plugins::{On, PluginUse, Ring, Session};
use crate::{Ctx, OpError};

const SECOND: f64 = tapehand_wavio::SAMPLE_RATE as f64;

/// Pass/fail tolerance of a loudness target, LU (spec §6.4).
pub const LOUDNESS_TOLERANCE_LU: f64 = 0.5;
/// A third (correction) render runs when the second is further than this from the target, LU.
pub const CORRECTION_LU: f64 = 0.1;
/// The loudness gain is clamped to ± this, dB.
pub const MAX_LOUDNESS_GAIN_DB: f64 = 40.0;

/// Output sample format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// IEEE float 32-bit: the engine output as is.
    #[default]
    F32,
    /// PCM 24-bit (rounded, no dither).
    Pcm24,
    /// PCM 16-bit (rounded, no dither).
    Pcm16,
}

impl From<Format> for SampleFormat {
    fn from(f: Format) -> Self {
        match f {
            Format::F32 => SampleFormat::F32,
            Format::Pcm24 => SampleFormat::Pcm24,
            Format::Pcm16 => SampleFormat::Pcm16,
        }
    }
}

/// What a render reports (`tapeh render --json`).
#[derive(Debug, Serialize, JsonSchema)]
pub struct RenderReport {
    /// The output path written: as given if absolute, else joined to the project directory.
    pub output: String,
    /// True when nothing was written (`--dry-run`): the rest describes what would be.
    pub dry_run: bool,
    /// Frames written (the range's length for a range render).
    pub frames: u64,
    pub sample_rate: u32,
    pub channels: u16,
    /// `f32`, `pcm24` or `pcm16`.
    pub format: &'static str,
    /// SHA-256 of the whole output file, lowercase hex.
    pub sha256: String,
    /// Sample peak of each output channel [L, R] in dBFS, as written to the file; null for a
    /// channel that is digital silence.
    pub peak_dbfs: [Option<f64>; 2],
    /// Samples (L and R counted separately) the master soft clip shaped (whole program).
    pub clipped_samples: u64,
    /// Per track, in project order.
    pub tracks: Vec<TrackReport>,
    /// The timeline edits as applied (normalized).
    pub edits: EditsReport,
    /// Automation entries scheduled.
    pub automation: usize,
    /// Latency compensated (frames trimmed from the head: inserts plus the master limiter).
    pub latency_frames: usize,
    /// The mix rendered: `main`, or a bus id (`--bus`).
    pub mix: String,
    /// Frames rendered after the longest track (`master.tail_ms`, or what the fixed program length adds).
    pub tail_frames: usize,
    /// The master limiter's ceiling (dBTP) when it was on (in the final pass).
    pub limiter_ceiling_dbtp: Option<f64>,
    /// The ducker key tracks and the tracks they duck (empty when nothing ducks).
    pub ducking: DuckingReport,
    /// The loudness target and what the two-pass normalization achieved.
    pub loudness: Option<LoudnessReport>,
    /// The output range written, `[start, end)` output samples (a preview); null: everything.
    pub range: Option<[u64; 2]>,
    /// Frames of the whole program (equal to `frames` without a range).
    pub program_frames: u64,
    /// The plugins it went through.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<PluginUse>,
    /// Things to know about this render (settings stored but not heard in it).
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct TrackReport {
    pub id: String,
    /// The file's own sample rate (resampled to 48 kHz on load when different). Clips from several files: the first one's.
    pub source_rate: u32,
    /// Frames in the file, at its own rate (several files: the first one's).
    pub source_frames: u64,
    /// The clips as placed (empty: the track plays its whole file from the start).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<ClipReport>,
    /// Frames at 48 kHz after resampling, placing clips and edits: what the engine plays.
    pub frames: u64,
    /// Insert ids, in chain order.
    pub inserts: Vec<String>,
    /// The file's SHA-256 differs from the one recorded when the track was added.
    pub changed_since_added: bool,
}

/// A clip as placed.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct ClipReport {
    pub id: String,
    pub file: String,
    /// `[start, end)` on the pre-edit timeline (the time cuts are written in), samples at 48 kHz.
    pub start: u64,
    pub end: u64,
    pub start_s: f64,
    pub end_s: f64,
    /// Length of the file at 48 kHz.
    pub file_frames: u64,
    #[serde(rename = "loop", skip_serializing_if = "Option::is_none")]
    pub looped: Option<LoopReport>,
}

/// How a looped clip repeats.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct LoopReport {
    /// The repeated region, `[start, end)` in the file at 48 kHz.
    pub start: u64,
    pub end: u64,
    /// Samples per repeat (`end - start`).
    pub period: u64,
    /// Seams inside the clip.
    pub seams: u64,
    /// Crossfade used at each seam, samples (0: hard seams, there is no audio around the region to fade with).
    pub crossfade_samples: u64,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EditsReport {
    /// Cuts after normalization (sorted; overlapping or touching cuts merged), `[start, end)` in
    /// source samples.
    pub cuts: Vec<[u64; 2]>,
    /// Crossfade at each join, in samples (the full length; each join may use less, see
    /// `tapehand-timeline`).
    pub crossfade_samples: usize,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub struct DuckingReport {
    /// Voice tracks keying the ducker.
    pub keys: Vec<String>,
    /// Tracks ducked under them.
    pub ducked: Vec<String>,
}

/// Two-pass loudness normalization (see the module docs).
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct LoudnessReport {
    /// Integrated loudness target, LUFS.
    pub target_lufs: f64,
    /// Requested true-peak ceiling, dBTP.
    pub true_peak_dbtp: f64,
    /// The gain was applied (false: a bus render, or nothing above the −70 LUFS gate).
    pub applied: bool,
    /// Integrated loudness of the first (measuring) pass, LUFS.
    pub measured_lufs: Option<f64>,
    /// Static master gain added, dB (on top of master.gain_db and mix/main/gain automation).
    pub gain_db: f64,
    /// The limiter ceiling used, dBTP.
    pub limiter_ceiling_dbtp: Option<f64>,
    /// Integrated loudness of the output as written (whole program), LUFS.
    pub achieved_lufs: Option<f64>,
    /// True-peak of the output as written (whole program), dBTP.
    pub achieved_true_peak_dbtp: Option<f64>,
    /// Pass tolerance, ± LU.
    pub tolerance_lu: f64,
    /// achieved_lufs within ± tolerance_lu of target_lufs.
    pub lufs_ok: bool,
    /// achieved_true_peak_dbtp ≤ true_peak_dbtp.
    pub true_peak_ok: bool,
    /// Both.
    pub pass: bool,
    /// Renders done: 1 (not applied, single render), 2 (measure + apply; or nothing to measure and a second render with the project's limiter on), 3 (with a correction).
    pub renders: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl LoudnessReport {
    /// Fill in the achieved values and pass / fail from already-rounded measurements (when applied).
    pub(crate) fn finish_with(&mut self, achieved_lufs: Option<f64>, achieved_true_peak_dbtp: Option<f64>) {
        if !self.applied { return; }
        self.achieved_lufs = achieved_lufs;
        self.achieved_true_peak_dbtp = achieved_true_peak_dbtp;
        self.lufs_ok = self.achieved_lufs.is_some_and(|a| (a - self.target_lufs).abs() <= LOUDNESS_TOLERANCE_LU);
        // digital silence has no true peak: under any ceiling
        self.true_peak_ok = self.achieved_true_peak_dbtp.is_none_or(|t| t <= self.true_peak_dbtp);
        self.pass = self.lufs_ok && self.true_peak_ok;
    }

    /// Fill in the achieved values and pass / fail from the final output (when applied), reusing
    /// an already-computed unrounded integrated LUFS reading when the samples were not quantized.
    pub(crate) fn finish_with_raw_lufs(&mut self, s: Signal, raw_lufs: Option<Option<f64>>) {
        if !self.applied { return; }
        let lufs = raw_lufs.unwrap_or_else(|| tapehand_analysis::integrated_lufs(s)).map(|v| tapehand_analysis::round(v, 3));
        let tp = tapehand_analysis::amp_db(tapehand_analysis::true_peak(s) as f64).map(|v| tapehand_analysis::round(v, 3));
        self.finish_with(lufs, tp);
    }
}

pub(crate) fn wav_err(what: &str, path: &Path, e: impl Into<MediaError>) -> OpError {
    let e = e.into();
    let m = format!("{what} {}: {e}", path.display());
    if matches!(&e, MediaError::Wav(w) if w.is_io()) { OpError::Io(m) } else { OpError::Invalid(m) }
}

/// Stream-hash a file in 64 KiB chunks without loading it into memory.
pub(crate) fn sha256_file(path: &Path) -> io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 { break; }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// A writer that feeds every byte to SHA-256 and optionally forwards to an inner writer.
struct HashingWriter<W> {
    hasher: Sha256,
    inner: Option<W>,
}

impl<W: Write> HashingWriter<W> {
    fn new(inner: Option<W>) -> Self { Self { hasher: Sha256::new(), inner } }
    fn finish(mut self) -> io::Result<String> {
        if let Some(w) = &mut self.inner { w.flush()?; }
        Ok(self.hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.hasher.update(buf);
        if let Some(w) = &mut self.inner { w.write_all(buf)?; }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        if let Some(w) = &mut self.inner { w.flush()?; }
        Ok(())
    }
}

/// A track as the engine plays it: 48 kHz, edited (output time). `r` is None for a mono file.
/// Shared via `Arc<[f32]>` so loudness passes and detection reuse buffers with zero copies.
#[derive(Clone)]
pub(crate) struct Source {
    pub l: Arc<[f32]>,
    pub r: Option<Arc<[f32]>>,
}

impl Source {
    pub fn empty() -> Self { Self { l: Arc::from([]), r: None } }
    pub fn from_vecs(l: Vec<f32>, r: Option<Vec<f32>>) -> Self { Self { l: Arc::from(l), r: r.map(Arc::from) } }
    pub fn signal(&self) -> Signal<'_> {
        match &self.r {
            None => Signal::mono(&self.l),
            Some(r) => Signal::stereo(&self.l, r),
        }
    }
    fn buffer(&self) -> Result<BufferSource, tapehand_engine::offline::RenderError> {
        BufferSource::from_planes(Arc::clone(&self.l), self.r.as_ref().map(Arc::clone))
    }
    pub fn frames(&self) -> usize { self.l.len() }
}

/// The project's tracks loaded, resampled and edited, in project order. Immutable and shared
/// across `analyze`, `mix_loaded`, `buses`, `ducking` and `detect` without re-reading disk.
pub(crate) struct Loaded {
    pub sources: Vec<Source>,
    pub tracks: Vec<TrackReport>,
    /// Notes per track (same length as `project.tracks`; empty for tracks not loaded).
    pub track_notes: Vec<Vec<String>>,
    pub edits: EditList,
    pub crossfade: usize,
    /// Frames to render after the longest loaded track.
    pub tail: usize,
}

impl Loaded {
    pub fn all_notes(&self) -> Vec<String> { self.track_notes.iter().flatten().cloned().collect() }
    pub fn notes_for(&self, indices: &[usize]) -> Vec<String> {
        indices.iter().flat_map(|&i| self.track_notes[i].iter().cloned()).collect()
    }
}

/// Where the program ends on the pre-edit timeline, when its length is fixed.
pub(crate) fn program_end(project: &Project, edits: &EditList) -> Option<u64> {
    project.timeline.length.filter(|n| *n > 0).map(|n| edits.out_to_src(n - 1).saturating_add(1))
}

/// Resolve a clip against its file's length (at 48 kHz): defaults filled in, a loop without a
/// length run to `program_end`, everything checked.
pub(crate) fn place(c: &Clip, file_len: u64, program_end: Option<u64>) -> Result<Placed, String> {
    let to = c.to.unwrap_or(file_len);
    let looped = match &c.looped {
        None => None,
        Some(l) => {
            let length = match (l.length, program_end) {
                (Some(n), _) => n,
                (None, Some(e)) if e > c.start => e - c.start,
                (None, Some(e)) => return Err(format!("starts at {} but the program ends at {e}: nothing to loop to", c.start)),
                (None, None) => return Err("the loop needs a length (or a program length to run to)".into()),
            };
            Some(Loop { start: l.start.unwrap_or(c.from), end: l.end.unwrap_or(to), length, crossfade: ms_to_samples(l.crossfade_ms) as u64 })
        }
    };
    let p = Placed {
        start: c.start,
        from: c.from,
        to,
        looped,
        gain: if c.gain_db == 0.0 { 1.0 } else { 10f64.powf(c.gain_db / 20.0) },
        fade_in: ms_to_samples(c.fade_in_ms) as u64,
        fade_out: ms_to_samples(c.fade_out_ms) as u64,
    };
    if let Some(m) = p.problem(file_len) { return Err(m); }
    if p.end() > MAX_CLIP_END { return Err(format!("ends at {}, past the 6 h limit for clips ({MAX_CLIP_END} samples)", p.end())); }
    Ok(p)
}

/// The report of a placed clip, and a note when its seams are hard although a crossfade was asked for.
pub(crate) fn clip_report(id: &str, file: &str, p: &Placed, file_len: u64) -> (ClipReport, Option<String>) {
    let looped = p.looped.as_ref().zip(p.seams(file_len)).map(|(l, s)| LoopReport { start: l.start, end: l.end, period: s.period, seams: s.count, crossfade_samples: s.before + s.after });
    let note = match (&p.looped, &looped) {
        (Some(l), Some(r)) if r.seams > 0 && l.crossfade > 0 && r.crossfade_samples == 0 => Some(format!(
            "clip {id:?}: the loop covers the whole file, so there is no audio around it to crossfade with and its {} seam{} hard (fine for a file made to loop; \
             otherwise start the loop a little into the file or end it a little before the file does)",
            r.seams, if r.seams == 1 { " is" } else { "s are" })),
        _ => None,
    };
    let s = tapehand_analysis::seconds;
    (ClipReport { id: id.into(), file: file.into(), start: p.start, end: p.end(), start_s: s(p.start), end_s: s(p.end()), file_frames: file_len, looped }, note)
}

/// The project's edit list and crossfade.
pub(crate) fn edit_list(project: &Project) -> (EditList, usize) {
    let tl = &project.timeline;
    (EditList::new(&tl.edits.iter().map(|e| Cut::new(e.start, e.end)).collect::<Vec<_>>()), tapehand_timeline::ms_to_samples(tl.crossfade_ms))
}

/// An audio file at 48 kHz, as one plane per channel.
pub(crate) struct Decoded {
    source_rate: u32,
    source_frames: u64,
    /// One or two channels at 48 kHz.
    pub planes: Vec<Vec<f32>>,
    /// What is odd about the file.
    pub notes: Vec<String>,
    sha256: Option<String>,
}

/// Read and resample one file. `hash`: also its SHA-256.
pub(crate) fn decode(dir: &Path, what: &str, file: &str, hash: bool) -> Result<Decoded, OpError> {
    let path = resolve(dir, file);
    let sha256 = if hash {
        Some(sha256_file(&path).map_err(|e| OpError::Io(format!("{what} {}: {e}", path.display())))?)
    } else {
        None
    };
    let raw = tapehand_media::decode_file(&path).map_err(|e| wav_err(what, &path, e))?;
    let (source_rate, source_frames) = (raw.sample_rate, raw.frames() as u64);
    // Any other rate is resampled directly into planar 48 kHz channels (48 kHz passes through untouched).
    let planes = tapehand_wavio::resample_to_planar(raw.samples, raw.channels, source_rate, tapehand_wavio::SAMPLE_RATE)
        .map_err(|e| wav_err(what, &path, e))?;
    Ok(Decoded { source_rate, source_frames, planes, notes: raw.notes, sha256 })
}

/// Read, resample, lay out (clips) and edit one track. Adds what is worth knowing to `notes`.
fn load_track(dir: &Path, project: &Project, edits: &EditList, crossfade: usize, t: &Track, notes: &mut Vec<String>) -> Result<(Source, TrackReport), OpError> {
    let what = format!("track {:?}:", t.id);
    let mut changed: Vec<&str> = Vec::new();
    let mut clips = Vec::new();
    let mut files: HashMap<&str, Decoded> = HashMap::new();
    for f in t.files() {
        let d = decode(dir, &what, f, t.recorded_hashes(f).next().is_some())?;
        if t.recorded_hashes(f).any(|h| Some(h) != d.sha256.as_ref()) { changed.push(f); }
        notes.extend(d.notes.iter().map(|n| format!("track {:?}: {f}: {n}", t.id)));
        files.insert(f, d);
    }
    let first = &files[t.files()[0]];
    let (source_rate, source_frames) = (first.source_rate, first.source_frames);
    let mut planes = if t.clips.is_empty() {
        files.remove(t.file.as_str()).expect("the track's file was read").planes
    } else {
        let width = files.values().map(|d| d.planes.len()).max().unwrap_or(1);
        let end = program_end(project, edits);
        // Resolve every clip first so we can pre-size the track buffers once and stream-mix directly.
        let mut resolved = Vec::with_capacity(t.clips.len());
        let mut max_end = 0usize;
        for c in &t.clips {
            let file = c.file.as_deref().unwrap_or(&t.file);
            let n = files[file].planes[0].len() as u64;
            let placed = place(c, n, end).map_err(|m| OpError::Invalid(format!("{what} clip {:?}: {m}", c.id)))?;
            max_end = max_end.max(placed.end() as usize);
            resolved.push((c, file, n, placed));
        }
        let mut out: Vec<Vec<f32>> = (0..width).map(|_| vec![0.0f32; max_end]).collect();
        for (c, file, n, placed) in resolved {
            let d = &files[file];
            let x: Vec<&[f32]> = d.planes.iter().map(Vec::as_slice).collect();
            placed.mix_into(&x, &mut out);
            let (rep, note) = clip_report(&c.id, file, &placed, n);
            clips.push(rep);
            notes.extend(note.map(|m| format!("track {:?}, {m}", t.id)));
        }
        out
    };
    drop(files);
    // Edits come first, on the 48 kHz source, before any DSP (spec §6.2).
    if !edits.is_empty() {
        for p in &mut planes { edits.apply_in_place(p, crossfade); }
    }
    if let Some(n) = project.timeline.length.map(|n| n as usize) {
        let over = planes[0].len().saturating_sub(n);
        if over > 0 {
            notes.push(format!("track {:?} runs {:.2} s past the program length and is cut off there", t.id, tapehand_analysis::seconds(over as u64)));
            for p in &mut planes { p.truncate(n); }
        }
    }
    let r = (planes.len() > 1).then(|| planes.pop()).flatten();
    let l = planes.pop().unwrap_or_default();
    if !changed.is_empty() { notes.push(format!("track {:?}: {} changed since it was added (sha256 differs)", t.id, changed.join(", "))); }
    let src = Source::from_vecs(l, r);
    let report = TrackReport {
        id: t.id.clone(),
        source_rate,
        source_frames,
        clips,
        frames: src.frames() as u64,
        inserts: t.inserts.iter().map(|i| i.id.clone()).collect(),
        changed_since_added: !changed.is_empty(),
    };
    Ok((src, report))
}

/// Load the tracks `want` selects (all: `|_| true`), resampled and edited. Sources of tracks not
/// selected are empty.
pub(crate) fn load(ctx: &Ctx, project: &Project, want: impl Fn(&Track) -> bool) -> Result<Loaded, OpError> {
    let (edits, crossfade) = edit_list(project);
    let mut loaded = Loaded {
        sources: Vec::with_capacity(project.tracks.len()),
        tracks: Vec::new(),
        track_notes: Vec::with_capacity(project.tracks.len()),
        edits,
        crossfade,
        tail: 0,
    };
    for t in &project.tracks {
        if !want(t) {
            loaded.sources.push(Source::empty());
            loaded.track_notes.push(Vec::new());
            continue;
        }
        let mut tnotes = Vec::new();
        let (src, rep) = load_track(&ctx.dir, project, &loaded.edits, crossfade, t, &mut tnotes)?;
        loaded.sources.push(src);
        loaded.tracks.push(rep);
        loaded.track_notes.push(tnotes);
    }
    loaded.tail = match project.timeline.length {
        Some(n) => (n as usize).saturating_sub(loaded.sources.iter().map(Source::frames).max().unwrap_or(0)),
        None => ms_to_samples(project.master.tail_ms),
    };
    Ok(loaded)
}

/// A compiled STREAM master automation command (unscaled by loudness gain offset), replayable on
/// a captured [PreMaster] stem.
#[derive(Clone, Copy)]
pub(crate) enum MasterCmd {
    Gain(f32),
    Mute(bool),
    Glide { target: f32, frames: u32 },
}

pub(crate) fn scale_master_cmds(cmds: &[(usize, MasterCmd)], gain_offset_db: f64) -> Vec<(usize, Command)> {
    let k = (gain_offset_db != 0.0).then(|| db_to_gain(gain_offset_db as f32));
    cmds.iter()
        .map(|&(at, c)| {
            let cmd = match c {
                MasterCmd::Gain(g) => Command::MasterGain(match k { Some(k) => g * k, None => g }),
                MasterCmd::Mute(m) => Command::MasterMute(m),
                MasterCmd::Glide { target, frames } => Command::BusGlide {
                    bus: BusId::STREAM,
                    target: match k { Some(k) => target * k, None => target },
                    frames,
                },
            };
            (at, cmd)
        })
        .collect()
}

/// One engine pass's extra outputs.
pub(crate) struct Pass {
    pub out: Rendered,
    clipped: u64,
    latency: usize,
    ducking: DuckingReport,
}

/// Configure an offline [Renderer] for `project`, skipping sample reads and built-in insert DSP
/// on statically muted non-plugin tracks while preserving render length and latency compensation.
fn build_renderer(
    project: &Project,
    loaded: &Loaded,
    plugins: &Session,
    out_bus: Option<usize>,
    gain_offset_db: f64,
    limiter: Option<f64>,
) -> Result<(Renderer, DuckingReport, Vec<(usize, MasterCmd)>), OpError> {
    let mut r = Renderer::new();
    let engine_err = |id: &str, e: tapehand_engine::offline::RenderError| OpError::Invalid(format!("track {id:?}: {e}"));
    // Tracks referenced by any automation entry cannot have their DSP skipped even if initially muted.
    let auto_tracks: BTreeSet<String> = project
        .timeline
        .automation
        .iter()
        .filter_map(|a| tapehand_addr::Address::parse_public(&a.target).ok())
        .filter_map(|addr| match addr.ch {
            Some(tapehand_addr::ChRef::Track(id)) => Some(id),
            _ => None,
        })
        .collect();
    let mut ids: HashMap<String, ChannelId> = HashMap::new();
    for (t, src) in project.tracks.iter().zip(&loaded.sources) {
        let skip_dsp = t.mute
            && !auto_tracks.contains(&t.id)
            && !t.inserts.iter().any(|i| !i.bypass && i.kind.is_plugin());
        let buf = if skip_dsp {
            BufferSource::silent(src.frames())
        } else {
            src.buffer().map_err(|e| OpError::Invalid(format!("track {:?}: {}: {e}", t.id, t.file)))?
        };
        let ch = r.add_track(buf).map_err(|e| engine_err(&t.id, e))?;
        let setup = r.set_gain_db(ch, t.gain_db as f32).and_then(|_| r.set_pan(ch, t.pan as f32)).and_then(|_| r.set_mute(ch, t.mute));
        setup.map_err(|e| engine_err(&t.id, e))?;
        if let Some(m) = input_mode(t.mono) { r.apply(Command::SetInputMode(ch, m)).map_err(|e| engine_err(&t.id, e))?; }
        if skip_dsp {
            let lat: usize = t.inserts.iter().map(|ins| crate::builtins::fixed_latency(ins.kind)).sum();
            if lat > 0 { r.min_track_latency(lat).map_err(|e| engine_err(&t.id, e))?; }
        } else {
            for (i, ins) in t.inserts.iter().enumerate() {
                r.apply(Command::InsertEffect(ch, i, plugins.make(On::Track(&t.id), ins)?.0)).map_err(|e| engine_err(&t.id, e))?;
                if ins.bypass { r.apply(Command::SetEffectBypass(ch, i, true)).map_err(|e| engine_err(&t.id, e))?; }
            }
        }
        ids.insert(t.id.clone(), ch);
    }

    // Buses: project bus i is engine bus i + 1 (the main mix is bus 0).
    for (i, b) in project.buses.iter().enumerate() {
        let id = BusId(i as u8 + 1);
        let mut cmds = vec![Command::SetBusActive(id, true), Command::SetBusGain(id, db_to_gain(b.gain_db as f32)), Command::SetBusMute(id, b.mute)];
        for (j, ins) in b.inserts.iter().enumerate() {
            cmds.push(Command::InsertBusEffect(id, j, plugins.make(On::Bus(&b.id), ins)?.0));
            if ins.bypass { cmds.push(Command::SetBusEffectBypass(id, j, true)); }
        }
        // A return is part of the main mix: what ducked tracks send to it is ducked as they are.
        if b.returns { cmds.extend([Command::SetBusReturn(id, true), Command::SetBusDucked(id, true)]); }
        for cmd in cmds {
            r.apply(cmd).map_err(|e| OpError::Invalid(format!("bus {:?}: {e}", b.id)))?;
        }
    }
    // Every track gets an explicit send to every bus: the engine's default send is 0 dB
    // post-fader (the live MONITOR mix hears everything), a project bus hears only its sends.
    for t in &project.tracks {
        for (bi, b) in project.buses.iter().enumerate() {
            let bus = BusId(bi as u8 + 1);
            let cmd = match t.sends.iter().find(|s| s.bus == b.id) {
                Some(s) => {
                    let tap = match s.tap { Tap::Input => SendTap::Input, Tap::Pre => SendTap::PreFader, Tap::Post => SendTap::PostFader };
                    Command::SetSend { ch: ids[&t.id], bus, gain: db_to_gain(s.level_db as f32), mute: false, tap }
                }
                None => Command::SetSend { ch: ids[&t.id], bus, gain: 0.0, mute: true, tap: SendTap::PostFader },
            };
            r.apply(cmd).map_err(|e| engine_err(&t.id, e))?;
        }
    }
    if let Some(bi) = out_bus {
        r.set_output_bus(BusId(bi as u8 + 1)).map_err(|e| OpError::Invalid(format!("bus: {e}")))?;
    }

    // Ducking: the key is every track some track is ducked by; ducked tracks stay on the bed;
    // every other track leaves it (so it isn't ducked).
    let mut ducking = DuckingReport::default();
    let keys: BTreeSet<&str> = project.tracks.iter().flat_map(|t| t.duck_by.iter().map(String::as_str)).collect();
    if !keys.is_empty() {
        for t in &project.tracks {
            let ch = ids[&t.id];
            if keys.contains(t.id.as_str()) {
                r.apply(Command::SetMic(ch, true)).map_err(|e| engine_err(&t.id, e))?;
                ducking.keys.push(t.id.clone());
            } else if t.duck_by.is_empty() {
                r.apply(Command::SetDuck(ch, false)).map_err(|e| engine_err(&t.id, e))?;
            } else {
                ducking.ducked.push(t.id.clone());
            }
        }
    }
    crate::builtins::set_all(r.ducker_params(), &project.master.ducker);

    // Master. The loudness gain multiplies the master fader and every master gain automation
    // value (absent when 0, so renders without a loudness target stay bit-identical).
    let m = &project.master;
    let k = (gain_offset_db != 0.0).then(|| db_to_gain(gain_offset_db as f32));
    if m.gain_db != 0.0 || k.is_some() {
        let g = db_to_gain(m.gain_db as f32) * k.unwrap_or(1.0);
        r.apply(Command::MasterGain(g)).map_err(|e| OpError::Invalid(format!("master: {e}")))?;
    }
    if m.mute { r.apply(Command::MasterMute(true)).map_err(|e| OpError::Invalid(format!("master: {e}")))?; }
    if let Some(c) = limiter { r.enable_limiter(c as f32).map_err(|e| OpError::Invalid(format!("master limiter: {e}")))?; }
    r.set_tail(loaded.tail).map_err(|e| OpError::Invalid(format!("master tail: {e}")))?;

    // Automation: every problem at once, like project validation.
    let mut bad = Vec::new();
    let mut master_cmds = Vec::new();
    for (i, a) in project.timeline.automation.iter().enumerate() {
        match crate::automation::compile(a, &ids) {
            Ok((at, _)) if at >= r.frames() => bad.push(format!(
                "timeline.automation[{i}].at: {at} is past the end of the render ({} frames after edits)", r.frames()
            )),
            Ok((at, cmd)) => {
                match &cmd {
                    Command::MasterGain(g) => master_cmds.push((at, MasterCmd::Gain(*g))),
                    Command::MasterMute(m) => master_cmds.push((at, MasterCmd::Mute(*m))),
                    Command::BusGlide { bus, target, frames } if *bus == BusId::STREAM => {
                        master_cmds.push((at, MasterCmd::Glide { target: *target, frames: *frames }));
                    }
                    _ => {}
                }
                let cmd = match (k, cmd) {
                    (Some(k), Command::MasterGain(g)) => Command::MasterGain(g * k),
                    (Some(k), Command::BusGlide { bus, target, frames }) if bus == BusId::STREAM => Command::BusGlide { bus, target: target * k, frames },
                    (_, c) => c,
                };
                if let Err(e) = r.schedule(at, cmd) { bad.push(format!("timeline.automation[{i}]: {e}")); }
            }
            Err(e) => bad.push(format!("timeline.automation[{i}]: {e}")),
        }
    }
    if !bad.is_empty() { return Err(OpError::Invalid(format!("invalid project: {}", bad.join("; ")))); }
    Ok((r, ducking, master_cmds))
}

/// Render the project once: `gain_offset_db` on the master (static and automation), the
/// limiter at `limiter` dBTP when given.
pub(crate) fn pass(project: &Project, loaded: &Loaded, plugins: &Session, out_bus: Option<usize>, gain_offset_db: f64, limiter: Option<f64>) -> Result<Pass, OpError> {
    let (mut r, ducking, _) = build_renderer(project, loaded, plugins, out_bus, gain_offset_db, limiter)?;
    let out = r.render();
    plugins.check()?;
    Ok(Pass { out, clipped: r.clipped_samples(), latency: r.latency(), ducking })
}

/// Render the main mix both without return buses (`dry`) and with them (`wet`) in a single pass.
pub(crate) fn pass_dry_and_wet(project: &Project, loaded: &Loaded, plugins: &Session) -> Result<(Rendered, Rendered), OpError> {
    let (mut r, _, _) = build_renderer(project, loaded, plugins, None, 0.0, None)?;
    let pair = r.render_dry_and_wet();
    plugins.check()?;
    Ok(pair)
}

/// Capture every project bus's output in a single engine pass.
pub(crate) fn pass_buses(project: &Project, loaded: &Loaded, plugins: &Session) -> Result<Vec<Rendered>, OpError> {
    let bus_ids: Vec<BusId> = (0..project.buses.len()).map(|i| BusId(i as u8 + 1)).collect();
    if bus_ids.is_empty() { return Ok(Vec::new()); }
    let (mut r, _, _) = build_renderer(project, loaded, plugins, None, 0.0, None)?;
    let (_, outs) = r.render_with_captures(false, 0, &bus_ids, |_, _| {});
    plugins.check()?;
    Ok(outs)
}

pub(crate) fn input_mode(m: Mono) -> Option<InputMode> {
    match m {
        Mono::None => None,
        Mono::Left => Some(InputMode::Left),
        Mono::Right => Some(InputMode::Right),
        Mono::Sum => Some(InputMode::MonoSum),
    }
}

/// A mix in memory: the audio plus everything the report says about it.
pub(crate) struct Mixed {
    pub out: Rendered,
    pub tracks: Vec<TrackReport>,
    pub edits: EditsReport,
    pub notes: Vec<String>,
    pub clipped: u64,
    pub latency: usize,
    pub tail: usize,
    pub limiter: Option<f64>,
    pub ducking: DuckingReport,
    /// Achieved values and pass / fail not filled in yet (they are measured on the file).
    pub loudness: Option<LoudnessReport>,
    pub plugins: Vec<PluginUse>,
    /// Unrounded integrated LUFS of the final f32 mix when loudness pass 2 already computed it.
    pub final_lufs: Option<Option<f64>>,
    /// Captured pre-master stream and compiled master commands (when requested by `analyze --ducking`).
    pub pre_master: Option<PreMaster>,
    pub master_cmds: Vec<(usize, MasterCmd)>,
    /// Captured per-bus outputs (when requested by `analyze --buses`).
    pub bus_outs: Vec<Rendered>,
}

/// Still heard at the end: over the last 20 ms, louder than this.
const RING_HEARD_DBFS: f64 = -60.0;
/// The same as a sample value.
const HEARD: f32 = 1e-3;
/// Less than this cut off is not worth a word (many plugins ring for some milliseconds).
const RING_MISSED_S: f64 = 0.05;

/// A note when the render ends while a reverb or delay is still sounding. `out` is the mix
/// (`out_bus`: that bus).
fn cut_ring(project: &Project, loaded: &Loaded, plugins: &Session, out: &Rendered, out_bus: Option<usize>) -> Option<String> {
    let n = out.frames();
    let last = Signal::stereo(&out.left, &out.right).slice(n.saturating_sub(960), n);
    if tapehand_analysis::stats(last).rms_dbfs.is_none_or(|l| l < RING_HEARD_DBFS) { return None; }
    let mut over = 0.0f64; // seconds past the end
    let mut guessed = false;
    let mut who: Vec<String> = Vec::new();
    let ring = |on: On, chain: &[tapehand_project::Insert]| chain.iter().map(|i| plugins.ring(on, i))
        .fold(Ring::default(), |a, b| Ring { seconds: a.seconds + b.seconds, guess: a.guess || b.guess });
    for (t, src) in project.tracks.iter().zip(&loaded.sources).filter(|(t, s)| !t.mute && s.frames() > 0) {
        // from its last sound, not the silence a file may end in
        let sounds = |x: &[f32]| x.iter().rposition(|v| v.abs() > HEARD).map_or(0, |i| i + 1);
        let last = sounds(&src.l).max(src.r.as_deref().map_or(0, sounds));
        let quiet = n.saturating_sub(last) as f64 / SECOND;
        let own = ring(On::Track(&t.id), &t.inserts);
        // where it is heard, and how long each of those rings after the track's end
        let mut paths = Vec::new();
        if out_bus.is_none() && own.seconds > 0.0 { paths.push((format!("track {:?}", t.id), own)); }
        for (i, b) in project.buses.iter().enumerate().filter(|(i, b)| !b.mute && (out_bus == Some(*i) || (out_bus.is_none() && b.returns))) {
            let Some(s) = t.sends.iter().find(|s| s.bus == b.id) else { continue };
            let (fed, on_bus) = (if s.tap == Tap::Input { Ring::default() } else { own }, ring(On::Bus(&b.id), &project.buses[i].inserts));
            let all = Ring { seconds: fed.seconds + on_bus.seconds, guess: fed.guess || on_bus.guess };
            if all.seconds > 0.0 { paths.push((if on_bus.seconds > 0.0 { format!("bus {:?}", b.id) } else { format!("track {:?}", t.id) }, all)); }
        }
        for (name, ring) in paths.into_iter().filter(|(_, ring)| ring.seconds > quiet + RING_MISSED_S) {
            over = over.max(ring.seconds - quiet);
            guessed |= ring.guess;
            if !who.contains(&name) { who.push(name); }
        }
    }
    if who.is_empty() { return None; }
    let end = if project.timeline.length.is_some() {
        "the program length is fixed: fade the track out before the end if that is heard as a cut".to_string()
    } else {
        let tail = ((project.master.tail_ms / 1000.0 + over) * 10.0).ceil() * 100.0;
        format!("master tail_ms {} keeps all of it", tail.min(tapehand_project::MAX_TAIL_MS))
    };
    let guess = if guessed { ", a guess: a plugin among them doesn't say how long it rings" } else { "" };
    Some(format!("the render ends while the reverb or delay on {} is still sounding (for up to {over:.1} s more{guess}); {end}", who.join(", ")))
}

/// Validate and mix the project (the main mix, or `bus`) in memory, with two-pass loudness
/// normalization when the main mix has a target.
pub(crate) fn mix(ctx: &Ctx, project: &Project, bus: Option<&str>) -> Result<Mixed, OpError> {
    project.validate()?;
    let bad = crate::builtins::check(project);
    if !bad.is_empty() { return Err(OpError::Invalid(format!("invalid project: {}", bad.join("; ")))); }
    let loaded = load(ctx, project, |_| true)?;
    mix_loaded(ctx, project, &loaded, bus, false, false)
}

/// Mix an already-[load]ed project, optionally also retaining the pre-master stem (for
/// `analyze --ducking`) and capturing all project buses' outputs (for `analyze --buses`) in the
/// same pass.
pub(crate) fn mix_loaded(
    ctx: &Ctx,
    project: &Project,
    loaded: &Loaded,
    bus: Option<&str>,
    keep_pre_master: bool,
    capture_buses: bool,
) -> Result<Mixed, OpError> {
    project.validate()?;
    let bad = crate::builtins::check(project);
    if !bad.is_empty() { return Err(OpError::Invalid(format!("invalid project: {}", bad.join("; ")))); }
    let out_bus = match bus {
        None | Some("main") => None,
        Some(b) => Some(project.buses.iter().position(|x| x.id == b).ok_or_else(|| {
            OpError::Invalid(format!("no bus {b:?} in this project (buses: {})", project.buses.iter().map(|x| x.id.as_str()).collect::<Vec<_>>().join(", ")))
        })?),
    };
    let plugins = Session::new(ctx);
    let mut notes = loaded.all_notes();
    let m = &project.master;
    if project.timeline.length.is_some() && m.tail_ms > 0.0 { notes.push("the program length is fixed, so tail_ms adds nothing".into()); }
    let user_limiter = m.limiter.as_ref().map(|l| l.ceiling_dbtp);
    if user_limiter.is_some() && out_bus.is_some() { notes.push("the master limiter is on the main mix only, not on buses".into()); }
    let user_limiter = user_limiter.filter(|_| out_bus.is_none());
    let bus_ids: Vec<BusId> = if capture_buses && out_bus.is_none() {
        (0..project.buses.len()).map(|i| BusId(i as u8 + 1)).collect()
    } else {
        Vec::new()
    };

    let target = m.loudness.as_ref();
    let mut loudness = target.map(|l| LoudnessReport {
        target_lufs: l.target_lufs,
        true_peak_dbtp: l.true_peak_dbtp,
        applied: false,
        measured_lufs: None,
        gain_db: 0.0,
        limiter_ceiling_dbtp: None,
        achieved_lufs: None,
        achieved_true_peak_dbtp: None,
        tolerance_lu: LOUDNESS_TOLERANCE_LU,
        lufs_ok: false,
        true_peak_ok: false,
        pass: false,
        renders: 1,
        note: None,
    });
    let mut pre_master: Option<PreMaster> = None;
    let mut master_cmds: Vec<(usize, MasterCmd)> = Vec::new();
    let mut bus_outs: Vec<Rendered> = Vec::new();
    let mut final_lufs: Option<Option<f64>> = None;

    let master_gain_for = |offset_db: f64| -> f32 {
        let k = (offset_db != 0.0).then(|| db_to_gain(offset_db as f32));
        if m.gain_db != 0.0 || k.is_some() {
            db_to_gain(m.gain_db as f32) * k.unwrap_or(1.0)
        } else {
            1.0
        }
    };

    let (final_pass, limiter) = match (target, loudness.as_mut()) {
        (Some(l), Some(rep)) if out_bus.is_none() => {
            // 1. Measure without the limiter, streaming output blocks straight into the R128
            // meter while capturing the pre-master stem (plus LIM_LATENCY trailing frames) so
            // passes 2 and 3 replay only the master stage bit-identically.
            let (mut r, ducking, cmds) = build_renderer(project, loaded, &plugins, None, 0.0, None)?;
            let mut meter = tapehand_analysis::IntegratedMeter::new();
            let (pre, captured_buses) = r.render_with_captures(true, tapehand_engine::loudness::LIM_LATENCY, &bus_ids, |bl, br| {
                meter.push(bl, br);
            });
            plugins.check()?;
            let pre = pre.expect("pre_master requested");
            bus_outs = captured_buses;
            master_cmds = cmds;
            let i1 = meter.finish();
            rep.measured_lufs = i1.map(|v| tapehand_analysis::round(v, 3));
            let res = match i1 {
                None => {
                    rep.note = Some("nothing above the -70 LUFS gate to measure: rendered without loudness normalization".into());
                    rep.renders = if user_limiter.is_some() { 2 } else { 1 };
                    let (out, clipped, latency) = pre.render_master(
                        master_gain_for(0.0),
                        m.mute,
                        user_limiter.map(|c| c as f32),
                        scale_master_cmds(&master_cmds, 0.0),
                    );
                    (Pass { out, clipped, latency, ducking }, user_limiter)
                }
                Some(i1) => {
                    let want = user_limiter.map_or(l.true_peak_dbtp, |c| c.min(l.true_peak_dbtp));
                    let ceiling = want.clamp(tapehand_engine::loudness::LIM_CEILING_MIN_DBTP as f64, tapehand_engine::loudness::LIM_CEILING_MAX_DBTP as f64);
                    let mut why = Vec::new();
                    if want > ceiling { why.push(format!("limiter ceiling {ceiling} dBTP (its maximum; {want} requested)")); }
                    if want < ceiling { why.push(format!("the limiter's lowest ceiling is {ceiling} dBTP: a {want} dBTP true-peak target may not be met")); }
                    let clamp = |g: f64| g.clamp(-MAX_LOUDNESS_GAIN_DB, MAX_LOUDNESS_GAIN_DB);
                    let mut gain = clamp(l.target_lufs - i1);
                    if gain.abs() == MAX_LOUDNESS_GAIN_DB { why.push(format!("gain clamped to {gain} dB")); }
                    // 2. Apply the gain and limiter on the cached pre-master stem, then measure.
                    let (mut out, mut clipped, mut latency) = pre.render_master(
                        master_gain_for(gain),
                        m.mute,
                        Some(ceiling as f32),
                        scale_master_cmds(&master_cmds, gain),
                    );
                    rep.renders = 2;
                    let i2 = tapehand_analysis::integrated_lufs(Signal::stereo(&out.left, &out.right));
                    final_lufs = Some(i2);
                    // 3. One correction pass when the limiter (or a clipped pass 1) moved it.
                    if let Some(i2) = i2.filter(|v| (l.target_lufs - v).abs() > CORRECTION_LU) {
                        let g = clamp(gain + (l.target_lufs - i2));
                        if g != gain {
                            drop(out);
                            gain = g;
                            (out, clipped, latency) = pre.render_master(
                                master_gain_for(gain),
                                m.mute,
                                Some(ceiling as f32),
                                scale_master_cmds(&master_cmds, gain),
                            );
                            rep.renders = 3;
                            final_lufs = None;
                        }
                    }
                    rep.applied = true;
                    rep.gain_db = tapehand_analysis::round(gain, 3);
                    rep.limiter_ceiling_dbtp = Some(ceiling);
                    if !why.is_empty() { rep.note = Some(why.join("; ")); }
                    (Pass { out, clipped, latency, ducking }, Some(ceiling))
                }
            };
            if keep_pre_master { pre_master = Some(pre); }
            res
        }
        (_, Some(rep)) => {
            rep.note = Some("the loudness target applies to the main mix only (not applied to a bus render)".into());
            (pass(project, loaded, &plugins, out_bus, 0.0, user_limiter)?, user_limiter)
        }
        _ => {
            if out_bus.is_none() && (keep_pre_master || !bus_ids.is_empty()) {
                let (mut r, ducking, cmds) = build_renderer(project, loaded, &plugins, None, 0.0, user_limiter)?;
                let mut out = Rendered { left: Vec::with_capacity(r.frames()), right: Vec::with_capacity(r.frames()) };
                let (pre, captured_buses) = r.render_with_captures(keep_pre_master, 0, &bus_ids, |bl, br| {
                    out.left.extend_from_slice(bl);
                    out.right.extend_from_slice(br);
                });
                plugins.check()?;
                pre_master = pre;
                master_cmds = cmds;
                bus_outs = captured_buses;
                (Pass { out, clipped: r.clipped_samples(), latency: r.latency(), ducking }, user_limiter)
            } else {
                (pass(project, loaded, &plugins, out_bus, 0.0, user_limiter)?, user_limiter)
            }
        }
    };
    if out_bus.is_none() { notes.extend(crate::buses::notes(project, &plugins)); }
    notes.extend(cut_ring(project, loaded, &plugins, &final_pass.out, out_bus));
    notes.extend(plugins.notes());
    Ok(Mixed {
        out: final_pass.out,
        tracks: loaded.tracks.clone(),
        edits: EditsReport { cuts: loaded.edits.cuts().iter().map(|c| [c.start, c.end]).collect(), crossfade_samples: loaded.crossfade },
        notes,
        clipped: final_pass.clipped,
        latency: final_pass.latency,
        tail: loaded.tail,
        limiter,
        ducking: final_pass.ducking,
        loudness,
        plugins: plugins.used(),
        final_lufs,
        pre_master,
        master_cmds,
        bus_outs,
    })
}

/// Create the output's missing folders when the output is a relative path that stays inside the
/// project directory (no `..`); an absolute output, or one leaving the project, needs an existing
/// folder.
fn create_output_dir(ctx: &Ctx, arg: &str, output: &Path) -> Result<(), OpError> {
    use std::path::Component;
    let inside = Path::new(arg).components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    let Some(parent) = output.parent() else { return Ok(()) };
    if !inside || parent.as_os_str().is_empty() || parent.is_dir() || !ctx.dir.is_dir() { return Ok(()); }
    std::fs::create_dir_all(parent).map_err(|e| OpError::Io(format!("cannot create the folder {}: {e}", parent.display())))
}

/// Render `project` to `output` (relative to the project directory, or absolute). Refuses, before
/// it mixes anything, an output the project needs ([crate::paths::check_output]). Writes the WAV
/// atomically unless `ctx.dry_run`, creating missing folders inside the project directory. `bus`:
/// render that bus instead of the main mix. `range`:
/// write only output samples `[start, end)` (a preview; `end` past the program is cut to it).
pub fn render(ctx: &Ctx, project: &Project, output: &str, format: SampleFormat, bus: Option<&str>, range: Option<(u64, u64)>) -> Result<RenderReport, OpError> {
    if let Some((s, e)) = range {
        if s >= e { return Err(OpError::Usage(format!("range: start {s} must be before end {e}"))); }
    }
    // Also on a dry run: it says what the real one would do.
    crate::paths::check_output(&ctx.dir, ctx.project_file.as_deref(), Some(project), "output", output)?;
    // spec §6.4: paths are relative to the project directory; an absolute output is used as given
    let output_arg = output;
    let output = &ctx.dir.join(output);
    let mut mx = mix(ctx, project, bus)?;
    let program = mx.out.frames() as u64;
    let spec = WavSpec { channels: 2, sample_rate: tapehand_wavio::SAMPLE_RATE, format };
    // Validate size and quantize in place to the exact values the file holds, avoiding
    // interleave -> encode -> decode -> deinterleave copies (~5x lower peak memory).
    tapehand_wavio::check_wav_size(&spec, mx.out.frames()).map_err(|e| wav_err("encoding", output, e))?;
    tapehand_wavio::quantize_planar_in_place(format, &mut mx.out.left, &mut mx.out.right).map_err(|e| wav_err("encoding", output, e))?;
    if let Some(rep) = mx.loudness.as_mut() {
        let reuse_lufs = if format == SampleFormat::F32 { mx.final_lufs } else { None };
        rep.finish_with_raw_lufs(Signal::stereo(&mx.out.left, &mx.out.right), reuse_lufs);
    }
    let (start, end, range) = match range {
        None => (0usize, mx.out.frames(), None),
        Some((s, e)) => {
            if s >= program { return Err(OpError::Invalid(format!("range: start {s} is at or past the end of the render ({program} frames)"))); }
            let e = e.min(program);
            (s as usize, e as usize, Some([s, e]))
        }
    };
    let (out_l, out_r) = (&mx.out.left[start..end], &mx.out.right[start..end]);
    let peak = [
        out_l.iter().fold(0.0f32, |m, &v| m.max(v.abs())),
        out_r.iter().fold(0.0f32, |m, &v| m.max(v.abs())),
    ];
    let sha256 = if ctx.dry_run {
        let mut sink = HashingWriter::<io::Sink>::new(None);
        tapehand_wavio::write_planar(&mut sink, &spec, out_l, out_r).map_err(|e| wav_err("encoding", output, e))?;
        sink.finish().map_err(|e| OpError::Io(format!("cannot write {}: {e}", output.display())))?
    } else {
        create_output_dir(ctx, output_arg, output)?;
        let mut hash = String::new();
        crate::write_atomic_with(output, |file| {
            let mut sink = HashingWriter::new(Some(BufWriter::with_capacity(64 * 1024, file)));
            tapehand_wavio::write_planar(&mut sink, &spec, out_l, out_r).map_err(|e| wav_err("encoding", output, e))?;
            hash = sink.finish().map_err(|e| OpError::Io(format!("cannot write {}: {e}", output.display())))?;
            Ok(())
        })?;
        hash
    };

    Ok(RenderReport {
        output: output.display().to_string(),
        dry_run: ctx.dry_run,
        frames: (end - start) as u64,
        sample_rate: spec.sample_rate,
        channels: spec.channels,
        format: format.name(),
        sha256,
        peak_dbfs: peak.map(|p| (p > 0.0).then(|| 20.0 * (p as f64).log10())),
        clipped_samples: mx.clipped,
        tracks: mx.tracks,
        edits: mx.edits,
        automation: project.timeline.automation.len(),
        latency_frames: mx.latency,
        mix: bus.unwrap_or("main").to_string(),
        tail_frames: mx.tail,
        limiter_ceiling_dbtp: mx.limiter,
        ducking: mx.ducking,
        loudness: mx.loudness,
        range,
        program_frames: program,
        plugins: mx.plugins,
        notes: mx.notes,
    })
}
