//! `bus`: add, change and remove buses (effect returns and separate mixes).

use tapehand_project::{is_valid_id, Bus, Project, MAX_BUSES};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::address::bus_index as index;
use crate::{Ctx, Done, Kind, Op, OpError};

pub struct BusOp;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Args {
    /// Add a bus.
    Add {
        /// Bus id `[a-z0-9_-]{1,32}` (not `main`).
        id: String,
        /// Bus fader, dB (default 0).
        #[serde(default)]
        gain_db: f64,
        #[serde(default)]
        mute: bool,
        /// Add the bus to the main mix: an effect return (default false: a separate mix).
        #[serde(default, rename = "return")]
        returns: bool,
    },
    /// Change a bus (only the fields given).
    Set {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gain_db: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mute: Option<bool>,
        /// Add the bus to the main mix (true) or make it a separate mix (false).
        #[serde(default, rename = "return", skip_serializing_if = "Option::is_none")]
        returns: Option<bool>,
    },
    /// Remove a bus and every send to it.
    Remove { id: String },
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    /// `add`, `set` or `remove`.
    pub action: &'static str,
    pub id: String,
    /// The bus after the change (absent after remove).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bus: Option<Bus>,
    /// Remove: tracks whose send to it was removed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sends_removed: Vec<String>,
}

impl Op for BusOp {
    const NAME: &'static str = "bus";
    const DESCRIPTION: &'static str = "Manage buses (at most 7), each the sum of what tracks send to it (send op), through its own inserts (insert with bus=<id>) and fader. \
        return=true makes it an effect return, added to the main mix ahead of the master fader: put one reverb or delay on it and send several tracks to it, \
        so they share a space and the amount is set per track. What a ducked track sends is ducked on the return as well. \
        Without return a bus is a separate mix, e.g. a mix-minus or a stem: NOT part of the main mix; render it on its own with render bus=<id>. \
        action=add {id, gain_db?, mute?, return?}; action=set {id, gain_db?, mute?, return?}; action=remove {id} (also removes its inserts and the sends to it).";
    const KIND: Kind = Kind::Write;
    type Args = Args;
    type Report = Report;

    fn run(_: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let mut next = p.clone();
        let mut sends_removed = Vec::new();
        let (action, id) = match a {
            Args::Add { id, gain_db, mute, returns } => {
                if !is_valid_id(&id) || id == "main" { return Err(OpError::Usage(format!("id: {id:?} must match [a-z0-9_-]{{1,32}} and not be \"main\""))); }
                if p.buses.iter().any(|b| b.id == id) { return Err(OpError::Invalid(format!("bus {id:?} already exists"))); }
                if p.buses.len() >= MAX_BUSES { return Err(OpError::Invalid(format!("a project has at most {MAX_BUSES} buses"))); }
                next.buses.push(Bus { id: id.clone(), gain_db, mute, returns, inserts: Vec::new() });
                ("add", id)
            }
            Args::Set { id, gain_db, mute, returns } => {
                let i = index(p, &id)?;
                if gain_db.is_none() && mute.is_none() && returns.is_none() { return Err(OpError::Usage("bus set: give gain_db, mute and/or return".into())); }
                if let Some(g) = gain_db { next.buses[i].gain_db = g; }
                if let Some(m) = mute { next.buses[i].mute = m; }
                if let Some(r) = returns { next.buses[i].returns = r; }
                ("set", id)
            }
            Args::Remove { id } => {
                let i = index(p, &id)?;
                next.buses.remove(i);
                for t in next.tracks.iter_mut() {
                    if t.sends.iter().any(|s| s.bus == id) {
                        t.sends.retain(|s| s.bus != id);
                        sends_removed.push(t.id.clone());
                    }
                }
                ("remove", id)
            }
        };
        let bus = next.buses.iter().find(|b| b.id == id).cloned();
        Ok(Done::write(next, Report { action, id, bus, sends_removed }))
    }
}
