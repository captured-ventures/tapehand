//! `clip`: place parts of audio files on a track, and loop them.
//!
//! A track without clips plays its whole file from the start of the timeline. The first clip
//! added replaces that: from then on the track plays its clips and nothing else. Removing the
//! last one would silently bring the whole file back, so `remove` refuses it and `clear` says so.
//!
//! An edge in the middle of a file clicks, so an added clip gets a [EDGE_FADE_MS] fade there
//! unless the caller gives one (0 for none). It is stored in the project like any other fade.

use tapehand_project::{is_valid_id, Clip, Loop, Project};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::render::{clip_report, edit_list, place, program_end, ClipReport};
use crate::{track_index, Ctx, Done, Effect, Kind, Op, OpError};

pub struct ClipOp;

/// Fade given to an added clip's edge that falls inside the file, ms.
pub const EDGE_FADE_MS: f64 = 5.0;

/// The change to make. Times are integer samples at 48 kHz or time strings ("1:02.500", "12.5s",
/// "250ms", or a video frame "120f@29.97").
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Args {
    /// Place a clip on a track.
    Add {
        track: String,
        /// Where it starts on the timeline (default 0).
        #[serde(default, with = "tapehand_project::time")]
        #[schemars(schema_with = "tapehand_project::time_schema")]
        start: u64,
        /// Its own audio file (default: the track's file).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<String>,
        /// Copy the file to audio/ (needed for a file outside the project directory).
        #[serde(default)]
        copy: bool,
        /// Clip id (default: clip-1, clip-2, ...).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// First part of the file to play (default: its start).
        #[serde(default, with = "tapehand_project::time")]
        #[schemars(schema_with = "tapehand_project::time_schema")]
        from: u64,
        /// Where to stop in the file (default: its end).
        #[serde(default, skip_serializing_if = "Option::is_none", with = "tapehand_project::opt_time")]
        #[schemars(schema_with = "tapehand_project::opt_time_schema")]
        to: Option<u64>,
        /// Repeat a region of the file. {} loops everything from `from` to `to` up to the end of the program.
        #[serde(default, rename = "loop", skip_serializing_if = "Option::is_none")]
        looped: Option<Loop>,
        #[serde(default)]
        gain_db: f64,
        /// Default: 5 where the clip starts inside the file, else 0.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fade_in_ms: Option<f64>,
        /// Default: 5 where the clip ends inside the file (a loop always does), else 0.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fade_out_ms: Option<f64>,
    },
    /// Change a clip: only the fields given.
    Set {
        track: String,
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none", with = "tapehand_project::opt_time")]
        #[schemars(schema_with = "tapehand_project::opt_time_schema")]
        start: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none", with = "tapehand_project::opt_time")]
        #[schemars(schema_with = "tapehand_project::opt_time_schema")]
        from: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none", with = "tapehand_project::opt_time")]
        #[schemars(schema_with = "tapehand_project::opt_time_schema")]
        to: Option<u64>,
        /// Replaces the clip's whole loop setting.
        #[serde(default, rename = "loop", skip_serializing_if = "Option::is_none")]
        looped: Option<Loop>,
        /// Stop looping.
        #[serde(default)]
        no_loop: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gain_db: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fade_in_ms: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fade_out_ms: Option<f64>,
    },
    /// Remove a clip (not the track's last one).
    Remove { track: String, id: String },
    /// Remove every clip: the track plays its whole file from the start again.
    Clear { track: String },
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    /// `add`, `set`, `remove` or `clear`.
    pub action: &'static str,
    pub track: String,
    /// The clip after the change (add, set).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip: Option<Clip>,
    /// Where it plays, its loop and its seams.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placed: Option<ClipReport>,
    /// Clips on the track now.
    pub clips: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// An audio file's length at 48 kHz. (What is odd about it was said when it was added.)
fn file_frames(ctx: &Ctx, file: &str) -> Result<u64, OpError> {
    let path = ctx.dir.join(file);
    let bytes = std::fs::read(&path).map_err(|e| OpError::Io(format!("cannot read {}: {e}", path.display())))?;
    let a = tapehand_media::decode(&bytes).map_err(|e| OpError::Invalid(format!("{}: {e}", path.display())))?;
    Ok(tapehand_wavio::resampled_len(a.frames(), a.sample_rate, tapehand_wavio::SAMPLE_RATE) as u64)
}

impl Op for ClipOp {
    const NAME: &'static str = "clip";
    const DESCRIPTION: &'static str = "Place audio at a time on a track, trim it and loop it. A track without clips plays its whole file from 0; the first clip replaces that, and then the track plays only its clips. \
        action=add {track, start, file? (default: the track's; a voiceover track can take one file per clip), copy?, id?, from?, to? (the part of the file to play), loop?, gain_db?, fade_in_ms?, fade_out_ms?}: \
        overlapping clips on a track are summed. \
        loop = {start?, end?, length?, crossfade_ms?}: plays from `from` to loop.end, then repeats [loop.start, loop.end) of the file with an exact period until the clip is `length` long \
        (default: to the end of the program, see master length), so audio before loop.start is an intro heard once. For music, make the region a whole number of bars: detect kind=loop finds them and suggests this step. \
        Seams are crossfaded (10 ms) with the audio around the region; a loop over the whole file has none, so its seams are hard. \
        action=set {track, id, ...} changes the fields given (loop replaces the whole loop; no_loop removes it); action=remove {track, id}; action=clear {track} (back to the whole file from 0). \
        start is timeline time before any edit cuts; from, to, loop.start and loop.end are times in the file. Times: samples at 48 kHz, \"12.5s\", \"1:02.500\", \"250ms\" or a video frame \"120f@29.97\". \
        The report gives the clip's exact start and end and its seams.";
    const KIND: Kind = Kind::Write;
    type Args = Args;
    type Report = Report;

    fn run(ctx: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let mut next = p.clone();
        let mut effects: Vec<Effect> = Vec::new();
        let mut notes = Vec::new();
        let (action, ti, clip, frames) = match a {
            Args::Add { track, start, file, copy, id, from, to, looped, gain_db, fade_in_ms, fade_out_ms } => {
                let ti = track_index(p, &track)?;
                if copy && file.is_none() { return Err(OpError::Usage("copy: only with file".into())); }
                let (file, sha256, frames) = match file {
                    Some(f) => {
                        let att = super::add_track::attach(ctx, &f, copy)?;
                        effects = att.effects;
                        notes.extend(att.notes);
                        (Some(att.file), Some(att.sha256), tapehand_wavio::resampled_len(att.frames, att.source_rate, tapehand_wavio::SAMPLE_RATE) as u64)
                    }
                    None => (None, None, file_frames(ctx, &p.tracks[ti].file)?),
                };
                let have = &p.tracks[ti].clips;
                let id = match id {
                    Some(id) => {
                        if !is_valid_id(&id) { return Err(OpError::Usage(format!("id: {id:?} must match [a-z0-9_-]{{1,32}}"))); }
                        if have.iter().any(|c| c.id == id) { return Err(OpError::Invalid(format!("track {track:?} already has a clip {id:?}"))); }
                        id
                    }
                    None => (1..).map(|n| format!("clip-{n}")).find(|id| have.iter().all(|c| c.id != *id)).expect("a free id"),
                };
                let (starts_inside, ends_inside) = (from > 0, looped.is_some() || to.is_some_and(|to| to < frames));
                let mut clip = Clip { id, start, file, sha256, from, to, gain_db, fade_in_ms: 0.0, fade_out_ms: 0.0, looped };
                // The default edge fades only where there is room for them: a very short clip stays valid.
                let len_ms = place(&clip, frames, program_end(p, &edit_list(p).0)).map_or(0.0, |c| c.len() as f64 / 48.0);
                let edge = |inside: bool| if inside && len_ms >= 4.0 * EDGE_FADE_MS { EDGE_FADE_MS } else { 0.0 };
                clip.fade_in_ms = fade_in_ms.unwrap_or_else(|| edge(starts_inside));
                clip.fade_out_ms = fade_out_ms.unwrap_or_else(|| edge(ends_inside));
                if have.is_empty() { notes.push(format!("track {track:?} now plays only its clips (without any it plays its whole file from the start)")); }
                next.tracks[ti].clips.push(clip.clone());
                ("add", ti, Some(clip), frames)
            }
            Args::Set { track, id, start, from, to, looped, no_loop, gain_db, fade_in_ms, fade_out_ms } => {
                let ti = track_index(p, &track)?;
                let ci = clip_index(p, ti, &id)?;
                if no_loop && looped.is_some() { return Err(OpError::Usage("no_loop takes no loop".into())); }
                let any = start.is_some() || from.is_some() || to.is_some() || looped.is_some() || no_loop || gain_db.is_some() || fade_in_ms.is_some() || fade_out_ms.is_some();
                if !any { return Err(OpError::Usage("clip set: give at least one field to change".into())); }
                let c = &mut next.tracks[ti].clips[ci];
                if let Some(v) = start { c.start = v; }
                if let Some(v) = from { c.from = v; }
                if to.is_some() { c.to = to; }
                if looped.is_some() { c.looped = looped; }
                if no_loop { c.looped = None; }
                if let Some(v) = gain_db { c.gain_db = v; }
                if let Some(v) = fade_in_ms { c.fade_in_ms = v; }
                if let Some(v) = fade_out_ms { c.fade_out_ms = v; }
                let c = c.clone();
                let frames = file_frames(ctx, c.file.as_deref().unwrap_or(&p.tracks[ti].file))?;
                ("set", ti, Some(c), frames)
            }
            Args::Remove { track, id } => {
                let ti = track_index(p, &track)?;
                let ci = clip_index(p, ti, &id)?;
                if p.tracks[ti].clips.len() == 1 {
                    return Err(OpError::Invalid(format!(
                        "{id:?} is the only clip on track {track:?}: without clips the track plays its whole file from the start. \
                         Use remove-track to drop the track, or clip clear if that is what you want"
                    )));
                }
                next.tracks[ti].clips.remove(ci);
                ("remove", ti, None, 0)
            }
            Args::Clear { track } => {
                let ti = track_index(p, &track)?;
                if p.tracks[ti].clips.is_empty() { return Err(OpError::Invalid(format!("track {track:?} has no clips"))); }
                next.tracks[ti].clips.clear();
                notes.push(format!("track {track:?} plays its whole file from the start again"));
                ("clear", ti, None, 0)
            }
        };
        let t = &next.tracks[ti];
        let placed = match &clip {
            None => None,
            Some(c) => {
                let end = program_end(&next, &edit_list(&next).0);
                let pl = place(c, frames, end).map_err(|m| OpError::Invalid(format!("clip {:?}: {m}", c.id)))?;
                let (rep, note) = clip_report(&c.id, c.file.as_deref().unwrap_or(&t.file), &pl, frames);
                notes.extend(note);
                if let Some(e) = end.filter(|e| pl.end() > *e) {
                    notes.push(format!("the clip runs {:.2} s past the end of the program and is cut off there", (pl.end() - e) as f64 / 48_000.0));
                }
                Some(rep)
            }
        };
        let report = Report { action, track: t.id.clone(), clip, placed, clips: t.clips.len(), notes };
        Ok(Done { project: Some(next), report, effects })
    }
}

fn clip_index(p: &Project, ti: usize, id: &str) -> Result<usize, OpError> {
    let t = &p.tracks[ti];
    t.clips.iter().position(|c| c.id == id).ok_or_else(|| {
        let ids: Vec<&str> = t.clips.iter().map(|c| c.id.as_str()).collect();
        OpError::Invalid(format!("track {:?} has no clip {id:?} (clips: {})", t.id, if ids.is_empty() { "none".to_string() } else { ids.join(", ") }))
    })
}
