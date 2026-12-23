//! `set`: a value on a control address, static or timed (automation).

use tapehand_project::{AutoValue, Automation, Mono, Project, Role};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::address::{self, Chain, SetTarget};
use crate::plugins::ParamValue;
use crate::{Ctx, Done, Kind, Op, OpError};

pub struct Set;

fn value_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "description": "A number (dB for gains and levels, -1..1 for pan, parameter units), true/false (mute, bypass) or a name (role, mono). A plugin's parameter: a text as the plugin writes it, or 0..1.",
        "type": ["number", "boolean", "string"]
    })
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Control address, e.g. `ch/host/main/gain`, `mix/main/mute`, `ch/host/fx/bc1/p/drive`, `ducker/depth`.
    pub target: String,
    #[schemars(schema_with = "value_schema")]
    pub value: Value,
    /// Output (post-edit) time at which the value applies: makes an automation entry instead of a
    /// static change. Integer samples at 48 kHz or a time string.
    #[serde(default, with = "opt_time", skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "tapehand_project::opt_time_schema")]
    pub at: Option<u64>,
    /// With `at`: glide to the value over this many ms (gain and pan only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glide_ms: Option<f64>,
}

mod opt_time {
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(v: &Option<u64>, s: S) -> Result<S::Ok, S::Error> {
        match v { Some(v) => s.serialize_u64(*v), None => s.serialize_none() }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
        #[derive(Deserialize)]
        struct W(#[serde(with = "tapehand_project::time")] u64);
        Ok(Option::<W>::deserialize(d)?.map(|w| w.0))
    }
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Report {
    /// The canonical address.
    pub target: String,
    /// `static` (a project value) or `automation` (a timed entry).
    pub mode: &'static str,
    /// Static: the value before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<Value>,
    pub value: Value,
    /// A plugin's parameter: how the value reads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Automation: the output sample it applies at, and its index in timeline.automation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automation_index: Option<usize>,
}

fn number(v: &Value, what: &str) -> Result<f64, OpError> {
    match v {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()).ok_or_else(|| OpError::Usage(format!("{what}: {v} is not a finite number"))),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|x| x.is_finite()).ok_or_else(|| OpError::Usage(format!("{what} takes a number, not {s:?}"))),
        _ => Err(OpError::Usage(format!("{what} takes a number, not {v}"))),
    }
}

fn switch(v: &Value, what: &str) -> Result<bool, OpError> {
    match v {
        Value::Bool(b) => Ok(*b),
        Value::Number(n) if n.as_f64() == Some(0.0) => Ok(false),
        Value::Number(n) if n.as_f64() == Some(1.0) => Ok(true),
        Value::String(s) => match s.trim() {
            "true" | "on" | "1" => Ok(true),
            "false" | "off" | "0" => Ok(false),
            _ => Err(OpError::Usage(format!("{what} takes true or false, not {s:?}"))),
        },
        _ => Err(OpError::Usage(format!("{what} takes true or false, not {v}"))),
    }
}

fn name<T: serde::de::DeserializeOwned>(v: &Value, what: &str, names: &str) -> Result<T, OpError> {
    serde_json::from_value(v.clone()).map_err(|_| OpError::Usage(format!("{what} takes one of {names}, not {v}")))
}

/// A plugin's parameter.
fn set_plugin(ctx: &Ctx, p: &Project, c: Chain, j: usize, key: &str, v: &Value) -> Result<Done<Report>, OpError> {
    let addr = SetTarget::InsertParam(c, j, key.into()).address(p);
    let value: ParamValue = serde_json::from_value(v.clone()).map_err(|e| OpError::Usage(format!("{addr}: {e}")))?;
    let mut next = p.clone();
    let ins = &mut c.inserts_mut(&mut next)[j];
    let mut open = crate::plugins::open_insert(ctx, ins)?;
    let all = open.params()?;
    let (set, _) = open.set(&std::collections::BTreeMap::from([(key.to_string(), value)]))?;
    let s = &set[0];
    ins.params.insert(s.id.to_string(), s.stored);
    if matches!(c, Chain::Bus(_)) { crate::plugins::check_on_a_bus(ctx, ins)?; }
    // by number: a title may have a slash in it, and need not be the only one
    let target = SetTarget::InsertParam(c, j, s.id.to_string()).address(p);
    let before = all.iter().find(|x| x.id == s.id).map(|x| x.position(x.value).into());
    Ok(Done::write(next, Report { target, mode: "static", before, value: s.value.into(), text: Some(format!("{}: {}", s.title, s.text)), at: None, automation_index: None }))
}

impl Op for Set {
    const NAME: &'static str = "set";
    const DESCRIPTION: &'static str = "Set a value on a control address. Without at: changes the project's static value. With at (output time: samples at 48 kHz or \"1:02.5\"/\"12.5s\"): \
        adds an automation entry, optionally gliding over glide_ms (gain and pan only). \
        Targets: ch/<track>/main/gain (dB), ch/<track>/main/pan (-1..1), ch/<track>/main/mute (true/false), mix/main/gain (dB), mix/main/mute — these can be automated; \
        static only: ch/<track>/role (voice|music|sfx|other), ch/<track>/mono (none|left|right|sum), ch/<track>/fx/<insert>/p/<param> (insert parameter, its own units; a plugin's by title or number, see insert), \
        ch/<track>/fx/<insert>/bypass, ch/<track>/send/<bus>/level (dB), bus/<bus>/gain (dB), bus/<bus>/mute, bus/<bus>/fx/<insert>/p/<param> and .../bypass, ducker/<param> (depth dB 0..24, threshold dBFS, range, band_lo, band_hi, attack, hold, release ms).";
    const KIND: Kind = Kind::Write;
    type Args = Args;
    type Report = Report;

    fn run(ctx: &Ctx, p: &Project, a: Args) -> Result<Done<Report>, OpError> {
        let target = address::parse(p, &a.target)?;
        let addr = target.address(p);
        let mut next = p.clone();
        if let Some(at) = a.at {
            if !target.automatable() {
                return Err(OpError::Usage(format!("{addr} can't be automated (only channel gain / pan / mute and mix/main gain / mute); drop at for a static change")));
            }
            let glide = a.glide_ms.filter(|g| *g != 0.0);
            if let Some(g) = glide {
                if !g.is_finite() || g < 0.0 { return Err(OpError::Usage(format!("glide_ms: {g} must be 0 or more"))); }
            }
            let (value_db, value) = match target {
                SetTarget::TrackGain(_) | SetTarget::MasterGain => (Some(number(&a.value, &addr)?), None),
                SetTarget::TrackPan(_) => {
                    let v = number(&a.value, &addr)?;
                    if !(-1.0..=1.0).contains(&v) { return Err(OpError::Usage(format!("{addr}: {v} is outside -1..=1"))); }
                    (None, Some(AutoValue::Number(v)))
                }
                _ => {
                    if glide.is_some() { return Err(OpError::Usage(format!("{addr} can't glide (a mute is a step)"))); }
                    (None, Some(AutoValue::Bool(switch(&a.value, &addr)?)))
                }
            };
            let value_json = value_db.map(Value::from).unwrap_or_else(|| serde_json::to_value(value).expect("serializes"));
            next.timeline.automation.push(Automation { target: addr.clone(), at, value_db, value, glide_ms: glide });
            let index = next.timeline.automation.len() - 1;
            let report = Report { target: addr, mode: "automation", before: None, value: value_json, text: None, at: Some(at), automation_index: Some(index) };
            return Ok(Done::write(next, report));
        }
        if a.glide_ms.is_some() { return Err(OpError::Usage("glide_ms needs at (a glide is a timed change)".into())); }
        let v = &a.value;
        if let SetTarget::InsertParam(c, j, k) = &target {
            if c.inserts(p)[*j].kind.is_plugin() { return set_plugin(ctx, p, *c, *j, k, v); }
        }
        let (before, after): (Value, Value) = match &target {
            SetTarget::TrackGain(i) => { let t = &mut next.tracks[*i]; let b = t.gain_db; t.gain_db = number(v, &addr)?; (b.into(), t.gain_db.into()) }
            SetTarget::TrackPan(i) => { let t = &mut next.tracks[*i]; let b = t.pan; t.pan = number(v, &addr)?; (b.into(), t.pan.into()) }
            SetTarget::TrackMute(i) => { let t = &mut next.tracks[*i]; let b = t.mute; t.mute = switch(v, &addr)?; (b.into(), t.mute.into()) }
            SetTarget::TrackRole(i) => {
                let t = &mut next.tracks[*i];
                let b = serde_json::to_value(t.role).expect("serializes");
                t.role = name::<Role>(v, &addr, "voice, music, sfx, other")?;
                (b, serde_json::to_value(t.role).expect("serializes"))
            }
            SetTarget::TrackMono(i) => {
                let t = &mut next.tracks[*i];
                let b = serde_json::to_value(t.mono).expect("serializes");
                t.mono = name::<Mono>(v, &addr, "none, left, right, sum")?;
                (b, serde_json::to_value(t.mono).expect("serializes"))
            }
            SetTarget::InsertParam(c, j, k) => {
                let ins = &mut c.inserts_mut(&mut next)[*j];
                let spec = crate::builtins::find_param(crate::builtins::insert_params(ins.kind), k, ins.kind.as_str()).map_err(OpError::Usage)?;
                let x = number(v, &addr)?;
                crate::builtins::check_value(spec, x).map_err(|e| OpError::Usage(format!("{addr}: {e}")))?;
                let b = ins.params.get(k).copied().unwrap_or(spec.default as f64);
                ins.params.insert(k.clone(), x);
                (b.into(), x.into())
            }
            SetTarget::InsertBypass(c, j) => { let ins = &mut c.inserts_mut(&mut next)[*j]; let b = ins.bypass; ins.bypass = switch(v, &addr)?; (b.into(), ins.bypass.into()) }
            SetTarget::SendLevel(i, j) => { let s = &mut next.tracks[*i].sends[*j]; let b = s.level_db; s.level_db = number(v, &addr)?; (b.into(), s.level_db.into()) }
            SetTarget::MasterGain => { let m = &mut next.master; let b = m.gain_db; m.gain_db = number(v, &addr)?; (b.into(), m.gain_db.into()) }
            SetTarget::MasterMute => { let m = &mut next.master; let b = m.mute; m.mute = switch(v, &addr)?; (b.into(), m.mute.into()) }
            SetTarget::BusGain(i) => { let x = &mut next.buses[*i]; let b = x.gain_db; x.gain_db = number(v, &addr)?; (b.into(), x.gain_db.into()) }
            SetTarget::BusMute(i) => { let x = &mut next.buses[*i]; let b = x.mute; x.mute = switch(v, &addr)?; (b.into(), x.mute.into()) }
            SetTarget::Ducker(k) => {
                let spec = crate::builtins::find_param(crate::builtins::ducker_params(), k, "the ducker").map_err(OpError::Usage)?;
                let x = number(v, &addr)?;
                crate::builtins::check_value(spec, x).map_err(|e| OpError::Usage(format!("{addr}: {e}")))?;
                let b = next.master.ducker.get(k).copied().unwrap_or(spec.default as f64);
                next.master.ducker.insert(k.clone(), x);
                (b.into(), x.into())
            }
        };
        Ok(Done::write(next, Report { target: addr, mode: "static", before: Some(before), value: after, text: None, at: None, automation_index: None }))
    }
}
