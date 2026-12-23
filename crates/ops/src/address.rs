//! Targets of the `set` op: public control addresses (spec §6.3) resolved against a project.
//!
//! The channel and mix forms come from `tapehand-addr` ([Address::parse_public]); the forms whose
//! slots are project names that grammar can't hold (insert ids aren't hex uids, buses are named)
//! and project-only settings are parsed here:
//!
//! | address                          | project value                    | value          |
//! |----------------------------------|----------------------------------|----------------|
//! | `ch/<track>/main/gain`           | `tracks[].gain_db`               | dB             |
//! | `ch/<track>/main/pan` (`monitor`)| `tracks[].pan`                   | -1..=1         |
//! | `ch/<track>/main/mute`           | `tracks[].mute`                  | true / false   |
//! | `ch/<track>/role`, `.../mono`    | `tracks[].role`, `.mono`         | name           |
//! | `ch/<track>/fx/<insert>/p/<param>`| `tracks[].inserts[].params`     | param units    |
//! | `ch/<track>/fx/<insert>/bypass`  | `tracks[].inserts[].bypass`      | true / false   |
//! | `ch/<track>/send/<bus>/level`    | `tracks[].sends[].level_db`      | dB             |
//! | `mix/main/gain`, `mix/main/mute` | `master.gain_db`, `master.mute`  | dB / bool      |
//! | `bus/<bus>/gain`, `bus/<bus>/mute`| `buses[].gain_db`, `.mute`      | dB / bool      |
//! | `bus/<bus>/fx/<insert>/p/<param>`, `.../bypass` | `buses[].inserts[]` | as on a track |
//! | `ducker/<param>`                 | `master.ducker`                  | param units    |
//!
//! Only the first five rows' gain / pan / mute and `mix/main/gain|mute` can be automated (`at`).

use tapehand_addr::{Address, BusParam, ChParam, ChRef, Mix, ResolveCtx, Target};
use tapehand_project::{Insert, Project};

use crate::{track_index, OpError};

/// Whose insert chain: a track's or a bus's (index into the project).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chain {
    Track(usize),
    Bus(usize),
}

impl Chain {
    /// The chain named by exactly one of `track` and `bus`.
    pub fn find(p: &Project, track: Option<&str>, bus: Option<&str>) -> Result<Self, OpError> {
        match (track, bus) {
            (Some(t), None) => Ok(Chain::Track(track_index(p, t)?)),
            (None, Some(b)) => Ok(Chain::Bus(bus_index(p, b)?)),
            _ => Err(OpError::Usage("say where the insert goes: a track or a bus (one of them)".into())),
        }
    }
    pub fn inserts(self, p: &Project) -> &Vec<Insert> {
        match self { Chain::Track(i) => &p.tracks[i].inserts, Chain::Bus(i) => &p.buses[i].inserts }
    }
    pub fn inserts_mut(self, p: &mut Project) -> &mut Vec<Insert> {
        match self { Chain::Track(i) => &mut p.tracks[i].inserts, Chain::Bus(i) => &mut p.buses[i].inserts }
    }
    /// `track "host"` or `bus "verb"`, for messages.
    pub fn name(self, p: &Project) -> String {
        match self { Chain::Track(i) => format!("track {:?}", p.tracks[i].id), Chain::Bus(i) => format!("bus {:?}", p.buses[i].id) }
    }
    fn address(self, p: &Project) -> String {
        match self { Chain::Track(i) => format!("ch/{}", p.tracks[i].id), Chain::Bus(i) => format!("bus/{}", p.buses[i].id) }
    }
    /// The position of insert `id` in the chain.
    pub fn index_of(self, p: &Project, id: &str) -> Result<usize, OpError> {
        let chain = self.inserts(p);
        chain.iter().position(|x| x.id == id).ok_or_else(|| {
            let ids: Vec<&str> = chain.iter().map(|x| x.id.as_str()).collect();
            OpError::Invalid(format!("{} has no insert {id:?} (inserts: {})", self.name(p), if ids.is_empty() { "none".into() } else { ids.join(", ") }))
        })
    }
}

/// A resolved `set` target (indices into the project).
#[derive(Clone, Debug, PartialEq)]
pub enum SetTarget {
    TrackGain(usize),
    TrackPan(usize),
    TrackMute(usize),
    TrackRole(usize),
    TrackMono(usize),
    InsertParam(Chain, usize, String),
    InsertBypass(Chain, usize),
    SendLevel(usize, usize),
    MasterGain,
    MasterMute,
    BusGain(usize),
    BusMute(usize),
    Ducker(String),
}

impl SetTarget {
    /// The canonical public address (what automation stores).
    pub fn address(&self, p: &Project) -> String {
        let t = |i: &usize| &p.tracks[*i].id;
        match self {
            SetTarget::TrackGain(i) => format!("ch/{}/main/gain", t(i)),
            SetTarget::TrackPan(i) => format!("ch/{}/main/pan", t(i)),
            SetTarget::TrackMute(i) => format!("ch/{}/main/mute", t(i)),
            SetTarget::TrackRole(i) => format!("ch/{}/role", t(i)),
            SetTarget::TrackMono(i) => format!("ch/{}/mono", t(i)),
            SetTarget::InsertParam(c, j, k) => format!("{}/fx/{}/p/{k}", c.address(p), c.inserts(p)[*j].id),
            SetTarget::InsertBypass(c, j) => format!("{}/fx/{}/bypass", c.address(p), c.inserts(p)[*j].id),
            SetTarget::SendLevel(i, j) => format!("ch/{}/send/{}/level", t(i), p.tracks[*i].sends[*j].bus),
            SetTarget::MasterGain => "mix/main/gain".into(),
            SetTarget::MasterMute => "mix/main/mute".into(),
            SetTarget::BusGain(b) => format!("bus/{}/gain", p.buses[*b].id),
            SetTarget::BusMute(b) => format!("bus/{}/mute", p.buses[*b].id),
            SetTarget::Ducker(k) => format!("ducker/{k}"),
        }
    }
    /// Can be automated (timed with `at`, rendered as a scheduled command).
    pub fn automatable(&self) -> bool {
        matches!(self, SetTarget::TrackGain(_) | SetTarget::TrackPan(_) | SetTarget::TrackMute(_) | SetTarget::MasterGain | SetTarget::MasterMute)
    }
}

/// Track ids resolve to their index.
struct Indices<'a>(&'a Project);
impl ResolveCtx for Indices<'_> {
    fn channel_at(&self, _pos: usize) -> Option<u64> { None }
    fn selected_channel(&self) -> Option<u64> { None }
    fn focus(&self) -> Mix { Mix::Stream }
    fn bank_strip(&self, _group: &str, _strip: usize) -> Option<u64> { None }
    fn track(&self, id: &str) -> Option<u64> { self.0.tracks.iter().position(|t| t.id == id).map(|i| i as u64) }
}

pub(crate) fn bus_index(p: &Project, id: &str) -> Result<usize, OpError> {
    p.buses.iter().position(|b| b.id == id).ok_or_else(|| OpError::Invalid(format!("no bus {id:?} in this project")))
}

/// Parse and resolve a `set` target.
pub fn parse(p: &Project, s: &str) -> Result<SetTarget, OpError> {
    let s = s.trim();
    let tok: Vec<&str> = s.split('/').collect();
    match tok.as_slice() {
        ["ch", t, "role"] => return Ok(SetTarget::TrackRole(track_index(p, t)?)),
        ["ch", t, "mono"] => return Ok(SetTarget::TrackMono(track_index(p, t)?)),
        [on @ ("ch" | "bus"), id, "fx", ins, rest @ ..] if matches!(rest, ["p", _] | ["bypass"]) => {
            let chain = if *on == "ch" { Chain::Track(track_index(p, id)?) } else { Chain::Bus(bus_index(p, id)?) };
            let j = chain.index_of(p, ins)?;
            return Ok(match rest { ["p", param] => SetTarget::InsertParam(chain, j, param.to_string()), _ => SetTarget::InsertBypass(chain, j) });
        }
        ["ch", t, "send", bus, "level"] => {
            let ti = track_index(p, t)?;
            let j = p.tracks[ti].sends.iter().position(|x| x.bus == *bus)
                .ok_or_else(|| OpError::Invalid(format!("track {t:?} has no send to bus {bus:?} (add one with the send op)")))?;
            return Ok(SetTarget::SendLevel(ti, j));
        }
        ["bus", b, "gain"] => return Ok(SetTarget::BusGain(bus_index(p, b)?)),
        ["bus", b, "mute"] => return Ok(SetTarget::BusMute(bus_index(p, b)?)),
        _ => {}
    }
    let addr = Address::parse_public(s).map_err(|e| OpError::Usage(format!("target: {e}")))?;
    let target = addr.resolve(&Indices(p)).ok_or_else(|| match &addr.ch {
        Some(ChRef::Track(id)) => match track_index(p, id) { Err(e) => e, Ok(_) => OpError::Invalid(format!("target {s:?} does not resolve")) },
        _ => OpError::Invalid(format!("target {s:?} does not resolve")),
    })?;
    let unsupported = |why: &str| Err(OpError::Usage(format!("target {s:?}: {why}")));
    match target {
        Target::Ch(i, ChParam::Gain(Mix::Stream)) => Ok(SetTarget::TrackGain(i as usize)),
        Target::Ch(i, ChParam::Pan(_)) => Ok(SetTarget::TrackPan(i as usize)),
        Target::Ch(i, ChParam::Mute(Mix::Stream)) => Ok(SetTarget::TrackMute(i as usize)),
        Target::Ch(_, ChParam::Gain(Mix::Monitor) | ChParam::Mute(Mix::Monitor)) => unsupported("a project has one fader and mute per track (use main)"),
        Target::Ch(_, ChParam::Mic | ChParam::Duck) => unsupported("ducking is set with the duck op (duck_by)"),
        Target::MixBus(Mix::Stream, BusParam::Gain) => Ok(SetTarget::MasterGain),
        Target::MixBus(Mix::Stream, BusParam::Mute) => Ok(SetTarget::MasterMute),
        Target::Ducker(id) => {
            crate::builtins::find_param(crate::builtins::ducker_params(), &id, "the ducker").map_err(OpError::Usage)?;
            Ok(SetTarget::Ducker(id))
        }
        _ => unsupported("not settable in a project (see the set op's description for the targets)"),
    }
}
