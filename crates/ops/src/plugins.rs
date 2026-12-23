//! Plugin inserts (`kind: vst3`, `kind: clap`): finding, setting and running installed plugins.
//!
//! The crate `tapehand-plugins` runs each plugin in a process of its own; here is what the ops
//! make of it. [Ctx::plugins] says whether plugins may run at all: they are other people's native
//! code, so nothing runs them unless the caller hands them over (`tapeh` does; `tapeh mcp` and
//! `tapeh auto` only with `--plugins`).
//!
//! A [Session] belongs to one loaded project ([crate::render::Loaded]). Every render of it makes
//! its effects there ([Session::make]), starting each plugin afresh, so the passes of a loudness
//! target hear the same. A plugin that fails while it runs can't stop the engine: its insert goes
//! silent, and [Session::check] turns the fault into an error after the pass, so no half-broken
//! render is ever written.
//!
//! A bypassed plugin insert is not loaded: a project can be rendered without a plugin that is
//! missing by bypassing it.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use tapehand_engine::tapehand_core::{AudioEffect, MAX_BLOCK_FRAMES};
use tapehand_plugins::proto::{self, Param, Reply, Request};
use tapehand_plugins::reading::{differs, with_units};
use tapehand_plugins::{Format, Host, Installed, Plugins, Wanted};
use tapehand_project::{plugin_param_id, resolve, Insert, InsertKind, PluginRef};
use schemars::JsonSchema;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::builtins::Metered;
use crate::{Ctx, OpError};

const RATE: u32 = tapehand_wavio::SAMPLE_RATE;

/// How long a reverb or delay that doesn't say how long it rings is taken to.
const GUESSED_RING_S: f64 = 3.0;

impl From<tapehand_plugins::Error> for OpError {
    fn from(e: tapehand_plugins::Error) -> Self { OpError::Invalid(e.0) }
}

/// A plugin format, as an op argument and in reports: also the kind of its inserts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    Vst3,
    Clap,
}
impl PluginKind {
    /// That of an insert; None for tapeh's own effects.
    pub fn of(kind: InsertKind) -> Option<Self> { match kind { InsertKind::Vst3 => Some(Self::Vst3), InsertKind::Clap => Some(Self::Clap), _ => None } }
}
impl From<PluginKind> for Format {
    fn from(k: PluginKind) -> Self { match k { PluginKind::Vst3 => Format::Vst3, PluginKind::Clap => Format::Clap } }
}
impl From<Format> for PluginKind {
    fn from(f: Format) -> Self { match f { Format::Vst3 => Self::Vst3, Format::Clap => Self::Clap } }
}

/// The plugins, if they may run here.
pub(crate) fn allowed(plugins: &Option<Plugins>) -> Result<&Plugins, OpError> {
    plugins.as_ref().ok_or_else(|| OpError::Invalid("plugins are off here: they are other people's programs, so tapeh mcp and tapeh auto run them only when started with --plugins".into()))
}

/// Whose chain an insert is on, for messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum On<'a> {
    Track(&'a str),
    Bus(&'a str),
}
impl fmt::Display for On<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self { On::Track(id) => write!(f, "track {id:?}"), On::Bus(id) => write!(f, "bus {id:?}") }
    }
}

/// A value for an insert parameter: a number, or for a plugin also a text it understands.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ParamValue {
    Number(f64),
    Text(String),
}
impl<'de> Deserialize<'de> for ParamValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match Value::deserialize(d)? {
            Value::Number(n) => n.as_f64().map(ParamValue::Number).ok_or_else(|| D::Error::custom("not a number")),
            Value::String(s) => Ok(ParamValue::Text(s)),
            v => Err(D::Error::custom(format!("a parameter takes a number (a plugin's also a text), not {v}"))),
        }
    }
}
impl JsonSchema for ParamValue {
    fn schema_name() -> std::borrow::Cow<'static, str> { "ParamValue".into() }
    fn inline_schema() -> bool { true }
    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({ "type": ["number", "string"], "description": "A number in the parameter's units. For a plugin: a text as it shows it (\"-6 dB\", \"2.5 s\", \"Hall\"), or a number 0..1, the position of the knob." })
    }
}

/// A plugin loaded, with a preset and values set.
pub(crate) struct Open {
    host: Host,
    pub found: Installed,
    pub loaded: proto::Loaded,
}

pub(crate) fn open(plugins: &Plugins, dir: &Path, wanted: Wanted, preset: Option<&str>, params: &BTreeMap<String, f64>) -> Result<Open, OpError> {
    let preset = preset.map(|f| resolve(dir, f));
    if let Some(p) = preset.as_ref().filter(|p| !p.is_file()) { return Err(OpError::Io(format!("preset: there is no file {}", p.display()))); }
    let (found, kept) = plugins.find_and_host(wanted)?;
    let mut host = match kept {
        Some(mut h) => { h.set_name(&found.class.name); h }
        None => Host::start(&plugins.host_exe()?, &found.class.name)?,
    };
    let loaded = host.load(&Request::Load {
        file: found.file.clone(),
        class: found.class.id.clone(),
        sample_rate: RATE,
        max_block: MAX_BLOCK_FRAMES as u32,
        preset,
        params: params.iter().filter_map(|(k, v)| Some((plugin_param_id(k)?, *v))).collect(),
    })?;
    Ok(Open { host, found, loaded })
}

/// The plugin of an insert, as it is set in the project.
pub(crate) fn open_insert(ctx: &Ctx, ins: &Insert) -> Result<Open, OpError> {
    let (pl, kind) = ins.plugin.as_ref().zip(PluginKind::of(ins.kind)).ok_or_else(|| OpError::Invalid(format!("insert {:?} names no plugin", ins.id)))?;
    open(allowed(&ctx.plugins)?, &ctx.dir, Wanted::Id { format: kind.into(), id: &pl.id, name: &pl.name, file: &pl.file }, ins.preset.as_deref(), &ins.params)
}

/// A parameter that was set, and how it reads now.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct SetParam {
    /// Its number, the key in the project's `params`.
    pub id: u32,
    pub title: String,
    /// The position of the knob, 0..=1.
    pub value: f64,
    /// What the plugin shows for it.
    pub text: String,
    /// What the project keeps: the position for VST3, the value itself for CLAP.
    #[serde(skip)]
    pub stored: f64,
    /// The position of the knob before setting it, 0..=1.
    #[serde(skip)]
    pub before: f64,
}

impl Open {
    /// Shown parameter metadata and values without formatted texts or scales.
    pub fn params_brief(&mut self) -> Result<Vec<Param>, OpError> {
        self.params_of(Vec::new(), false, false)
    }

    /// Selected parameters (or all shown when `ids` is empty), with optional scale and text.
    pub fn params_of(&mut self, ids: Vec<u32>, scale: bool, text: bool) -> Result<Vec<Param>, OpError> {
        match self.host.ask(&Request::ParamsOf { ids, scale, text })? {
            Reply::Params { params } => Ok(params),
            r => Err(OpError::Invalid(format!("the plugin {}: an unexpected answer ({r:?})", self.name()))),
        }
    }

    /// Restart the loaded plugin to settle latency after `set`, and return its latency in samples.
    pub fn recheck_latency(&mut self) -> Result<u32, OpError> {
        match self.host.ask(&Request::Latency)? {
            Reply::Latency { latency } => Ok(latency),
            r => Err(OpError::Invalid(format!("the plugin {}: an unexpected answer ({r:?})", self.name()))),
        }
    }

    /// Refuse a plugin that adds latency when placed on a bus, reusing this loaded helper.
    pub fn check_on_a_bus(&mut self, params_changed: bool) -> Result<(), OpError> {
        let latency = if params_changed { self.recheck_latency()? } else { self.loaded.latency };
        if latency > 0 { return Err(OpError::Invalid(late_on_a_bus(self.name(), latency))); }
        Ok(())
    }

    pub fn name(&self) -> &str { &self.found.class.name }

    /// What the project records of it.
    pub fn reference(&self) -> PluginRef {
        let c = &self.found.class;
        let file = if tapehand_plugins::names(&self.found.file, &c.name) { None } else { self.found.file.file_name() };
        PluginRef { id: c.id.clone(), name: c.name.clone(), vendor: c.vendor.clone(), version: c.version.clone(), file: file.map(|f| f.to_string_lossy().into_owned()).unwrap_or_default() }
    }

    /// Fetch scale for one parameter only when formatting a usage error.
    fn reads_of(&mut self, p: &Param) -> String {
        self.params_of(vec![p.id], true, false).ok().and_then(|mut v| v.pop()).map(|full| reads(&full)).unwrap_or_else(|| reads(p))
    }

    /// Set parameters by number or title. The values, how they read, and what the user should
    /// look at.
    pub fn set(&mut self, values: &BTreeMap<String, ParamValue>) -> Result<(Vec<SetParam>, Vec<String>), OpError> {
        if values.is_empty() { return Ok((Vec::new(), Vec::new())); }
        let all = self.params_brief()?;
        let mut set: Vec<(u32, f64, f64)> = Vec::new();
        let mut asked: Vec<(u32, &str)> = Vec::new();
        for (key, v) in values {
            let p = match find_brief(&all, key, self.name()) {
                Ok(p) => p,
                Err(FindErr::Usage(e)) => return Err(e),
                Err(FindErr::Ambiguous(total, ids)) => {
                    let detailed = self.params_of(ids, false, true)?;
                    let list: Vec<String> = detailed.iter().map(|p| format!("{} (reads {:?})", p.id, reading(p))).collect();
                    return Err(OpError::Usage(format!("{} has {total} parameters called {:?}: use the number, one of {}", self.name(), key.trim(), list.join(", "))));
                }
            };
            if set.iter().any(|(id, _, _)| *id == p.id) { return Err(OpError::Usage(format!("{:?} is set twice (by number and by title)", p.title))); }
            let at = match v {
                ParamValue::Number(x) if (0.0..=1.0).contains(x) => p.value_at(*x),
                ParamValue::Number(x) => {
                    let r = self.reads_of(p);
                    return Err(OpError::Usage(format!(
                        "{:?}: {x} is outside 0..=1. A number is the position of the knob; give the value itself as a quoted text, as the plugin writes it ({r})", p.title)));
                }
                ParamValue::Text(t) => match self.host.ask(&Request::Parse { param: p.id, text: t.trim().into() })? {
                    Reply::Parsed { value: Some(x) } => { asked.push((p.id, t)); x }
                    _ => {
                        let r = self.reads_of(p);
                        return Err(OpError::Usage(format!("{:?}: the plugin can't be set to {t:?}. Write a value as it does ({r}), or give the knob's position, 0..=1", p.title)));
                    }
                },
            };
            set.push((p.id, at, p.position(p.value)));
        }
        let req_params: Vec<(u32, f64)> = set.iter().map(|&(id, at, _)| (id, at)).collect();
        let now = match self.host.ask(&Request::Set { params: req_params })? {
            Reply::Params { params } => params,
            r => return Err(OpError::Invalid(format!("the plugin {}: an unexpected answer ({r:?})", self.name()))),
        };
        let mut notes = Vec::new();
        let done = set.iter().filter_map(|&(id, at, before)| {
            let p = now.iter().find(|p| p.id == id)?;
            // text goes through the plugin's own parser, and some are careless
            if let Some((_, t)) = asked.iter().find(|(i, _)| *i == id) {
                if differs(t, &p.text) { notes.push(format!("{:?}: asked for {t:?}, reads {:?} now", p.title, reading(p))); }
            }
            Some(SetParam { id, title: p.title.clone(), value: p.position(at), text: reading(p), stored: at, before })
        }).collect();
        Ok((done, notes))
    }
}

/// A parameter's value with its units.
pub(crate) fn reading(p: &Param) -> String { with_units(&p.text, &p.units) }

/// How the positions of a parameter read, for messages.
fn reads(p: &Param) -> String {
    let n = p.scale.len();
    if n < 2 || p.scale.iter().all(String::is_empty) { return "it doesn't say how its values read".into(); }
    let list: Vec<String> = p.scale.iter().enumerate().map(|(i, t)| format!("{} is {:?}", (i as f64 / (n - 1) as f64 * 1000.0).round() / 1000.0, with_units(t, &p.units))).collect();
    list.join(", ")
}

enum FindErr {
    Usage(OpError),
    Ambiguous(usize, Vec<u32>),
}

/// The parameter a key means: its number, or its title whatever the case.
fn find_brief<'a>(params: &'a [Param], key: &str, plugin: &str) -> Result<&'a Param, FindErr> {
    let key = key.trim();
    if let Some(p) = plugin_param_id(key).and_then(|id| params.iter().find(|p| p.id == id)) { return Ok(p); }
    let same: Vec<&Param> = params.iter().filter(|p| p.title.trim().eq_ignore_ascii_case(key)).collect();
    match same.as_slice() {
        [one] => Ok(one),
        [] => {
            let low = key.to_lowercase();
            let mut like: Vec<&Param> = params.iter().filter(|p| low.split_whitespace().any(|w| p.title.to_lowercase().contains(w))).collect();
            let what = if like.is_empty() { like = params.iter().collect(); "it has" } else { "like it:" };
            let more = like.len().saturating_sub(12);
            let list: Vec<String> = like.iter().take(12).map(|p| format!("{:?}", p.title)).collect();
            Err(FindErr::Usage(OpError::Usage(format!("{plugin} has no parameter {key:?} ({what} {}{}; the plugins op lists all {})", list.join(", "), if more > 0 { format!(" and {more} more") } else { String::new() }, params.len()))))
        }
        many => Err(FindErr::Ambiguous(many.len(), many.iter().take(12).map(|p| p.id).collect())),
    }
}

#[cfg(test)]
fn find<'a>(params: &'a [Param], key: &str, plugin: &str) -> Result<&'a Param, OpError> {
    match find_brief(params, key, plugin) {
        Ok(p) => Ok(p),
        Err(FindErr::Usage(e)) => Err(e),
        Err(FindErr::Ambiguous(total, ids)) => {
            let list: Vec<String> = ids.iter().filter_map(|id| params.iter().find(|p| p.id == *id)).map(|p| format!("{} (reads {:?})", p.id, reading(p))).collect();
            Err(OpError::Usage(format!("{plugin} has {total} parameters called {:?}: use the number, one of {}", key.trim(), list.join(", "))))
        }
    }
}

/// A plugin that ran in a render.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct PluginUse {
    /// The track it is on, or `bus`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bus: Option<String>,
    /// The insert's id.
    pub insert: String,
    pub kind: PluginKind,
    pub name: String,
    pub vendor: String,
    pub version: String,
    /// Samples it delays the sound (compensated).
    pub latency: u32,
    #[serde(skip)]
    ring: Ring,
}

/// How long something goes on sounding after its input stops.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Ring {
    pub seconds: f64,
    /// The plugin doesn't say.
    pub guess: bool,
}

/// What a plugin says of its tail, or a guess for one whose kind rings.
fn ring_of(l: &proto::Loaded) -> Ring {
    match l.tail {
        Some(n) if n > 0 => Ring { seconds: n as f64 / RATE as f64, guess: false },
        _ if ["reverb", "delay"].iter().any(|k| l.class.categories.to_lowercase().contains(k)) => Ring { seconds: GUESSED_RING_S, guess: true },
        _ => Ring::default(),
    }
}

#[derive(Default)]
struct State {
    used: Vec<PluginUse>,
    notes: Vec<String>,
    /// Why a plugin stopped working, in the order it happened.
    faults: Vec<String>,
}

fn lock(s: &Mutex<State>) -> MutexGuard<'_, State> { s.lock().unwrap_or_else(|e| e.into_inner()) }

/// The note on whatever went through a plugin.
pub(crate) const RAN: &str = "this went through plugins: unlike tapeh's own effects they may give slightly different samples in another run or on another computer";

/// The plugins of a loaded project.
pub(crate) struct Session {
    ctx: Ctx,
    state: Arc<Mutex<State>>,
}

impl Session {
    pub fn new(ctx: &Ctx) -> Self { Self { ctx: ctx.clone(), state: Arc::default() } }

    /// The effect of an insert, and the meter of one that compresses.
    pub fn make(&self, on: On, ins: &Insert) -> Result<(Box<dyn AudioEffect>, Option<Metered>), OpError> {
        let Some(kind) = PluginKind::of(ins.kind) else { return Ok(crate::builtins::make_metered(ins)) };
        if ins.bypass { return Ok((Box::new(Through), None)); }
        let at = format!("{on}, insert {:?}", ins.id);
        let o = open_insert(&self.ctx, ins).map_err(|e| e.at(&at))?;
        let class = &o.loaded.class;
        if o.loaded.latency > 0 && matches!(on, On::Bus(_)) { return Err(OpError::Invalid(format!("{at}: {}", late_on_a_bus(&class.name, o.loaded.latency)))); }
        let mut s = lock(&self.state);
        let (track, bus) = match on { On::Track(id) => (Some(id.to_string()), None), On::Bus(id) => (None, Some(id.to_string())) };
        if !s.used.iter().any(|u| u.track == track && u.bus == bus && u.insert == ins.id) {
            let was = ins.plugin.as_ref().map_or("", |p| p.version.as_str());
            if !was.is_empty() && was != class.version {
                s.notes.push(format!("{at}: {} is version {} here and was {was} when it was added, so it may sound different", class.name, class.version));
            }
            s.notes.extend(o.loaded.notes.iter().map(|n| format!("{at}: {}: {n}", class.name)));
            s.used.push(PluginUse {
                track, bus, insert: ins.id.clone(), kind, name: class.name.clone(), vendor: class.vendor.clone(), version: class.version.clone(),
                latency: o.loaded.latency, ring: ring_of(&o.loaded),
            });
        }
        Ok((Box::new(PluginEffect { host: o.host, latency: o.loaded.latency, at, state: self.state.clone(), failed: false }), None))
    }

    /// The first thing that went wrong in a plugin while it ran.
    pub fn check(&self) -> Result<(), OpError> {
        match lock(&self.state).faults.first() { Some(f) => Err(OpError::Invalid(f.clone())), None => Ok(()) }
    }

    pub fn used(&self) -> Vec<PluginUse> { lock(&self.state).used.clone() }

    /// What to know about the plugins that ran.
    pub fn notes(&self) -> Vec<String> {
        let s = lock(&self.state);
        let mut notes = s.notes.clone();
        if !s.used.is_empty() { notes.push(RAN.into()); }
        notes
    }

    fn of(&self, on: On, ins: &Insert) -> Option<PluginUse> {
        lock(&self.state).used.iter().find(|u| u.insert == ins.id && match on { On::Track(id) => u.track.as_deref() == Some(id), On::Bus(id) => u.bus.as_deref() == Some(id) }).cloned()
    }

    /// Does this insert delay the sound? (A plugin: known once it ran.)
    pub fn delays(&self, on: On, ins: &Insert) -> bool { crate::builtins::has_latency(ins.kind) || self.of(on, ins).is_some_and(|u| u.latency > 0) }

    /// How long this insert goes on sounding. (A plugin: known once it ran.)
    pub fn ring(&self, on: On, ins: &Insert) -> Ring {
        if ins.bypass { return Ring::default(); }
        if !ins.kind.is_plugin() { return Ring { seconds: crate::builtins::ring_s(ins), guess: false }; }
        self.of(on, ins).map(|u| u.ring).unwrap_or_default()
    }
}

/// Why a plugin can't be on a bus.
fn late_on_a_bus(name: &str, latency: u32) -> String {
    format!("{name} delays the sound by {latency} samples, which is not compensated on a bus: put it on the tracks")
}

/// A bypassed plugin.
struct Through;
impl AudioEffect for Through {
    fn process(&mut self, _: &mut [f32], _: &mut [f32]) {}
}

/// A plugin in the engine.
struct PluginEffect {
    host: Host,
    latency: u32,
    at: String,
    state: Arc<Mutex<State>>,
    failed: bool,
}

impl AudioEffect for PluginEffect {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        if !self.failed {
            match self.host.process(left, right) {
                Ok(()) => return,
                Err(e) => {
                    self.failed = true;
                    lock(&self.state).faults.push(format!("{}: {e}", self.at));
                }
            }
        }
        left.fill(0.0);
        right.fill(0.0);
    }
    fn latency_samples(&self) -> u32 { self.latency }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameters_by_number_or_title() {
        let p = |id, title: &str| Param { id, title: title.into(), text: "1".into(), ..Default::default() };
        let all = [p(1, "Decay"), p(2, "Mix"), p(3, "Gain"), p(4, "Gain"), p(7, "1")];
        let get = |k: &str| find(&all, k, "Room").map(|p| p.id);
        assert_eq!((get("2").unwrap(), get("decay ").unwrap(), get("1").unwrap()), (2, 1, 1), "a number is an id first");
        let e = |k: &str| get(k).unwrap_err().to_string();
        assert!(e("Gain").contains("2 parameters") && e("Gain").contains("3 (reads \"1\"), 4 (reads \"1\")"), "{}", e("Gain"));
        assert!(e("Decay time").contains("like it: \"Decay\"") && e("9").contains("it has \"Decay\", \"Mix\""), "{}", e("9"));
    }
}
