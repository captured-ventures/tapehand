//! `detect`: find regions of a kind (silence, overlap, clipping, level jumps) in output time, with
//! the matching source time and, for silence, ready-made `edit cut` steps for `plan`.
//!
//! `loop` is different: it looks at music **files**, not at tracks as they play, because a clip's
//! loop is given in file positions. It reports the tempo, the bars and the stretches that can
//! repeat (`tapehand_analysis::rhythm`), with a ready-made `clip` step.

use tapehand_analysis::{self as an, Span};
use tapehand_project::Project;
use tapehand_timeline::EditList;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::ops::plan::Step;
use crate::render::Source;
use crate::signals::{self, SignalKind};
use crate::{Ctx, Done, Kind, Op, OpError};

pub struct Detect;

/// What to look for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DetectKind {
    /// Every selected signal below threshold_db (dBFS, 10 ms RMS; default −50) for at least
    /// min_ms (default 1500).
    Silence,
    /// Two voice tracks active at once, beyond what their bleed explains, for at least min_ms
    /// (default 200).
    Overlap,
    /// Runs of ≥ 3 samples at or above threshold_db (dBFS, default −0.01), or any sample over
    /// full scale.
    Clipping,
    /// The level of the active audio changing by at least threshold_db (dB, default 6) between
    /// the 3 s before and after a point.
    #[serde(alias = "level_jumps")]
    LevelJumps,
    /// Tempo, bars and loop points of music files: see `music` in the report.
    Loop,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    pub kind: DetectKind,
    /// Track ids (default: silence, level-jumps: the unmuted voice tracks, or every unmuted track
    /// if there are none; overlap: the unmuted voice tracks; clipping: every track). [] with
    /// master: true looks at the master only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracks: Option<Vec<String>>,
    /// source (default: the edited file, pre-fader) or post_insert (after mono mode and inserts).
    #[serde(default)]
    pub signal: SignalKind,
    /// Also look at the rendered main mix (silence, clipping, level-jumps).
    #[serde(default)]
    pub master: bool,
    /// See kind (silence and clipping: dBFS; level-jumps: dB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_db: Option<f64>,
    /// Shortest region, ms (silence: 1500; overlap: 200).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_ms: Option<f64>,
    /// Silence: what a suggested cut leaves of each silence, ms (default 500; half each side).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_ms: Option<f64>,
    /// Regions listed (default 500); loop: loops listed per file (default 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_regions: Option<usize>,
    /// Loop: audio files to look at, relative to the project directory (default: the files of the
    /// selected tracks, or of the unmuted music tracks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<String>>,
    /// Loop: the tempo, if it is known (searched within 3% of it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bpm: Option<f64>,
    /// Loop: beats per bar, if known (default: 4, or 3 when the music repeats better on 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beats_per_bar: Option<usize>,
}

/// Loop: what was found in one music file. Every position is a sample at 48 kHz in the file (what
/// clip's from, to and loop take), whatever the track plays of it.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Music {
    pub file: String,
    /// The tracks that play it.
    pub tracks: Vec<String>,
    pub duration_s: f64,
    /// Null: no steady beat was found (see notes). May be half or twice the tempo a musician would
    /// give. Half: a bar here is two of theirs. Twice: it is half of one, so prefer an even number.
    pub bpm: Option<f64>,
    /// Another tempo that fits nearly as well: give it as bpm to see its loops.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub other_bpm: Option<f64>,
    pub beats_per_bar: Option<usize>,
    pub bar_s: Option<f64>,
    /// Where the first bar starts.
    pub first_downbeat: Option<u64>,
    pub first_downbeat_s: Option<f64>,
    /// How clearly the music repeats on the beat, 0..=1. Below 0.25: check it.
    pub confidence: f64,
    /// How clearly one beat stands out as the start of the bar, 0..=1. Loops are whole bars either way.
    pub downbeat_confidence: f64,
    /// Whole bars that can repeat, best first, at most one per length.
    pub loops: Vec<LoopFound>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct LoopFound {
    /// For clip's loop.start and loop.end.
    #[serde(flatten)]
    pub span: Span,
    pub bars: usize,
    /// For ranking, 0..=1.
    pub score: f64,
    /// How alike the music is on both sides of the seam, 0..=1 (null: the loop is the whole file).
    pub similarity: Option<f64>,
    /// Level after the seam less the level before it, dB.
    pub level_step_db: f64,
    /// The loop ends where the file does: nothing to crossfade with after it, so check the seam.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub to_end_of_file: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    pub kind: DetectKind,
    pub signal: SignalKind,
    /// The tracks looked at.
    pub tracks: Vec<String>,
    /// The master was looked at.
    pub master: bool,
    /// The settings used (defaults filled in).
    pub threshold_db: Option<f64>,
    pub min_ms: Option<f64>,
    pub keep_ms: Option<f64>,
    /// In output time order.
    pub regions: Vec<Region>,
    /// Loop: one entry per file (regions is empty).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub music: Vec<Music>,
    /// Regions (loop: loops) found, listed or not.
    pub total_regions: usize,
    pub regions_truncated: bool,
    /// Steps for `plan` (or to apply one by one) that fix what was found: for silence, `edit cut`
    /// in source time trimming each silence to keep_ms; for loop, a `clip` step per track that loops
    /// the best region. Empty for the other kinds.
    pub suggested_ops: Vec<Step>,
    pub notes: Vec<String>,
}

/// A region found: `[start, end)` in output samples (and seconds), the same in source samples.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Region {
    #[serde(flatten)]
    pub span: Span,
    pub duration_s: f64,
    /// Source time (the files' own timeline, what `edit` takes) of `start` and `end`.
    pub source_start: u64,
    pub source_end: u64,
    /// The tracks concerned (silence: every track looked at; empty: the master only).
    pub tracks: Vec<String>,
    /// Found on the rendered master.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub master: bool,
    /// Confidence 0..=1.
    pub score: f64,
    /// Silence: the loudest 10 ms frame inside, dBFS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level_dbfs: Option<f64>,
    /// Clipping: the highest |sample|, dBFS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak_dbfs: Option<f64>,
    /// Clipping: samples in clipping runs (L and R counted separately).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clipped_samples: Option<u64>,
    /// Clipping: the longest run, samples.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_run: Option<u64>,
    /// Level jumps: the level before and after (power mean of the active audio), dBFS, and the change, dB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_db: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_db: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta_db: Option<f64>,
}

impl Region {
    fn new(span: Span, edits: &EditList, tracks: Vec<String>, master: bool, score: f64) -> Self {
        let (source_start, source_end) = to_source(edits, span.start, span.end);
        Self {
            duration_s: span.end_s - span.start_s,
            span,
            source_start,
            source_end,
            tracks,
            master,
            score,
            level_dbfs: None,
            peak_dbfs: None,
            clipped_samples: None,
            max_run: None,
            before_db: None,
            after_db: None,
            delta_db: None,
        }
    }
}

/// Output `[start, end)` to source samples (the source end is one past the last kept sample).
fn to_source(edits: &EditList, start: u64, end: u64) -> (u64, u64) {
    let s = edits.out_to_src(start);
    let e = if end > start { edits.out_to_src(end - 1) + 1 } else { s };
    (s, e)
}

const DEFAULT_MAX_REGIONS: usize = 500;
const DEFAULT_MAX_LOOPS: usize = 5;
/// Loop: below this confidence there is a note about it.
const FAINT_BEAT: f64 = 0.25;

/// `kind=loop`.
fn find_loops(ctx: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
    if a.bpm.is_some_and(|b| !(30.0..=300.0).contains(&b)) { return Err(OpError::Usage("bpm: 30..=300".into())); }
    if a.beats_per_bar.is_some_and(|b| !(2..=12).contains(&b)) { return Err(OpError::Usage("beats_per_bar: 2..=12".into())); }
    let mut notes = Vec::new();
    if a.master || a.signal != SignalKind::Source { notes.push("loop looks at the files themselves: master and signal ignored".into()); }
    let sel = match (&a.tracks, &a.files) {
        (None, Some(_)) => Vec::new(),
        (t, _) => signals::select(p, t.as_deref(), |t| !t.mute && t.role == tapehand_project::Role::Music)?,
    };
    // the files the selected tracks play: the track's own only when some clip (or no clip) plays it
    let mut files: Vec<String> = Vec::new();
    for &i in &sel {
        let t = &p.tracks[i];
        let played: Vec<&str> = if t.clips.is_empty() { vec![&t.file] } else { t.clips.iter().map(|c| c.file.as_deref().unwrap_or(&t.file)).collect() };
        for f in played { if !files.iter().any(|x| x == f) { files.push(f.to_string()); } }
    }
    for f in a.files.iter().flatten() {
        if f.trim().is_empty() { return Err(OpError::Usage("files: an empty path".into())); }
        if !files.contains(f) { files.push(f.clone()); }
    }
    if files.is_empty() { return Err(OpError::Invalid("no music to look at: no unmuted track has the role music (name tracks or files)".into())); }

    let max = a.max_regions.unwrap_or(DEFAULT_MAX_LOOPS);
    let hints = an::rhythm::Hints { bpm: a.bpm, beats_per_bar: a.beats_per_bar };
    let (mut music, mut suggested, mut total, mut truncated) = (Vec::new(), Vec::new(), 0, false);
    for file in files {
        let d = crate::render::decode(&ctx.dir, "file", &file, false)?;
        notes.extend(d.notes.iter().map(|n| format!("{file}: {n}")));
        let s = an::Signal { l: &d.planes[0], r: d.planes.last().expect("one or two channels") };
        let tracks: Vec<String> = sel.iter().map(|&i| &p.tracks[i]).filter(|t| t.files().contains(&file.as_str())).map(|t| t.id.clone()).collect();
        let mut m = Music {
            file: file.clone(), tracks, duration_s: an::round(an::seconds(s.frames() as u64), 3), bpm: None, other_bpm: None, beats_per_bar: None, bar_s: None,
            first_downbeat: None, first_downbeat_s: None, confidence: 0.0, downbeat_confidence: 0.0, loops: Vec::new(),
        };
        match an::rhythm::loops(s, hints) {
            Err(why) => notes.push(format!("{file}: {why}")),
            Ok((g, found)) => {
                let first = g.first_downbeat.round() as u64;
                m.bpm = Some(an::round(g.bpm, 3));
                m.other_bpm = g.other_bpm.map(|b| an::round(b, 3));
                if let Some(b) = m.other_bpm { notes.push(format!("{file}: {b} BPM fits nearly as well: if the loop sounds wrong, try bpm={b}")); }
                m.beats_per_bar = Some(g.beats_per_bar);
                m.bar_s = Some(an::round(g.beat * g.beats_per_bar as f64 / f64::from(an::SAMPLE_RATE), 6));
                (m.first_downbeat, m.first_downbeat_s) = (Some(first), Some(an::round(an::seconds(first), 3)));
                (m.confidence, m.downbeat_confidence) = (an::round(g.confidence, 3), an::round(g.downbeat_confidence, 3));
                if g.confidence < FAINT_BEAT { notes.push(format!("{file}: the beat is faint, so the tempo may be wrong: check the loop, or give bpm if it is known")); }
                if found.is_empty() { notes.push(format!("{file}: it has a beat, but no whole bar at its usual level to repeat")); }
                if let Some(best) = found.first() { suggested.extend(p.tracks.iter().filter(|t| m.tracks.contains(&t.id)).filter_map(|t| loop_step(t, &file, best, &mut notes))); }
                total += found.len();
                truncated |= found.len() > max;
                m.loops = found.into_iter().take(max).map(|l| LoopFound {
                    span: Span::new(l.start, l.end), bars: l.bars, score: l.score, similarity: l.similarity, level_step_db: l.level_step_db,
                    to_end_of_file: l.end as usize == s.frames(),
                }).collect();
            }
        }
        music.push(m);
    }
    if p.timeline.length.is_none() && !suggested.is_empty() {
        notes.push("the project has no fixed length: set one (master length) or add loop.length to the suggested step".into());
    }
    Ok(Done::read(Report {
        kind: a.kind, signal: SignalKind::Source, tracks: sel.iter().map(|&i| p.tracks[i].id.clone()).collect(), master: false,
        threshold_db: None, min_ms: None, keep_ms: None, regions: Vec::new(), music, total_regions: total, regions_truncated: truncated,
        suggested_ops: suggested, notes,
    }))
}

/// The `clip` step that loops `l` on a track: a new clip when it has none, a change when it has one.
fn loop_step(t: &tapehand_project::Track, file: &str, l: &an::rhythm::LoopPoint, notes: &mut Vec<String>) -> Option<Step> {
    let args = match t.clips.as_slice() {
        [] => json!({ "action": "add", "track": t.id, "loop": { "start": l.start, "end": l.end } }),
        [c] if c.from < l.end => {
            let mut looped = json!({ "start": l.start, "end": l.end });
            if let Some(old) = &c.looped {
                if let Some(n) = old.length { looped["length"] = n.into(); }
                looped["crossfade_ms"] = old.crossfade_ms.into();
            }
            json!({ "action": "set", "track": t.id, "id": c.id, "loop": looped })
        }
        _ => {
            notes.push(format!("track {:?} already has clips: no step suggested for {file}", t.id));
            return None;
        }
    };
    Some(Step { op: "clip".into(), args })
}

fn ms_frames(ms: f64) -> usize { (ms / 10.0).round().max(1.0) as usize }

impl Op for Detect {
    const NAME: &'static str = "detect";
    const DESCRIPTION: &'static str = "Find regions (read-only): kind=silence (all selected tracks below threshold_db dBFS, default -50, 10 ms RMS, for at least min_ms, default 1500), \
        overlap (two voice tracks talking at once, beyond their measured bleed; min_ms default 200), clipping (runs of >= 3 samples at or above threshold_db, default -0.01 dBFS), \
        level-jumps (active level changing by >= threshold_db dB, default 6, between the 3 s before and after). Looks at the edited track sources (signal=source, default) or \
        after their inserts (signal=post_insert); master=true adds the rendered main mix. \
        kind=loop finds the tempo, the bars and the best loop points of music files (default: those of the unmuted music tracks; or tracks, or files): use it before looping music \
        whose tempo or downbeat you don't know. Its music[].loops are whole bars, best first, with start and end as positions in the file, ready for clip's loop; suggested_ops \
        has the clip step for the best one (audio before loop.start then plays once, as an intro). It needs a steady beat. \
        The tempos were compared already: bpm can be half of what you expect (a bar is then two of yours, so its loops hold), and another tempo is worth trying (bpm, beats_per_bar) \
        only when other_bpm or a note says so, or you know it. \
        For the other kinds, each region has start/end in OUTPUT samples and seconds, source_start/source_end \
        in SOURCE samples (what edit takes), the tracks, a score 0..1 and kind-specific levels. For silence, suggested_ops lists edit cut steps (source time) that trim each \
        silence to keep_ms (default 500): pass them to plan as {\"ops\": suggested_ops} to check, then apply. Cuts apply to every track, including tracks not looked at.";
    const KIND: Kind = Kind::Read;
    type Args = Args;
    type Report = Report;

    fn run(ctx: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        for (name, v) in [("threshold_db", a.threshold_db), ("min_ms", a.min_ms), ("keep_ms", a.keep_ms)] {
            if v.is_some_and(|x| !x.is_finite()) { return Err(OpError::Usage(format!("{name}: not a finite number"))); }
        }
        if a.min_ms.is_some_and(|x| x < 0.0) || a.keep_ms.is_some_and(|x| x < 0.0) {
            return Err(OpError::Usage("min_ms and keep_ms can't be negative".into()));
        }
        if a.kind == DetectKind::Clipping && a.threshold_db.is_some_and(|t| t > 0.0) {
            return Err(OpError::Usage("threshold_db: a clip level above 0 dBFS".into()));
        }
        if a.kind == DetectKind::Loop { return find_loops(ctx, p, a); }
        if a.files.is_some() || a.bpm.is_some() || a.beats_per_bar.is_some() { return Err(OpError::Usage("files, bpm and beats_per_bar are for kind=loop".into())); }
        let max = a.max_regions.unwrap_or(DEFAULT_MAX_REGIONS);
        let voices = |t: &tapehand_project::Track| !t.mute && t.role == tapehand_project::Role::Voice;
        let sel = match a.kind {
            DetectKind::Silence | DetectKind::LevelJumps => signals::select(p, a.tracks.as_deref(), signals::voices_or_all(p))?,
            DetectKind::Overlap => signals::select(p, a.tracks.as_deref(), voices)?,
            DetectKind::Clipping | DetectKind::Loop => signals::select(p, a.tracks.as_deref(), |_| true)?,
        };
        let ids: Vec<String> = sel.iter().map(|&i| p.tracks[i].id.clone()).collect();
        let mut notes = Vec::new();
        let use_master = a.master && a.kind != DetectKind::Overlap;
        if a.master && !use_master { notes.push("overlap looks at tracks only: master ignored".into()); }
        let loaded = crate::render::load(ctx, p, |t| use_master || ids.contains(&t.id))?;
        notes.extend(loaded.notes_for(&sel));
        let edits = &loaded.edits;
        let plugins = crate::plugins::Session::new(ctx);
        let sources: Vec<Source> = sel
            .iter()
            .map(|&i| match a.signal {
                SignalKind::Source => Ok(loaded.sources[i].clone()),
                SignalKind::PostInsert => signals::post_insert(&plugins, &p.tracks[i], &loaded.sources[i]),
            })
            .collect::<Result<_, _>>()?;
        notes.extend(plugins.notes());
        let master: Option<Source> = if use_master {
            let mx = crate::render::mix_loaded(ctx, p, &loaded, None, false, false)?;
            if !mx.plugins.is_empty() && !notes.iter().any(|n| n == crate::plugins::RAN) { notes.push(crate::plugins::RAN.into()); }
            Some(Source::from_vecs(mx.out.left, Some(mx.out.right)))
        } else {
            None
        };

        let mut regions: Vec<Region> = Vec::new();
        let mut suggested = Vec::new();
        let (mut threshold, mut min_ms, mut keep_ms) = (a.threshold_db, a.min_ms, None);
        match a.kind {
            DetectKind::Silence => {
                let thr = *threshold.get_or_insert(an::SILENCE_THRESHOLD_DB);
                let min = *min_ms.get_or_insert(an::SILENCE_MIN_MS);
                let keep = *keep_ms.insert(a.keep_ms.unwrap_or(an::SILENCE_KEEP_MS));
                let mut levels: Vec<Vec<f64>> = sources.iter().map(|s| an::frame_levels(s.signal())).collect();
                if let Some(m) = &master { levels.push(an::frame_levels(m.signal())); }
                let len = sources.iter().map(Source::frames).chain(master.iter().map(Source::frames)).max().unwrap_or(0);
                if levels.is_empty() { notes.push("no tracks to look at".into()); }
                let refs: Vec<&[f64]> = levels.iter().map(Vec::as_slice).collect();
                let half = tapehand_timeline::ms_to_samples(keep / 2.0) as u64;
                for s in an::silence(&refs, thr, ms_frames(min)) {
                    let span = Span::of_frames(s.frames.0, s.frames.1, len);
                    // a silence at least min_ms long whose trimmed middle is not empty
                    if span.len() < tapehand_timeline::ms_to_samples(min) as u64 { continue; }
                    let mut r = Region::new(span.clone(), edits, ids.clone(), master.is_some(), s.score);
                    r.level_dbfs = Some(s.level_db);
                    if span.len() > 2 * half {
                        let (cs, ce) = to_source(edits, span.start + half, span.end - half);
                        suggested.push(Step { op: "edit".into(), args: json!({ "action": "cut", "start": cs, "end": ce, "reason": "silence", "by": "detect" }) });
                    }
                    regions.push(r);
                }
                let others: Vec<&str> = p.tracks.iter().filter(|t| !t.mute && !ids.contains(&t.id)).map(|t| t.id.as_str()).collect();
                if !others.is_empty() && !suggested.is_empty() {
                    notes.push(format!("not looked at: {} (cuts remove their audio too)", others.join(", ")));
                }
            }
            DetectKind::Overlap => {
                let min = *min_ms.get_or_insert(200.0);
                threshold = None;
                if sources.len() < 2 { notes.push("overlap needs at least two (voice) tracks".into()); }
                let lv: Vec<(Vec<f64>, an::Vad)> = sources.iter().map(|s| {
                    let l = an::frame_levels(s.signal());
                    let v = an::vad(&l);
                    (l, v)
                }).collect();
                for i in 0..lv.len() {
                    for j in i + 1..lv.len() {
                        let (la, va) = &lv[i];
                        let (lb, vb) = &lv[j];
                        let ab = an::bleed(la, va, lb, vb.floor_db);
                        let ba = an::bleed(lb, vb, la, va.floor_db);
                        let len = sources[i].frames().max(sources[j].frames());
                        for o in an::overlap(la, va, lb, vb, ab.detected.then_some(ab.level_db).flatten(), ba.detected.then_some(ba.level_db).flatten(), ms_frames(min)) {
                            let span = Span::of_frames(o.frames.0, o.frames.1, len);
                            regions.push(Region::new(span, edits, vec![ids[i].clone(), ids[j].clone()], false, o.score));
                        }
                    }
                }
            }
            DetectKind::Clipping => {
                let thr = *threshold.get_or_insert(-0.01);
                min_ms = None;
                let lin = 10f64.powf(thr / 20.0) as f32;
                let named = sources.iter().zip(&ids).map(|(s, id)| (s, vec![id.clone()], false)).chain(master.iter().map(|m| (m, vec![], true)));
                for (s, t, is_master) in named {
                    for c in an::clipping(s.signal(), lin, an::CLIP_MIN_RUN) {
                        let mut r = Region::new(c.span.clone(), edits, t.clone(), is_master, an::round((c.max_run as f64 / 10.0).clamp(0.3, 1.0), 3));
                        r.peak_dbfs = an::amp_db(c.peak as f64).map(|v| an::round(v, 3));
                        r.clipped_samples = Some(c.samples);
                        r.max_run = Some(c.max_run);
                        regions.push(r);
                    }
                }
            }
            DetectKind::LevelJumps => {
                let thr = *threshold.get_or_insert(6.0);
                min_ms = None;
                let named = sources.iter().zip(&ids).map(|(s, id)| (s, vec![id.clone()], false)).chain(master.iter().map(|m| (m, vec![], true)));
                for (s, t, is_master) in named {
                    let l = an::frame_levels(s.signal());
                    let v = an::vad(&l);
                    for j in an::level_jumps(&l, &v.active, thr) {
                        let span = Span::of_frames(j.frame, j.frame + an::JUMP_HOP_FRAMES, s.frames());
                        let mut r = Region::new(span, edits, t.clone(), is_master, j.score);
                        (r.before_db, r.after_db, r.delta_db) = (Some(j.before_db), Some(j.after_db), Some(j.delta_db));
                        regions.push(r);
                    }
                }
            }
            DetectKind::Loop => unreachable!("handled above"),
        }
        regions.sort_by_key(|x| (x.span.start, x.span.end));
        let total = regions.len();
        regions.truncate(max);
        if suggested.len() > max { suggested.truncate(max); }
        Ok(Done::read(Report {
            kind: a.kind,
            signal: a.signal,
            tracks: ids,
            master: master.is_some(),
            threshold_db: threshold,
            min_ms,
            keep_ms,
            regions_truncated: total > max,
            total_regions: total,
            regions,
            music: Vec::new(),
            suggested_ops: suggested,
            notes,
        }))
    }
}
