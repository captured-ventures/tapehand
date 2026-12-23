//! Buses measured on their own, for `analyze` (`buses: true`): what each adds to the main mix (a
//! return) or holds (a separate mix), and what a render should say about them.
//!
//! How wet a return makes the mix is measured, not read from the send levels (the effect changes
//! the level too): [wet_lu] renders the main mix with only the tracks that feed the bus, not
//! ducked, once as is and once with the bus muted. Their difference is what the return adds.

use tapehand_analysis::{self as an, Signal};
use tapehand_engine::offline::Rendered;
use tapehand_project::{InsertKind, Project, Tap};
use schemars::JsonSchema;
use serde::Serialize;

use crate::builtins::effect_mix;
use crate::plugins::{On, Session};
use crate::render::{pass, Loaded, Source};
use crate::signals::{through_chain, Reduction, SignalAnalysis};
use crate::OpError;

/// The measuring renders run this far down, to stay clear of the soft clip.
const HEADROOM_DB: f64 = 24.0;

#[derive(Debug, Serialize, JsonSchema)]
pub struct BusAnalysis {
    pub id: String,
    /// It is an effect return: part of the main mix.
    #[serde(rename = "return")]
    pub returns: bool,
    /// The bus after its inserts and fader, on its own (before the master gain and any loudness normalization).
    #[serde(flatten)]
    pub analysis: SignalAnalysis,
    /// A return: how loud what it adds is against the tracks that feed it, as they sit in the main
    /// mix, in LU (-15: a touch of reverb, -5: a lot). Ducking left out; null: nothing to compare.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wet_lu: Option<f64>,
    /// What each compressor and broadcast strip on the bus takes off.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gain_reduction: Vec<Reduction>,
}

/// The tracks heard on bus `b`: not muted, with a send to it.
fn senders(p: &Project, b: usize) -> Vec<usize> {
    let id = &p.buses[b].id;
    (0..p.tracks.len()).filter(|&i| !p.tracks[i].mute && p.tracks[i].sends.iter().any(|s| s.bus == *id)).collect()
}

fn source(out: Rendered) -> Source { Source { l: out.left, r: Some(out.right) } }

fn scale(s: &mut Source, db: f64) {
    let k = 10f64.powf(db / 20.0) as f32;
    for v in s.l.iter_mut().chain(s.r.iter_mut().flatten()) { *v *= k; }
}

/// Loudness of what return bus `b` adds to the main mix against its senders without it, LU.
pub(crate) fn wet_lu(p: &Project, loaded: &Loaded, b: usize) -> Result<Option<f64>, OpError> {
    let feed = senders(p, b);
    if feed.is_empty() || p.buses[b].mute || !p.buses[b].returns { return Ok(None); }
    let mut q = p.clone();
    q.master.gain_db = -HEADROOM_DB;
    q.master.mute = false;
    for (i, t) in q.tracks.iter_mut().enumerate() {
        t.duck_by.clear();
        if !feed.contains(&i) { t.mute = true; }
    }
    let silent: Vec<String> = q.tracks.iter().filter(|t| t.mute).map(|t| format!("ch/{}/", t.id)).collect();
    q.timeline.automation.retain(|a| !a.target.starts_with("mix/main/") && !silent.iter().any(|s| a.target.starts_with(s.as_str())));
    for (i, x) in q.buses.iter_mut().enumerate() { if i != b { x.mute = true; } }
    let with = pass(&q, loaded, None, 0.0, None)?.out;
    q.buses[b].mute = true;
    let mut dry = source(pass(&q, loaded, None, 0.0, None)?.out);
    let mut wet = source(with);
    for (w, d) in wet.l.iter_mut().zip(&dry.l).chain(wet.r.iter_mut().flatten().zip(dry.r.iter().flatten())) { *w -= d; }
    scale(&mut wet, HEADROOM_DB);
    scale(&mut dry, HEADROOM_DB);
    let lufs = |s: &Source| an::integrated_lufs(s.signal());
    Ok(lufs(&wet).zip(lufs(&dry)).map(|(w, d)| an::round(w - d, 1)))
}

/// Measure every bus; `measure` analyzes a signal.
pub(crate) fn measure(p: &Project, loaded: &Loaded, measure: impl Fn(Signal) -> SignalAnalysis) -> Result<Vec<BusAnalysis>, OpError> {
    (0..p.buses.len()).map(|b| {
        let bus = &p.buses[b];
        let out = source(pass(p, loaded, Some(b), 0.0, None)?.out);
        let gain_reduction = if bus.inserts.iter().any(|i| !i.bypass && matches!(i.kind, InsertKind::Compressor | InsertKind::Broadcast)) {
            let mut q = p.clone();
            let chain = std::mem::take(&mut q.buses[b].inserts);
            q.buses[b].gain_db = -HEADROOM_DB;
            q.buses[b].mute = false;
            let mut fed = source(pass(&q, loaded, Some(b), 0.0, None)?.out);
            scale(&mut fed, HEADROOM_DB);
            through_chain(&loaded.plugins, On::Bus(&bus.id), &chain, fed)?.1
        } else {
            Vec::new()
        };
        Ok(BusAnalysis { id: bus.id.clone(), returns: bus.returns, analysis: measure(out.signal()), wet_lu: wet_lu(p, loaded, b)?, gain_reduction })
    }).collect()
}

/// What to know about the buses in a render of the main mix (`s` has run it).
pub(crate) fn notes(p: &Project, s: &Session) -> Vec<String> {
    let mut notes = Vec::new();
    let fed = |id: &str| p.tracks.iter().any(|t| t.sends.iter().any(|s| s.bus == id));
    let apart: Vec<String> = p.buses.iter().filter(|b| !b.returns && fed(&b.id)).map(|b| format!("{:?}", b.id)).collect();
    if !apart.is_empty() {
        notes.push(format!(
            "buses are separate mixes unless they are effect returns: what is sent to {} is not in this render (render it with --bus <id>, or set return on the bus to add it to the main mix)",
            apart.join(", ")));
    }
    for b in p.buses.iter().filter(|b| b.returns && !b.mute) {
        let at = format!("return bus {:?}", b.id);
        if !fed(&b.id) {
            notes.push(format!("{at}: no track sends to it, so nothing is heard of it"));
            continue;
        }
        if b.inserts.iter().all(|i| i.bypass) {
            notes.push(format!("{at}: no active effect on it, so it adds the plain sound of its sends a second time"));
        }
        for (i, mix) in b.inserts.iter().filter(|i| !i.bypass).filter_map(|i| Some((i, effect_mix(i).filter(|m| *m < 100.0)?))) {
            notes.push(format!(
                "{at}: insert {:?} has mix {mix}, so the bus also adds the plain sound a second time; set mix to 100 and set the amount with the send or bus level", i.id));
        }
        for t in p.tracks.iter().filter(|t| t.inserts.iter().any(|i| s.delays(On::Track(&t.id), i)) && t.sends.iter().any(|s| s.bus == b.id && s.tap == Tap::Input)) {
            notes.push(format!("{at}: track {:?} is sent from before its inserts, one of which delays the track, so the send is that much early; use tap pre or post", t.id));
        }
    }
    notes
}
