//! Signals for `analyze` and `detect`: track sources (resampled, edited: output time, pre-fader),
//! the same through the track's input mode and insert chain (post-insert, pre-fader), track
//! selection, and analysis report types shared by the two ops.

use tapehand_analysis::{self as an, Loudness, Signal, Span, Stats};
use tapehand_engine::tapehand_core::{AudioEffect, BLOCK_FRAMES};
use tapehand_engine::InputMode;
use tapehand_project::{Insert, Project, Role, Track};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::plugins::{On, Session};
use crate::render::{input_mode, Source};
use crate::OpError;

/// Which signal of a track to look at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignalKind {
    /// The file as the engine receives it: resampled to 48 kHz and edited (output time), before
    /// the input mode, inserts and fader.
    #[default]
    Source,
    /// After the track's input (mono) mode and its insert chain (bypassed inserts skipped,
    /// latency removed), before the fader: what the inserts make of it.
    PostInsert,
}

/// The track indices for `ids` (all of them must exist), or those `default` picks.
pub fn select(p: &Project, ids: Option<&[String]>, default: impl Fn(&Track) -> bool) -> Result<Vec<usize>, OpError> {
    match ids {
        Some(ids) => ids.iter().map(|id| crate::track_index(p, id)).collect(),
        None => Ok(p.tracks.iter().enumerate().filter(|(_, t)| default(t)).map(|(i, _)| i).collect()),
    }
}

/// Voice tracks that are not muted; if there are none, every unmuted track.
pub fn voices_or_all(p: &Project) -> impl Fn(&Track) -> bool + '_ {
    let any_voice = p.tracks.iter().any(|t| t.role == Role::Voice && !t.mute);
    move |t: &Track| !t.mute && (!any_voice || t.role == Role::Voice)
}

/// The track's source through its input mode and inserts (see [SignalKind::PostInsert]).
pub(crate) fn post_insert(s: &Session, t: &Track, src: &Source) -> Result<Source, OpError> { Ok(through_inserts(s, t, src)?.0) }

/// How much an insert that compresses turns the signal down.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Reduction {
    /// The insert's id.
    pub insert: String,
    /// The most it took off, dB (sampled every 10 ms).
    pub max_db: f64,
    /// The average while it was working (at least 0.1 dB), dB.
    pub mean_db: f64,
    /// The share of the time it was working, 0..=1.
    pub working: f64,
}

/// [post_insert], and what the inserts that compress did.
pub(crate) fn through_inserts(s: &Session, t: &Track, src: &Source) -> Result<(Source, Vec<Reduction>), OpError> {
    let (mut l, mut r) = match &src.r {
        None => (src.l.to_vec(), src.l.to_vec()),
        Some(r) => (src.l.to_vec(), r.to_vec()),
    };
    match input_mode(t.mono) {
        Some(InputMode::Left) => r.clone_from(&l),
        Some(InputMode::Right) => l.clone_from(&r),
        Some(InputMode::MonoSum) => {
            for (a, b) in l.iter_mut().zip(r.iter_mut()) {
                let m = (*a + *b) * 0.5;
                *a = m;
                *b = m;
            }
        }
        _ => {}
    }
    through_chain(s, On::Track(&t.id), &t.inserts, l, r)
}

/// A signal through a chain of inserts, and what those that compress did. Processed in whole
/// 480-frame blocks, like the live engine; the chain's reported latency is removed (the signal is
/// followed by that much silence so nothing is cut).
pub(crate) fn through_chain(s: &Session, on: On, inserts: &[Insert], mut l: Vec<f32>, mut r: Vec<f32>) -> Result<(Source, Vec<Reduction>), OpError> {
    let n = l.len();
    let made: Vec<_> = inserts.iter().filter(|i| !i.bypass).map(|i| s.make(on, i).map(|(f, m)| (f, m.map(|m| (i.id.clone(), m))))).collect::<Result<_, _>>()?;
    let (mut fx, meters): (Vec<Box<dyn AudioEffect>>, Vec<_>) = made.into_iter().unzip();
    if fx.is_empty() { return Ok((Source::from_vecs(l, Some(r)), Vec::new())); }
    let mut taken: Vec<Vec<f64>> = vec![Vec::new(); fx.len()];
    tapehand_engine::denoise::warm_up_thread();
    let latency: usize = fx.iter().map(|f| f.latency_samples() as usize).sum();
    let total = (n + latency).div_ceil(BLOCK_FRAMES) * BLOCK_FRAMES;
    l.resize(total, 0.0);
    r.resize(total, 0.0);
    for (bl, br) in l.chunks_mut(BLOCK_FRAMES).zip(r.chunks_mut(BLOCK_FRAMES)) {
        for f in fx.iter_mut() { f.process(bl, br); }
        for (m, out) in meters.iter().zip(taken.iter_mut()) {
            if let Some((_, (bank, slot))) = m { out.push(bank.load(*slot) as f64); }
        }
    }
    s.check()?;
    let reductions = meters.into_iter().zip(taken).filter_map(|(m, db)| {
        let working: Vec<f64> = db.iter().copied().filter(|v| *v >= 0.1).collect();
        Some(Reduction {
            insert: m?.0,
            max_db: an::round(db.iter().copied().fold(0.0, f64::max), 1),
            mean_db: an::round(working.iter().sum::<f64>() / working.len().max(1) as f64, 1),
            working: an::round(working.len() as f64 / db.len().max(1) as f64, 2),
        })
    }).collect();
    if latency > 0 {
        l.copy_within(latency..latency + n, 0);
        r.copy_within(latency..latency + n, 0);
    }
    l.truncate(n);
    r.truncate(n);
    Ok((Source::from_vecs(l, Some(r)), reductions))
}

/// Activity (VAD) of a signal, for reports.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Activity {
    /// The VAD's "on" threshold, dBFS (10 ms RMS); null for digital silence.
    pub on_threshold_dbfs: Option<f64>,
    /// Seconds active.
    pub active_s: f64,
    /// Active share of the signal, 0..=1.
    pub active_ratio: f64,
    /// Active regions (output time).
    pub regions: Vec<Span>,
    /// More regions than listed.
    pub regions_truncated: bool,
}

/// What `analyze` reports for one signal.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SignalAnalysis {
    pub frames: u64,
    pub duration_s: f64,
    #[serde(flatten)]
    pub loudness: Loudness,
    #[serde(flatten)]
    pub stats: Stats,
    /// Noise floor estimate, dBFS (10 ms RMS; the 10th percentile of the non-silent frames).
    pub noise_floor_dbfs: Option<f64>,
    pub activity: Activity,
    /// Average level per third octave, [Hz, dBFS] pairs (spectrum: true); null: nothing there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spectrum: Option<Vec<(f64, Option<f64>)>>,
}

/// Analyze a signal; also returns its frame levels and VAD for crosstalk.
pub(crate) fn analyze(s: Signal, max_regions: usize) -> (SignalAnalysis, Vec<f64>, an::Vad) {
    let levels = an::frame_levels(s);
    let vad = an::vad(&levels);
    let n = s.frames();
    let active = vad.regions.iter().map(|(a, b)| Span::of_frames(*a, *b, n).len()).sum::<u64>();
    let regions: Vec<Span> = vad.regions.iter().take(max_regions).map(|(a, b)| Span::of_frames(*a, *b, n)).collect();
    let a = SignalAnalysis {
        frames: n as u64,
        duration_s: an::seconds(n as u64),
        loudness: an::loudness(s),
        stats: an::stats(s),
        noise_floor_dbfs: an::noise_floor(&levels).map(|v| an::round(v, 3)),
        activity: Activity {
            on_threshold_dbfs: vad.on_db.map(|v| an::round(v, 3)),
            active_s: an::seconds(active),
            active_ratio: if n > 0 { an::round(active as f64 / n as f64, 4) } else { 0.0 },
            regions_truncated: vad.regions.len() > regions.len(),
            regions,
        },
        spectrum: None,
    };
    (a, levels, vad)
}
