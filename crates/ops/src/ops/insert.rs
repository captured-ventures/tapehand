//! `insert`: add, remove, configure and bypass effects on a track or a bus: the built-in ones and
//! installed plugins.

use std::collections::BTreeMap;

use tapehand_plugins::{proto::Param, Wanted};
use tapehand_project::{is_contained_path, is_valid_id, Insert, InsertKind, Project, MAX_INSERTS};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::builtins::{check_value, find_param, insert_params};
use crate::address::Chain;
use crate::plugins::{allowed, open, open_insert, reading, Open, ParamValue, PluginKind, SetParam};
use crate::{Ctx, Done, Kind, Op, OpError};

pub struct InsertOp;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Args {
    /// Add an insert to the chain of a track or a bus.
    Add {
        /// Track id (this or bus).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        track: Option<String>,
        /// Bus id (this or track).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bus: Option<String>,
        /// `eq`, `compressor`, `reverb`, `delay`, `broadcast` (channel strip), `voice_clean`
        /// (noise removal), `vst3` or `clap` (an installed plugin). The ducker is not an insert:
        /// use the duck op.
        kind: KindArg,
        /// Kinds vst3 and clap: the plugin's name or id, as the plugins op lists it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plugin: Option<String>,
        /// Kinds vst3 and clap: a preset file in the project directory to start from (`params` go
        /// on top): a `.vstpreset`, or for clap one the plugin itself wrote.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preset: Option<String>,
        /// Insert id `[a-z0-9_-]{1,32}` (default: the kind or the plugin's name, made unique in
        /// the chain).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// Parameter values by id (missing ones keep their default; the mix of a reverb or delay
        /// added to a return bus is set to 100). A plugin's by title or number.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        params: BTreeMap<String, ParamValue>,
        /// Position in the chain (default: the end).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
        #[serde(default)]
        bypass: bool,
    },
    /// Remove an insert.
    Remove {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        track: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bus: Option<String>,
        id: String,
    },
    /// Set one parameter.
    SetParam {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        track: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bus: Option<String>,
        id: String,
        /// Its id; a plugin's title or number.
        param: String,
        value: ParamValue,
    },
    /// Bypass (true) or re-enable (false) an insert.
    Bypass {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        track: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bus: Option<String>,
        id: String,
        #[serde(default = "yes")]
        bypass: bool,
    },
}

fn yes() -> bool { true }

/// An insert kind as an argument: plus `ducker` only to explain where it went.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KindArg {
    Broadcast,
    VoiceClean,
    Eq,
    Compressor,
    Reverb,
    Delay,
    /// An installed VST3 plugin.
    Vst3,
    /// An installed CLAP plugin.
    Clap,
    /// Rejected with a pointer to the duck op.
    Ducker,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    /// `add`, `remove`, `set_param` or `bypass`.
    pub action: &'static str,
    /// The track it is on, or `bus`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bus: Option<String>,
    pub id: String,
    /// The insert after the change (absent after remove).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub insert: Option<Insert>,
    /// Its parameters with their ranges and defaults (a plugin's: see the plugins op).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<crate::builtins::ParamInfo>,
    /// The plugin's parameters set by this call, as they read now.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub set: Vec<SetParam>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

fn check_params(kind: InsertKind, params: BTreeMap<String, ParamValue>) -> Result<BTreeMap<String, f64>, OpError> {
    params.into_iter().map(|(k, v)| {
        let s = find_param(insert_params(kind), &k, kind.as_str()).map_err(OpError::Usage)?;
        let v = match v { ParamValue::Number(v) => v, ParamValue::Text(t) => return Err(OpError::Usage(format!("{k} takes a number, not {t:?}"))) };
        check_value(s, v).map_err(OpError::Usage)?;
        Ok((k, v))
    }).collect()
}

/// An insert id from a plugin's name.
fn slug(name: &str) -> String {
    let words: Vec<String> = name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_ascii_lowercase).collect();
    let mut s = words.join("-");
    // with room for a number
    s.truncate(28);
    let s = s.trim_end_matches('-');
    if s.is_empty() { "plugin".into() } else { s.into() }
}

/// What to know about a plugin just added.
fn plugin_notes(o: &mut Open, on_return: bool) -> Result<Vec<String>, OpError> {
    let mut notes = o.loaded.notes.clone();
    let says = o.found.class.categories.to_lowercase();
    if says.contains("instrument") && !says.contains("audio-effect") { notes.push(format!("{} says it is an instrument ({}): it may ignore the sound it gets", o.name(), o.found.class.categories)); }
    if on_return {
        let all = o.params_brief()?;
        let has = |p: &Param, words: &[&str]| p.title.split(|c: char| !c.is_alphanumeric()).any(|w| words.contains(&w.to_lowercase().as_str()));
        // a dry level of its own, all the way down
        let off = all.iter().any(|p| has(p, &["dry"]) && !has(p, &["wet", "mix"]) && p.value == p.min);
        if !off {
            let mix_ids: Vec<u32> = all.iter().filter(|p| has(p, &["mix", "dry", "wet", "drywet"])).take(6).map(|p| p.id).collect();
            let mix: Vec<String> = if mix_ids.is_empty() {
                Vec::new()
            } else {
                o.params_of(mix_ids, false, true)?.iter().map(|p| format!("{:?} is {:?}", p.title, reading(p))).collect()
            };
            notes.push(format!("on a return bus a plugin should give only the effect, not the dry sound: {}",
                if mix.is_empty() { "check that it does".into() } else { format!("set it so ({})", mix.join(", ")) }));
        }
    }
    Ok(notes)
}

impl Op for InsertOp {
    const NAME: &'static str = "insert";
    const DESCRIPTION: &'static str = "Manage the effects on a track, or on a bus (processed in chain order, before the fader). action=add {track or bus, kind, id?, params?, index?, bypass?}. Kinds and their params: \
        eq (flat until you set it): low_cut Hz (12 dB per octave; 20 = off), low_freq + low_gain (shelf), bell1_freq + bell1_gain + bell1_q, the same for bell2 and bell3, high_freq + high_gain (shelf), high_cut Hz (20000 = off), \
        output dB; gains are -18..18 dB. analyze with spectrum=true shows where the energy is. \
        compressor: threshold dBFS (peak level), ratio, knee dB, attack ms, release ms, makeup dB, sc_low_cut Hz (it doesn't listen below this; 20 = off), mix % (below 100: parallel compression). \
        reverb: decay s (time to fall 60 dB), size m (between the walls: 5 a room, 14 a hall, 30 a church), predelay ms, damp Hz (highs above this die away at least twice as fast), low_cut, high_cut Hz, width %, mix % (default 25; 100 when added to a return bus). \
        delay: time ms (one beat is 60000/BPM), feedback %, ping_pong 0/1, low_cut, high_cut Hz, mix % (as for reverb). \
        broadcast, a voice channel strip: in_trim dB, hpf 0/1, drive 0..10, density 0..10, deess_freq Hz, deess_thresh 0..10, lf_detail, hf_detail 0..10, exp_thresh dBu, exp_ratio, output dB. \
        voice_clean, noise removal: enable 0/1, limit = max reduction dB, gate_thr 0..1, gate_rng dB, gate_hold ms; adds latency, compensated (tracks only). \
        vst3 and clap, an installed plugin of that format: plugin=<its name>, preset? (a file in the project directory: a .vstpreset, for clap the plugin's own format); the plugins op lists what is installed and a plugin's parameters. \
        Its params go by title, with the value as the plugin writes it ({\"Decay\": \"2.5 s\"}) or as a number 0..1, the position of the knob; the report's set says how each reads now. \
        Params left out keep their defaults; the report lists every one with its range. \
        action=remove {track or bus, id}; action=set_param {track or bus, id, param, value}; action=bypass {track or bus, id, bypass}. \
        One reverb shared by several tracks goes on a return bus (bus return=true) that they send to; on a track it is that track's own. \
        Out-of-range values are rejected. Ducking is not an insert: use the duck op.";
    const KIND: Kind = Kind::Write;
    type Args = Args;
    type Report = Report;

    fn run(ctx: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let mut next = p.clone();
        let (mut set, mut notes) = (Vec::new(), Vec::new());
        let mut opened: Option<(Open, bool)> = None;
        let (action, track, bus, id) = match a {
            Args::Add { track, bus, kind, plugin, preset, id, params, index, bypass } => {
                let kind = match kind {
                    KindArg::Broadcast => InsertKind::Broadcast,
                    KindArg::VoiceClean => InsertKind::VoiceClean,
                    KindArg::Eq => InsertKind::Eq,
                    KindArg::Compressor => InsertKind::Compressor,
                    KindArg::Reverb => InsertKind::Reverb,
                    KindArg::Delay => InsertKind::Delay,
                    KindArg::Vst3 => InsertKind::Vst3,
                    KindArg::Clap => InsertKind::Clap,
                    KindArg::Ducker => return Err(OpError::Usage("the ducker is not a track insert: use the duck op (duck_by) and set ducker/<param>".into())),
                };
                let on = Chain::find(p, track.as_deref(), bus.as_deref())?;
                let on_return = matches!(on, Chain::Bus(b) if p.buses[b].returns);
                let (plugin, params) = if let Some(format) = PluginKind::of(kind) {
                    let name = plugin.as_deref().map(str::trim).filter(|n| !n.is_empty())
                        .ok_or_else(|| OpError::Usage(format!("kind {} needs plugin: its name, as the plugins op lists it", kind.as_str())))?;
                    if let Some(f) = preset.as_ref().filter(|f| f.trim().is_empty() || !is_contained_path(f)) {
                        return Err(OpError::Usage(format!("preset: {f:?} must be a file in the project directory (copy it there)")));
                    }
                    let mut o = open(allowed(&ctx.plugins)?, &ctx.dir, Wanted::Named { format: Some(format.into()), name }, preset.as_deref(), &BTreeMap::new())?;
                    (set, notes) = o.set(&params)?;
                    notes.extend(plugin_notes(&mut o, on_return)?);
                    let r = o.reference();
                    opened = Some((o, !set.is_empty()));
                    (Some(r), set.iter().map(|s| (s.id.to_string(), s.stored)).collect())
                } else {
                    if plugin.is_some() || preset.is_some() { return Err(OpError::Usage(format!("plugin and preset are for kinds vst3 and clap, not {}", kind.as_str()))); }
                    let mut params = check_params(kind, params)?;
                    // on a return the dry sound is in the main mix already
                    if on_return && matches!(kind, InsertKind::Reverb | InsertKind::Delay) { params.entry("mix".into()).or_insert(100.0); }
                    (None, params)
                };
                let what = on.name(p);
                let chain = on.inserts_mut(&mut next);
                if chain.len() >= MAX_INSERTS { return Err(OpError::Invalid(format!("{what} already has {MAX_INSERTS} inserts"))); }
                let id = match id {
                    Some(id) => {
                        if !is_valid_id(&id) { return Err(OpError::Usage(format!("id: {id:?} must match [a-z0-9_-]{{1,32}}"))); }
                        if chain.iter().any(|x| x.id == id) { return Err(OpError::Invalid(format!("{what} already has an insert {id:?}"))); }
                        id
                    }
                    None => {
                        let base = plugin.as_ref().map_or_else(|| kind.as_str().to_string(), |p| slug(&p.name));
                        let mut id = base.clone();
                        let mut n = 2;
                        while chain.iter().any(|x| x.id == id) { id = format!("{base}-{n}"); n += 1; }
                        id
                    }
                };
                let at = index.unwrap_or(chain.len()).min(chain.len());
                chain.insert(at, Insert { id: id.clone(), kind, plugin, preset, params, bypass });
                ("add", track, bus, id)
            }
            Args::Remove { track, bus, id } => {
                let on = Chain::find(p, track.as_deref(), bus.as_deref())?;
                let j = on.index_of(p, &id)?;
                on.inserts_mut(&mut next).remove(j);
                ("remove", track, bus, id)
            }
            Args::SetParam { track, bus, id, param, value } => {
                let on = Chain::find(p, track.as_deref(), bus.as_deref())?;
                let j = on.index_of(p, &id)?;
                let ins = &mut on.inserts_mut(&mut next)[j];
                let one = BTreeMap::from([(param, value)]);
                if ins.kind.is_plugin() {
                    let mut o = open_insert(ctx, ins)?;
                    (set, notes) = o.set(&one)?;
                    ins.params.extend(set.iter().map(|s| (s.id.to_string(), s.stored)));
                    opened = Some((o, true));
                } else {
                    ins.params.extend(check_params(ins.kind, one)?);
                }
                ("set_param", track, bus, id)
            }
            Args::Bypass { track, bus, id, bypass } => {
                let on = Chain::find(p, track.as_deref(), bus.as_deref())?;
                let j = on.index_of(p, &id)?;
                on.inserts_mut(&mut next)[j].bypass = bypass;
                ("bypass", track, bus, id)
            }
        };
        let insert = Chain::find(&next, track.as_deref(), bus.as_deref())?.inserts(&next).iter().find(|x| x.id == id).cloned();
        if bus.is_some() {
            if let Some((mut o, changed)) = opened { o.check_on_a_bus(changed)?; }
        }
        let params = insert.as_ref().map(|i| crate::builtins::param_info(insert_params(i.kind))).unwrap_or_default();
        Ok(Done::write(next, Report { action, track, bus, id, insert, params, set, notes }))
    }
}

#[cfg(test)]
mod tests {
    use super::slug;

    #[test]
    fn ids_from_plugin_names() {
        assert_eq!([slug("Valhalla Room"), slug("Pro-Q 3 (Stereo)"), slug("\u{97f3}"), slug("A very long plugin name of fifty letters")], ["valhalla-room", "pro-q-3-stereo", "plugin", "a-very-long-plugin-name-of-f"]);
        assert!(tapehand_project::is_valid_id(&slug("A very long plugin name of fifty letters")));
    }
}
