//! `send`: a track's send to a bus.

use tapehand_project::{Project, Send, Tap};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{track_index, Ctx, Done, Kind, Op, OpError};

pub struct SendOp;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Track id.
    pub track: String,
    /// Bus id.
    pub bus: String,
    /// Send level, dB (new send: default 0; existing: unchanged unless given).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level_db: Option<f64>,
    /// Where the send is taken: input (before inserts), pre (after inserts, before the fader),
    /// post (after fader, pan and mute; default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tap: Option<Tap>,
    /// Remove the send instead.
    #[serde(default)]
    pub remove: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    pub track: String,
    pub bus: String,
    /// `added`, `changed` or `removed`.
    pub action: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send: Option<Send>,
}

impl Op for SendOp {
    const NAME: &'static str = "send";
    const DESCRIPTION: &'static str = "Add, change or remove a track's send to a bus (one send per track and bus). level_db in dB; \
        tap = input (before inserts) | pre (after inserts, before the fader) | post (after fader/pan/mute, default). remove=true removes it. \
        What is sent to a return bus (bus return=true) comes back into the main mix through the bus's effects: level_db then sets how much reverb or delay this track gets. \
        Any other bus is a separate mix (render bus=<id>), not part of the main render.";
    const KIND: Kind = Kind::Write;
    type Args = Args;
    type Report = Report;

    fn run(_: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let ti = track_index(p, &a.track)?;
        if !p.buses.iter().any(|b| b.id == a.bus) { return Err(OpError::Invalid(format!("no bus {:?} in this project (add it with the bus op)", a.bus))); }
        let mut next = p.clone();
        let sends = &mut next.tracks[ti].sends;
        let j = sends.iter().position(|s| s.bus == a.bus);
        let action = match (j, a.remove) {
            (Some(j), true) => {
                if a.level_db.is_some() || a.tap.is_some() { return Err(OpError::Usage("remove takes no level_db or tap".into())); }
                sends.remove(j);
                "removed"
            }
            (None, true) => return Err(OpError::Invalid(format!("track {:?} has no send to {:?}", a.track, a.bus))),
            (Some(j), false) => {
                if a.level_db.is_none() && a.tap.is_none() { return Err(OpError::Usage("give level_db and/or tap to change a send".into())); }
                if let Some(l) = a.level_db { sends[j].level_db = l; }
                if let Some(t) = a.tap { sends[j].tap = t; }
                "changed"
            }
            (None, false) => {
                sends.push(Send { bus: a.bus.clone(), level_db: a.level_db.unwrap_or(0.0), tap: a.tap.unwrap_or_default() });
                "added"
            }
        };
        let send = next.tracks[ti].sends.iter().find(|s| s.bus == a.bus).cloned();
        Ok(Done::write(next, Report { track: a.track, bus: a.bus, action, send }))
    }
}
