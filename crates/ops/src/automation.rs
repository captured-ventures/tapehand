//! Project automation (`timeline.automation`) -> scheduled engine commands.
//!
//! Targets use the public address grammar (`tapehand_addr::Address::parse_public`): the channel
//! slot is a project track id, resolved here to the engine channel the renderer gave that track.
//! Supported (spec §6.3; `tapeh set --at` writes these, other `set` targets are static only):
//!
//! | target                         | value                   | glide_ms              | command            |
//! |--------------------------------|-------------------------|-----------------------|--------------------|
//! | `ch/<id>/main/gain`            | `value_db`              | > 0: per-sample glide | `Glide` / `SetGain` |
//! | `ch/<id>/main/pan` (`monitor`) | `value` -1..=1          | > 0: linear glide     | `Glide` / `SetPan`  |
//! | `ch/<id>/main/mute`            | `value` true / false    | not allowed           | `SetMute`           |
//! | `mix/main/gain`                | `value_db`              | > 0: per-sample glide | `BusGlide` / `MasterGain` |
//! | `mix/main/mute`                | `value` true / false    | not allowed           | `MasterMute`        |
//!
//! `at` is an output (post-edit) sample; a change without a glide is a step at exactly `at`, a
//! glide starts there and lands on the value at `at + glide - 1` (glide length rounded to whole
//! samples, `tapehand_timeline::ms_to_samples`).

use std::collections::HashMap;

use tapehand_addr::{Address, BusParam, ChParam, Mix, ResolveCtx, Target};
use tapehand_engine::tapehand_core::db_to_gain;
use tapehand_engine::{BusId, ChannelId, Command, GlideParam};
use tapehand_project::{AutoValue, Automation};

/// Resolves public addresses against the project's tracks.
struct Tracks<'a>(&'a HashMap<String, ChannelId>);

impl ResolveCtx for Tracks<'_> {
    fn channel_at(&self, _pos: usize) -> Option<u64> { None }
    fn selected_channel(&self) -> Option<u64> { None }
    fn focus(&self) -> Mix { Mix::Stream }
    fn bank_strip(&self, _group: &str, _strip: usize) -> Option<u64> { None }
    fn track(&self, id: &str) -> Option<u64> { self.0.get(id).map(|c| c.0 as u64) }
}

/// One automation entry as a command at an output frame, or what is wrong with it.
pub fn compile(a: &Automation, tracks: &HashMap<String, ChannelId>) -> Result<(usize, Command), String> {
    let addr = Address::parse_public(&a.target).map_err(|e| format!("target {:?}: {e}", a.target))?;
    let target = addr.resolve(&Tracks(tracks)).ok_or_else(|| match &addr.ch {
        Some(tapehand_addr::ChRef::Track(id)) => format!("target {:?}: no track {id:?} in this project", a.target),
        _ => format!("target {:?} does not resolve", a.target),
    })?;
    let glide = a.glide_ms.map(tapehand_timeline::ms_to_samples).unwrap_or(0);
    let frames = u32::try_from(glide).map_err(|_| format!("glide_ms {:?} is too long", a.glide_ms))?;
    let no_glide = |what: &str| if frames > 0 { Err(format!("{what} can't glide (glide_ms must be 0 or absent)")) } else { Ok(()) };
    let db = || a.value_db.ok_or_else(|| format!("target {:?} takes value_db (a gain in dB)", a.target));
    let switch = || match a.value {
        Some(AutoValue::Bool(b)) => Ok(b),
        _ => Err(format!("target {:?} takes value true or false", a.target)),
    };
    let at = usize::try_from(a.at).map_err(|_| format!("at {} is too large", a.at))?;
    let cmd = match target {
        Target::Ch(uid, ChParam::Gain(Mix::Stream)) => {
            let ch = ChannelId(uid as u32);
            let g = db_to_gain(db()? as f32);
            if frames > 0 { Command::Glide { ch, bus: BusId::STREAM, param: GlideParam::Gain, target: g, frames } } else { Command::SetGain(ch, g) }
        }
        // one pan per channel, reachable through either mix
        Target::Ch(uid, ChParam::Pan(_)) => {
            let ch = ChannelId(uid as u32);
            let p = match a.value {
                Some(AutoValue::Number(p)) if (-1.0..=1.0).contains(&p) => p as f32,
                _ => return Err(format!("target {:?} takes value -1..=1 (pan)", a.target)),
            };
            if frames > 0 { Command::Glide { ch, bus: BusId::STREAM, param: GlideParam::Pan, target: p, frames } } else { Command::SetPan(ch, p) }
        }
        Target::Ch(uid, ChParam::Mute(Mix::Stream)) => {
            no_glide("mute")?;
            Command::SetMute(ChannelId(uid as u32), switch()?)
        }
        Target::MixBus(Mix::Stream, BusParam::Gain) => {
            let g = db_to_gain(db()? as f32);
            if frames > 0 { Command::BusGlide { bus: BusId::STREAM, target: g, frames } } else { Command::MasterGain(g) }
        }
        Target::MixBus(Mix::Stream, BusParam::Mute) => {
            no_glide("mute")?;
            Command::MasterMute(switch()?)
        }
        _ => return Err(format!("target {:?} is not supported in automation yet (channel gain / pan / mute and mix/main gain / mute are)", a.target)),
    };
    // a dB value on a switch / pan target, or a switch on a gain target, is a mistake
    if a.value_db.is_some() && !matches!(cmd, Command::SetGain(..) | Command::MasterGain(_) | Command::BusGlide { .. } | Command::Glide { param: GlideParam::Gain, .. }) {
        return Err(format!("target {:?} takes value, not value_db", a.target));
    }
    Ok((at, cmd))
}
