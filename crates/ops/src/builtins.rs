//! The engine's built-in processors as the project sees them: one table from insert kind to
//! parameter specs and constructor, shared by the `insert` op, `set`, `info`, the render and the
//! op descriptions; the ducker's parameters; and the project rules that need the engine
//! ([check]). Plugins ([crate::plugins]) are none of these.
//!
//! Parameter values are in each processor's own units (dB, Hz, ms, 0..10 dial positions; switches
//! 0 or 1). The engine clamps silently, so out-of-range values are rejected here instead.

use std::collections::BTreeMap;
use std::sync::Arc;

use tapehand_engine::broadcast::{BroadcastStrip, BROADCAST_METERS, BROADCAST_PARAMS};
use tapehand_engine::compressor::{Compressor, COMPRESSOR_METERS, COMPRESSOR_PARAMS};
use tapehand_engine::delay::{Delay, DELAY_PARAMS};
use tapehand_engine::denoise::{VoiceClean, DENOISE_METERS, DENOISE_PARAMS};
use tapehand_engine::ducker::DUCKER_PARAMS;
use tapehand_engine::eq::{Eq, EQ_PARAMS};
use tapehand_engine::loudness::{LIM_CEILING_MAX_DBTP, LIM_CEILING_MIN_DBTP};
use tapehand_engine::tapehand_core::AudioEffect;
use tapehand_engine::params::{MeterBank, ParamBank, ParamSpec, Taper};
use tapehand_engine::reverb::{Reverb, REVERB_PARAMS};
use tapehand_project::{Insert, InsertKind, Project};
use schemars::JsonSchema;
use serde::Serialize;

/// The parameter specs of an insert kind (a plugin's parameters are its own: none here).
pub fn insert_params(kind: InsertKind) -> &'static [ParamSpec] {
    match kind {
        InsertKind::Broadcast => &BROADCAST_PARAMS,
        InsertKind::VoiceClean => &DENOISE_PARAMS,
        InsertKind::Eq => &EQ_PARAMS,
        InsertKind::Compressor => &COMPRESSOR_PARAMS,
        InsertKind::Reverb => &REVERB_PARAMS,
        InsertKind::Delay => &DELAY_PARAMS,
        InsertKind::Vst3 | InsertKind::Clap => &[],
    }
}

/// The voice ducker's parameter specs (`master.ducker`, `ducker/<id>` addresses).
pub fn ducker_params() -> &'static [ParamSpec] { &DUCKER_PARAMS }

/// The gain reduction of an effect: a meter bank and the slot in it that holds the reduction at
/// the end of the last block, in dB.
pub(crate) type Metered = (Arc<MeterBank>, usize);

/// Build the engine effect for a built-in insert, its parameters set (unknown ids were rejected by
/// [check]), and the meter of a kind that compresses.
pub(crate) fn make_metered(ins: &Insert) -> (Box<dyn AudioEffect>, Option<Metered>) {
    let p = bank(insert_params(ins.kind), &ins.params);
    match ins.kind {
        InsertKind::Broadcast => {
            let m = MeterBank::new(&BROADCAST_METERS);
            (Box::new(BroadcastStrip::new(p, m.clone())), Some((m, tapehand_engine::broadcast::m::GR_COMP)))
        }
        InsertKind::VoiceClean => (Box::new(VoiceClean::new(p, MeterBank::new(&DENOISE_METERS))), None),
        InsertKind::Eq => (Box::new(Eq::new(p)), None),
        InsertKind::Compressor => {
            let m = MeterBank::new(&COMPRESSOR_METERS);
            (Box::new(Compressor::new(p, m.clone())), Some((m, tapehand_engine::compressor::m::GR)))
        }
        InsertKind::Reverb => (Box::new(Reverb::new(p)), None),
        InsertKind::Delay => (Box::new(Delay::new(p)), None),
        InsertKind::Vst3 | InsertKind::Clap => unreachable!("a plugin is made by plugins::Session"),
    }
}

/// A built-in insert that delays the sound (compensated on a track, not on a bus).
pub(crate) fn has_latency(kind: InsertKind) -> bool { kind == InsertKind::VoiceClean }

/// Fixed variable-block latency of a built-in insert (in samples), as reported after
/// `AudioEffect::set_variable_blocks()`.
pub(crate) fn fixed_latency(kind: InsertKind) -> usize {
    match kind {
        InsertKind::VoiceClean => 2 * tapehand_engine::tapehand_core::BLOCK_FRAMES,
        _ => 0,
    }
}

/// The dry / wet mix of a reverb or delay, in percent (None: another kind).
pub(crate) fn effect_mix(ins: &Insert) -> Option<f64> {
    if !matches!(ins.kind, InsertKind::Reverb | InsertKind::Delay) { return None; }
    let default = insert_params(ins.kind).iter().find(|s| s.id == "mix").map(|s| s.default as f64);
    ins.params.get("mix").copied().or(default)
}

/// Seconds an insert goes on sounding after its input stops (to 60 dB down): reverb and delay.
pub(crate) fn ring_s(ins: &Insert) -> f64 {
    let p = || bank(insert_params(ins.kind), &ins.params);
    match ins.kind {
        _ if ins.bypass => 0.0,
        InsertKind::Reverb => tapehand_engine::reverb::ring_s(&p()),
        InsertKind::Delay => tapehand_engine::delay::ring_s(&p()),
        _ => 0.0,
    }
}

/// A parameter bank with these values set.
pub fn bank(specs: &'static [ParamSpec], values: &BTreeMap<String, f64>) -> Arc<ParamBank> {
    let b = ParamBank::new(specs);
    set_all(&b, values);
    b
}

/// Set every known value on a bank.
pub fn set_all(b: &ParamBank, values: &BTreeMap<String, f64>) {
    for (k, v) in values {
        if let Some(i) = b.index_of(k) { b.set(i, *v as f32); }
    }
}

/// Check one value against a spec: in range; a switch is 0 or 1.
pub fn check_value(s: &ParamSpec, v: f64) -> Result<(), String> {
    if !v.is_finite() { return Err(format!("{}: {v} is not finite", s.id)); }
    if s.taper == Taper::Toggle {
        if v != 0.0 && v != 1.0 { return Err(format!("{}: {v} must be 0 (off) or 1 (on)", s.id)); }
    } else if v < s.min as f64 || v > s.max as f64 {
        return Err(format!("{}: {v} is outside {}..={}", s.id, s.min, s.max));
    }
    Ok(())
}

/// Find a parameter by id, or say which there are.
pub fn find_param(specs: &'static [ParamSpec], id: &str, what: &str) -> Result<&'static ParamSpec, String> {
    specs.iter().find(|s| s.id == id).ok_or_else(|| {
        let ids: Vec<&str> = specs.iter().map(|s| s.id).collect();
        format!("{what} has no parameter {id:?} (parameters: {})", ids.join(", "))
    })
}

/// An insert's parameters, checked. (A plugin's are only known once it is loaded.)
fn check_insert(ins: &Insert, at: &str, bad: &mut Vec<String>) {
    if !ins.kind.is_plugin() { check_map(insert_params(ins.kind), &ins.params, &format!("{at}.params"), ins.kind.as_str(), bad); }
}

fn check_map(specs: &'static [ParamSpec], values: &BTreeMap<String, f64>, at: &str, what: &str, bad: &mut Vec<String>) {
    for (k, v) in values {
        match find_param(specs, k, what) {
            Ok(s) => {
                if let Err(e) = check_value(s, *v) { bad.push(format!("{at}.{e}")); }
            }
            Err(e) => bad.push(format!("{at}: {e}")),
        }
    }
}

/// The project rules that need the engine: insert and ducker parameter names and ranges, the
/// limiter ceiling range, no latency on a bus. One message per problem.
pub fn check(p: &Project) -> Vec<String> {
    let mut bad = Vec::new();
    for (i, t) in p.tracks.iter().enumerate() {
        for (j, ins) in t.inserts.iter().enumerate() {
            check_insert(ins, &format!("tracks[{i}].inserts[{j}]"), &mut bad);
        }
    }
    for (i, b) in p.buses.iter().enumerate() {
        for (j, ins) in b.inserts.iter().enumerate() {
            let at = format!("buses[{i}].inserts[{j}]");
            check_insert(ins, &at, &mut bad);
            if has_latency(ins.kind) { bad.push(format!("{at}: {} delays the sound, which is not compensated on a bus: put it on the tracks", ins.kind.as_str())); }
        }
    }
    check_map(ducker_params(), &p.master.ducker, "master.ducker", "the ducker", &mut bad);
    if let Some(l) = &p.master.limiter {
        let (lo, hi) = (LIM_CEILING_MIN_DBTP as f64, LIM_CEILING_MAX_DBTP as f64);
        if !(lo..=hi).contains(&l.ceiling_dbtp) {
            bad.push(format!("master.limiter.ceiling_dbtp: {} is outside {lo}..={hi}", l.ceiling_dbtp));
        }
    }
    bad
}

/// A parameter as `info` and `schema` describe it.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct ParamInfo {
    pub id: &'static str,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    /// A switch: 0 (off) or 1 (on).
    pub switch: bool,
}

/// Every parameter of a spec table.
pub fn param_info(specs: &'static [ParamSpec]) -> Vec<ParamInfo> {
    specs.iter().map(|s| ParamInfo { id: s.id, min: s.min, max: s.max, default: s.default, switch: s.taper == Taper::Toggle }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_insert_op_names_every_parameter() {
        let text = <crate::ops::insert::InsertOp as crate::Op>::DESCRIPTION;
        for kind in InsertKind::BUILT_IN {
            assert!(text.contains(kind.as_str()), "{}", kind.as_str());
            for s in insert_params(kind) {
                // the three bells are described once
                let id = s.id.replace("bell2", "bell1").replace("bell3", "bell1");
                assert!(text.contains(&id), "{} {id} is not in the op's description", kind.as_str());
                assert!(check_value(s, s.default as f64).is_ok() && s.min < s.max, "{} {}", kind.as_str(), s.id);
            }
        }
    }

    /// [has_latency] and [fixed_latency] say what the effects report themselves.
    #[test]
    fn latency_is_known_by_kind() {
        for kind in InsertKind::BUILT_IN {
            let mut fx = make_metered(&Insert { id: "x".into(), kind, plugin: None, preset: None, params: BTreeMap::new(), bypass: false }).0;
            assert_eq!(fx.latency_samples() > 0, has_latency(kind), "{}", kind.as_str());
            fx.set_variable_blocks();
            assert_eq!(fx.latency_samples() as usize, fixed_latency(kind), "{}", kind.as_str());
        }
    }

    #[test]
    fn check_names_and_ranges() {
        let mut p = Project::new();
        p.master.ducker.insert("depth".into(), 30.0);
        p.master.ducker.insert("bogus".into(), 1.0);
        p.master.ducker.insert("enabled".into(), 0.5);
        p.master.limiter = Some(tapehand_project::Limiter { ceiling_dbtp: 0.0 });
        let bad = check(&p).join("\n");
        for needle in ["master.ducker.depth: 30 is outside 0..=24", "no parameter \"bogus\"", "enabled: 0.5 must be 0", "ceiling_dbtp: 0 is outside"] {
            assert!(bad.contains(needle), "missing {needle:?} in\n{bad}");
        }
    }
}
