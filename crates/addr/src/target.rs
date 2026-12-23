//! Durable control targets, their text form, runtime aliases, values and value specs.
//!
//! Two grammars share one set of targets:
//!
//! - **Public** ([Address::parse_public]; CLI, MCP and project files, spec §6.3): the channel slot
//!   is a project **track id** `[a-z0-9_-]{1,32}` ([is_valid_track_id]), e.g. `ch/host/main/gain`,
//!   `ch/bed/main/mute`. A track id is always a name, even when it looks like hex (`bed`, `add`):
//!   it becomes a [ChRef::Track], resolved to an engine uid through [ResolveCtx::track]. Runtime
//!   aliases (`#3`, `sel`, `bank:`, `focus`) are not part of it.
//! - **Internal** ([Address::parse], [Target]'s `FromStr` / `Display`, what the upstream
//!   persisted): the channel slot is a uid in lowercase hex, plus the runtime aliases below.
//!
//! The main mix is written `main` (the upstream's `stream`; `stream` still parses as an alias
//! and prints as `main`). Concrete internal text forms:
//!
//! | text                               | target                                   |
//! |------------------------------------|------------------------------------------|
//! | ch/9f3a/main/gain (pan, mute)      | Ch(0x9f3a, Gain(Stream)) ...             |
//! | ch/9f3a/mic, .../duck, .../cue     | Ch(uid, Mic / Duck / Cue)                |
//! | ch/9f3a/fx/77/bypass               | InsBypass(0x9f3a, 0x77)                  |
//! | ch/9f3a/fx/77/p/drive              | InsParam(.., Builtin("drive"))           |
//! | ch/9f3a/fx/77/vst/12               | InsParam(.., Vst3(12)) (decimal param id)|
//! | mix/main/gain, mute, ducker        | MixBus(Stream, Gain / Mute / DuckerEnable)|
//! | ui/mix_focus                       | Ui(MixFocus)                             |
//! | ducker/depth                       | Ducker("depth")                          |
//! | snap/2a/recall, snap/2a/store      | Snapshot(Recall / Store, 0x2a)           |
//! | ndi/enable                         | Ndi(Enable)                              |
//!
//! Runtime aliases ([Address] only, resolved against a [ResolveCtx], never persisted as
//! concrete targets): in the channel slot `#3` (1-based strip position), `sel` (selected
//! channel); the prefix `bank:<group>/strip/<n>` in place of `ch/<x>`; and `focus` in any mix
//! slot (the current mix focus), e.g. `ch/#3/focus/gain`, `mix/focus/mute`.
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tapehand_engine::ducker::DUCKER_PARAMS;
use tapehand_engine::params::{ParamSpec, Taper};

use crate::fader;

// ------------------------------------------------------------------------------------------ Mix

/// A mix (output bus). Stream = the main mix (the engine's `BusId::STREAM`). Its text form is
/// `main` (docs/specs/tapehand.md §6.3); the upstream's `stream` is accepted as a parse-only alias.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mix {
    #[default]
    #[serde(rename = "main", alias = "stream")]
    Stream,
    Monitor,
}

impl Mix {
    pub const ALL: [Mix; 2] = [Mix::Stream, Mix::Monitor];
    pub fn index(self) -> usize { self as usize }
    pub fn from_index(i: usize) -> Option<Mix> { Self::ALL.get(i).copied() }
    pub fn as_str(self) -> &'static str {
        match self { Mix::Stream => "main", Mix::Monitor => "monitor" }
    }
    /// The text form, or the parse-only alias `stream` for the main mix.
    pub fn parse(s: &str) -> Option<Mix> {
        if s == "stream" { return Some(Mix::Stream); }
        Self::ALL.into_iter().find(|m| m.as_str() == s)
    }
    /// Bit in a mix mask (one bit per mix).
    pub fn bit(self) -> u8 { 1 << self.index() }
    /// Choice encoding used by Ui(MixFocus): index / (count - 1).
    pub fn to_norm(self) -> f32 { self.index() as f32 / (Self::ALL.len() - 1) as f32 }
    pub fn from_norm(n: f32) -> Mix {
        let k = Self::ALL.len() - 1;
        let i = if n.is_finite() { (n.clamp(0.0, 1.0) * k as f32).round() as usize } else { 0 };
        Self::ALL[i.min(k)]
    }
    pub fn next(self) -> Mix { Self::ALL[(self.index() + 1) % Self::ALL.len()] }
}

// -------------------------------------------------------------------------------------- Targets

/// Per-channel control. Gain / Mute exist per mix (the send level / mute into that mix); Pan is
/// one value per channel, reachable through either mix ([Target::twin]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ChParam {
    Gain(Mix),
    Pan(Mix),
    Mute(Mix),
    /// Voice source (ducker key, never ducked).
    Mic,
    /// Ducked by the voice ducker.
    Duck,
    /// Monitor-only cue (today: the engine's solo). Transient: never captured, never dirties.
    Cue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BusParam {
    Gain,
    Mute,
    /// The voice ducker acts on this mix.
    DuckerEnable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum UiParam {
    /// Which mix the faders (GUI and surfaces) control. Transient.
    MixFocus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NdiParam {
    Enable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SnapOp {
    Recall,
    Store,
}

/// Insert parameter key: a built-in's stable [ParamSpec::id], or a VST3 ParamID.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ParamKey {
    Builtin(String),
    Vst3(u32),
}

/// A durable, concrete control target. Channels and inserts are addressed by their session uid.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Target {
    Ch(u64, ChParam),
    MixBus(Mix, BusParam),
    Ui(UiParam),
    /// (channel uid, insert uid)
    InsBypass(u64, u64),
    /// (channel uid, insert uid, param)
    InsParam(u64, u64, ParamKey),
    /// Voice ducker parameter by [ParamSpec::id] (see ducker::DUCKER_PARAMS).
    Ducker(String),
    Snapshot(SnapOp, u64),
    Ndi(NdiParam),
}

impl Target {
    /// Channel uid this target belongs to (channel, insert bypass / param targets).
    pub fn channel(&self) -> Option<u64> {
        match self {
            Target::Ch(c, _) | Target::InsBypass(c, _) | Target::InsParam(c, _, _) => Some(*c),
            _ => None,
        }
    }
    /// Insert uid (insert targets).
    pub fn insert(&self) -> Option<u64> {
        match self {
            Target::InsBypass(_, i) | Target::InsParam(_, i, _) => Some(*i),
            _ => None,
        }
    }
    /// The mix a per-mix target belongs to.
    pub fn mix(&self) -> Option<Mix> {
        match self {
            Target::Ch(_, ChParam::Gain(m) | ChParam::Pan(m) | ChParam::Mute(m)) | Target::MixBus(m, _) => Some(*m),
            _ => None,
        }
    }
    /// The other form of a value both mixes share: a channel has one pan, so `Pan(Stream)` and
    /// `Pan(Monitor)` are the same value (the hub keeps both in the model, a write to either
    /// updates the other, and feedback goes to controls showing either form). None otherwise.
    pub fn twin(&self) -> Option<Target> {
        match self {
            Target::Ch(c, ChParam::Pan(m)) => Some(Target::Ch(*c, ChParam::Pan(m.next()))),
            _ => None,
        }
    }
    /// Transient UI / monitoring state: never captured in snapshots, never marks the session dirty.
    pub fn is_transient(&self) -> bool {
        matches!(self, Target::Ch(_, ChParam::Cue) | Target::Ui(_))
    }
    /// Commands rather than state (never stored in the model).
    pub fn is_command(&self) -> bool { matches!(self, Target::Snapshot(..)) }
    /// "Off when true" switches (a push-to-talk opens them by writing false).
    pub fn is_mute_like(&self) -> bool {
        matches!(self, Target::Ch(_, ChParam::Mute(_)) | Target::MixBus(_, BusParam::Mute) | Target::InsBypass(..))
    }
}

fn fmt_param_key(f: &mut fmt::Formatter<'_>, k: &ParamKey) -> fmt::Result {
    match k {
        ParamKey::Builtin(id) => write!(f, "p/{id}"),
        ParamKey::Vst3(n) => write!(f, "vst/{n}"),
    }
}

fn fmt_ch_param(f: &mut fmt::Formatter<'_>, p: &ChParam, mix: impl Fn(Mix) -> &'static str) -> fmt::Result {
    match p {
        ChParam::Gain(m) => write!(f, "{}/gain", mix(*m)),
        ChParam::Pan(m) => write!(f, "{}/pan", mix(*m)),
        ChParam::Mute(m) => write!(f, "{}/mute", mix(*m)),
        ChParam::Mic => f.write_str("mic"),
        ChParam::Duck => f.write_str("duck"),
        ChParam::Cue => f.write_str("cue"),
    }
}

fn bus_param_str(p: BusParam) -> &'static str {
    match p { BusParam::Gain => "gain", BusParam::Mute => "mute", BusParam::DuckerEnable => "ducker" }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Target::Ch(c, p) => { write!(f, "ch/{c:x}/")?; fmt_ch_param(f, p, Mix::as_str) }
            Target::MixBus(m, p) => write!(f, "mix/{}/{}", m.as_str(), bus_param_str(*p)),
            Target::Ui(UiParam::MixFocus) => f.write_str("ui/mix_focus"),
            Target::InsBypass(c, i) => write!(f, "ch/{c:x}/fx/{i:x}/bypass"),
            Target::InsParam(c, i, k) => { write!(f, "ch/{c:x}/fx/{i:x}/")?; fmt_param_key(f, k) }
            Target::Ducker(id) => write!(f, "ducker/{id}"),
            Target::Snapshot(op, id) => write!(f, "snap/{id:x}/{}", match op { SnapOp::Recall => "recall", SnapOp::Store => "store" }),
            Target::Ndi(NdiParam::Enable) => f.write_str("ndi/enable"),
        }
    }
}

impl FromStr for Target {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, ParseError> { Address::parse(s)?.into_concrete() }
}

impl Serialize for Target {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { s.collect_str(self) }
}
impl<'de> Deserialize<'de> for Target {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

// -------------------------------------------------------------------------------------- Aliases

/// How an [Address] names a channel.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ChRef {
    Uid(u64),
    /// A project track id (public grammar, [Address::parse_public]); resolved by [ResolveCtx::track].
    Track(String),
    /// 1-based strip position (`#3`).
    Pos(usize),
    /// The selected channel (`sel`).
    Sel,
    /// Strip `strip` (1-based) of a surface bank (`bank:<group>/strip/<n>`).
    Bank { group: String, strip: usize },
}

/// How an [Address] names a mix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MixRef {
    Fixed(Mix),
    /// The current mix focus (`focus`).
    Focus,
}

/// What aliases resolve against (the upstream implemented it on its control model).
pub trait ResolveCtx {
    /// Channel uid at 1-based strip position `pos`.
    fn channel_at(&self, pos: usize) -> Option<u64>;
    fn selected_channel(&self) -> Option<u64>;
    fn focus(&self) -> Mix;
    /// Channel uid shown on strip `strip` (1-based) of surface bank `group`.
    fn bank_strip(&self, group: &str, strip: usize) -> Option<u64>;
    /// Channel uid of the project track with this id (public addresses). None by default.
    fn track(&self, _id: &str) -> Option<u64> { None }
}

/// A target that may contain runtime aliases (what bindings store). Concrete when
/// [Address::is_concrete]; [Address::resolve] turns it into a [Target] for the current state.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Address {
    /// Channel slot (None for targets without a channel).
    pub ch: Option<ChRef>,
    /// Mix slot (None for targets without a mix).
    pub mix: Option<MixRef>,
    /// The target with placeholder channel uid / mix where the slots apply.
    template: Target,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// Not a known target text form.
    Syntax(String),
    /// A runtime alias where a concrete target is required.
    Alias(String),
}
impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::Syntax(s) => write!(f, "not a control target: '{s}'"),
            ParseError::Alias(s) => write!(f, "'{s}' contains a runtime alias (a concrete target is required)"),
        }
    }
}
impl std::error::Error for ParseError {}

fn hex(s: &str) -> Option<u64> {
    if s.is_empty() || s.len() > 16 || !s.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    u64::from_str_radix(s, 16).ok()
}
fn valid_id(s: &str) -> bool { !s.is_empty() && s.len() < 256 && !s.contains('/') && !s.chars().any(char::is_whitespace) }

/// A project track id: `[a-z0-9_-]{1,32}` (the channel slot of a public address).
pub fn is_valid_track_id(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

impl Address {
    /// A concrete address for a target.
    pub fn concrete(t: Target) -> Address {
        let ch = t.channel().map(ChRef::Uid);
        let mix = t.mix().map(MixRef::Fixed);
        Address { ch, mix, template: t }
    }

    /// The internal grammar: hex channel uids and runtime aliases (module docs).
    pub fn parse(s: &str) -> Result<Address, ParseError> { Self::parse_with(s, false) }

    /// The public grammar (module docs): the channel slot is always a project track id
    /// (`ch/host/main/gain`, also `ch/bed/...`), giving a [ChRef::Track]; no runtime aliases. The
    /// mix may be written `main` or `stream`.
    pub fn parse_public(s: &str) -> Result<Address, ParseError> {
        let a = Self::parse_with(s, true)?;
        if matches!(a.mix, Some(MixRef::Focus)) { return Err(ParseError::Syntax(s.to_string())); }
        Ok(a)
    }

    fn parse_with(s: &str, public: bool) -> Result<Address, ParseError> {
        let err = || ParseError::Syntax(s.to_string());
        let tok: Vec<&str> = s.trim().split('/').collect();
        let (ch, rest): (ChRef, &[&str]) = if public && tok[0] == "ch" && tok.len() >= 3 {
            if !is_valid_track_id(tok[1]) { return Err(err()); }
            (ChRef::Track(tok[1].to_string()), &tok[2..])
        } else if public && tok[0].starts_with("bank:") {
            return Err(err());
        } else if let Some(group) = tok[0].strip_prefix("bank:") {
            if !valid_id(group) || tok.get(1) != Some(&"strip") { return Err(err()); }
            let n: usize = tok.get(2).and_then(|n| n.parse().ok()).filter(|n| *n >= 1).ok_or_else(err)?;
            (ChRef::Bank { group: group.to_string(), strip: n }, &tok[3..])
        } else if tok[0] == "ch" && tok.len() >= 3 {
            let c = tok[1];
            let r = if c == "sel" {
                ChRef::Sel
            } else if let Some(p) = c.strip_prefix('#') {
                ChRef::Pos(p.parse().ok().filter(|n: &usize| *n >= 1).ok_or_else(err)?)
            } else {
                ChRef::Uid(hex(c).ok_or_else(err)?)
            };
            (r, &tok[2..])
        } else {
            // targets without a channel
            let mixref = |m: &str| if m == "focus" { Some(MixRef::Focus) } else { Mix::parse(m).map(MixRef::Fixed) };
            return match tok.as_slice() {
                ["mix", m, p] => {
                    let mr = mixref(m).ok_or_else(err)?;
                    let bp = match *p { "gain" => BusParam::Gain, "mute" => BusParam::Mute, "ducker" => BusParam::DuckerEnable, _ => return Err(err()) };
                    Ok(Address { ch: None, mix: Some(mr), template: Target::MixBus(Mix::Stream, bp) })
                }
                ["ui", "mix_focus"] => Ok(Address::concrete(Target::Ui(UiParam::MixFocus))),
                ["ducker", id] if valid_id(id) => Ok(Address::concrete(Target::Ducker(id.to_string()))),
                ["snap", id, op] => {
                    let id = hex(id).ok_or_else(err)?;
                    let op = match *op { "recall" => SnapOp::Recall, "store" => SnapOp::Store, _ => return Err(err()) };
                    Ok(Address::concrete(Target::Snapshot(op, id)))
                }
                ["ndi", "enable"] => Ok(Address::concrete(Target::Ndi(NdiParam::Enable))),
                _ => Err(err()),
            };
        };
        let mixref = |m: &str| if m == "focus" { Some(MixRef::Focus) } else { Mix::parse(m).map(MixRef::Fixed) };
        let (mix, template) = match rest {
            [m, p] if mixref(m).is_some() => {
                let mr = mixref(m).unwrap();
                let cp = match *p { "gain" => ChParam::Gain(Mix::Stream), "pan" => ChParam::Pan(Mix::Stream), "mute" => ChParam::Mute(Mix::Stream), _ => return Err(err()) };
                (Some(mr), Target::Ch(0, cp))
            }
            ["mic"] => (None, Target::Ch(0, ChParam::Mic)),
            ["duck"] => (None, Target::Ch(0, ChParam::Duck)),
            ["cue"] => (None, Target::Ch(0, ChParam::Cue)),
            ["fx", i, "bypass"] => (None, Target::InsBypass(0, hex(i).ok_or_else(err)?)),
            ["fx", i, "p", id] if valid_id(id) => (None, Target::InsParam(0, hex(i).ok_or_else(err)?, ParamKey::Builtin(id.to_string()))),
            ["fx", i, "vst", n] => (None, Target::InsParam(0, hex(i).ok_or_else(err)?, ParamKey::Vst3(n.parse().map_err(|_| err())?))),
            _ => return Err(err()),
        };
        Ok(Address { ch: Some(ch), mix, template })
    }

    /// True when no slot is an alias.
    /// A [ChRef::Track] is a name to resolve, so it is not concrete either.
    pub fn is_concrete(&self) -> bool {
        !matches!(self.ch, Some(ChRef::Pos(_) | ChRef::Sel | ChRef::Bank { .. } | ChRef::Track(_))) && !matches!(self.mix, Some(MixRef::Focus))
    }
    /// Follows the mix focus (re-resolves when the focus flips).
    pub fn is_focus_bound(&self) -> bool { self.mix == Some(MixRef::Focus) }

    fn build(&self, ch: Option<u64>, mix: Option<Mix>) -> Target {
        let mut t = self.template.clone();
        let m = mix.unwrap_or(Mix::Stream);
        match &mut t {
            Target::Ch(c, p) => {
                *c = ch.unwrap_or(0);
                match p { ChParam::Gain(x) | ChParam::Pan(x) | ChParam::Mute(x) => *x = m, _ => {} }
            }
            Target::InsBypass(c, _) | Target::InsParam(c, _, _) => *c = ch.unwrap_or(0),
            Target::MixBus(x, _) => *x = m,
            _ => {}
        }
        t
    }

    /// The concrete target, or ParseError::Alias.
    pub fn into_concrete(self) -> Result<Target, ParseError> {
        if !self.is_concrete() { return Err(ParseError::Alias(self.to_string())); }
        let ch = match self.ch { Some(ChRef::Uid(u)) => Some(u), _ => None };
        let mix = match self.mix { Some(MixRef::Fixed(m)) => Some(m), _ => None };
        Ok(self.build(ch, mix))
    }

    /// Resolve aliases against the current state. None when an alias points nowhere (no strip
    /// at that position, nothing selected, empty bank slot).
    pub fn resolve(&self, ctx: &dyn ResolveCtx) -> Option<Target> {
        let ch = match &self.ch {
            None => None,
            Some(ChRef::Uid(u)) => Some(*u),
            Some(ChRef::Track(id)) => Some(ctx.track(id)?),
            Some(ChRef::Pos(p)) => Some(ctx.channel_at(*p)?),
            Some(ChRef::Sel) => Some(ctx.selected_channel()?),
            Some(ChRef::Bank { group, strip }) => Some(ctx.bank_strip(group, *strip)?),
        };
        let mix = self.mix.map(|m| match m { MixRef::Fixed(m) => m, MixRef::Focus => ctx.focus() });
        Some(self.build(ch, mix))
    }
}

impl From<Target> for Address {
    fn from(t: Target) -> Self { Address::concrete(t) }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mix = match self.mix { Some(MixRef::Focus) => "focus", Some(MixRef::Fixed(m)) => m.as_str(), None => "main" };
        match &self.ch {
            None => {
                if let Target::MixBus(_, p) = &self.template { return write!(f, "mix/{mix}/{}", bus_param_str(*p)); }
                fmt::Display::fmt(&self.template, f)
            }
            Some(c) => {
                match c {
                    ChRef::Uid(u) => write!(f, "ch/{u:x}/")?,
                    ChRef::Track(id) => write!(f, "ch/{id}/")?,
                    ChRef::Pos(p) => write!(f, "ch/#{p}/")?,
                    ChRef::Sel => f.write_str("ch/sel/")?,
                    ChRef::Bank { group, strip } => write!(f, "bank:{group}/strip/{strip}/")?,
                }
                match &self.template {
                    Target::Ch(_, p) => fmt_ch_param(f, p, |_| mix),
                    Target::InsBypass(_, i) => write!(f, "fx/{i:x}/bypass"),
                    Target::InsParam(_, i, k) => { write!(f, "fx/{i:x}/")?; fmt_param_key(f, k) }
                    other => fmt::Display::fmt(other, f),
                }
            }
        }
    }
}

impl FromStr for Address {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, ParseError> { Address::parse(s) }
}
impl Serialize for Address {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> { s.collect_str(self) }
}
impl<'de> Deserialize<'de> for Address {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Address::parse(&s).map_err(serde::de::Error::custom)
    }
}

// --------------------------------------------------------------------------------------- Values

/// A control value. Continuous targets carry their normalised position (faders: the fader law
/// position, see [crate::fader]); switches carry Bool; Trigger is a press (toggle a switch,
/// cycle a choice, fire a command).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Value {
    Norm(f32),
    Bool(bool),
    Trigger,
}

impl Value {
    pub fn as_norm(&self) -> Option<f32> {
        match *self { Value::Norm(n) => Some(n), Value::Bool(b) => Some(if b { 1.0 } else { 0.0 }), Value::Trigger => None }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match *self { Value::Norm(n) => Some(n >= 0.5), Value::Bool(b) => Some(b), Value::Trigger => None }
    }
}

/// What kind of value a target takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKind {
    /// Norm 0..1 (faders, knobs).
    Continuous,
    /// Bool (mute, mic, bypass...).
    Switch,
    /// Norm encoding one of `n` choices (index / (n - 1)); Trigger cycles.
    Choice(usize),
    /// Fire-only commands (snapshot recall / store).
    Trigger,
}

/// Real units <-> norm conversion and readout of a target.
#[derive(Clone, Copy)]
pub enum TargetSpec {
    /// Fader law position <-> dB (channel / bus gain).
    FaderDb,
    /// Norm 0..1 <-> pan -1..+1.
    Pan,
    Switch,
    /// The mix focus.
    MixChoice,
    Trigger,
    /// A built-in / ducker parameter.
    Param(&'static ParamSpec),
    /// A parameter whose spec isn't known (VST3): plain 0..1.
    RawNorm,
}

impl fmt::Debug for TargetSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TargetSpec::Param(p) => write!(f, "Param({})", p.id),
            TargetSpec::FaderDb => f.write_str("FaderDb"),
            TargetSpec::Pan => f.write_str("Pan"),
            TargetSpec::Switch => f.write_str("Switch"),
            TargetSpec::MixChoice => f.write_str("MixChoice"),
            TargetSpec::Trigger => f.write_str("Trigger"),
            TargetSpec::RawNorm => f.write_str("RawNorm"),
        }
    }
}

/// Values within this distance (norm) of a parameter's default snap to the exact default, so a
/// reset through the norm domain is lossless even on a Log taper.
const DEFAULT_SNAP: f32 = 1e-5;

impl TargetSpec {
    /// Spec of a target. `param` = the ParamSpec of an insert parameter (InsParam), when known.
    pub fn of(t: &Target, param: Option<&'static ParamSpec>) -> TargetSpec {
        match t {
            Target::Ch(_, ChParam::Gain(_)) | Target::MixBus(_, BusParam::Gain) => TargetSpec::FaderDb,
            Target::Ch(_, ChParam::Pan(_)) => TargetSpec::Pan,
            Target::Ch(..) | Target::MixBus(..) | Target::InsBypass(..) | Target::Ndi(_) => TargetSpec::Switch,
            Target::Ui(UiParam::MixFocus) => TargetSpec::MixChoice,
            Target::Snapshot(..) => TargetSpec::Trigger,
            Target::InsParam(..) => param.map(TargetSpec::Param).unwrap_or(TargetSpec::RawNorm),
            Target::Ducker(id) => DUCKER_PARAMS.iter().find(|s| s.id == id).map(TargetSpec::Param).unwrap_or(TargetSpec::RawNorm),
        }
    }

    pub fn kind(&self) -> ValueKind {
        match self {
            TargetSpec::FaderDb | TargetSpec::Pan | TargetSpec::RawNorm => ValueKind::Continuous,
            TargetSpec::Param(p) if p.taper == Taper::Toggle => ValueKind::Choice(2),
            TargetSpec::Param(_) => ValueKind::Continuous,
            TargetSpec::Switch => ValueKind::Switch,
            TargetSpec::MixChoice => ValueKind::Choice(Mix::ALL.len()),
            TargetSpec::Trigger => ValueKind::Trigger,
        }
    }

    /// Canonical form of an incoming value given the current one: clamps norms, converts
    /// Bool <-> Norm, snaps choices, resolves Trigger (toggle / cycle). None = not applicable
    /// (NaN, a Trigger on a fader, a release on a command).
    pub fn coerce(&self, v: Value, current: Option<&Value>) -> Option<Value> {
        if let Value::Norm(n) = v { if !n.is_finite() { return None; } }
        match self.kind() {
            ValueKind::Continuous => match v {
                Value::Trigger => None,
                v => Some(Value::Norm(v.as_norm()?.clamp(0.0, 1.0))),
            },
            ValueKind::Switch => match v {
                Value::Trigger => Some(Value::Bool(!current.and_then(Value::as_bool).unwrap_or(false))),
                v => Some(Value::Bool(v.as_bool()?)),
            },
            ValueKind::Choice(n) => {
                let k = (n.max(2) - 1) as f32;
                let idx = match v {
                    Value::Trigger => {
                        let cur = current.and_then(Value::as_norm).map(|c| (c.clamp(0.0, 1.0) * k).round()).unwrap_or(0.0);
                        (cur + 1.0) % (k + 1.0)
                    }
                    v => (v.as_norm()?.clamp(0.0, 1.0) * k).round(),
                };
                Some(Value::Norm(idx / k))
            }
            ValueKind::Trigger => match v {
                Value::Trigger => Some(Value::Trigger),
                v if v.as_bool() == Some(true) => Some(Value::Trigger),
                _ => None,
            },
        }
    }

    /// Norm -> real units (dB, pan, param units). Switches: 0 / 1.
    pub fn to_real(&self, n: f32) -> f32 {
        let n = if n.is_finite() { n.clamp(0.0, 1.0) } else { 0.0 };
        match self {
            // millidB grid: GUI wheel steps (0.5 dB) survive the norm round trip exactly
            TargetSpec::FaderDb => {
                let db = fader::fader_pos_to_db(n);
                if db <= fader::MIN_DB { db } else { (db * 1000.0).round() / 1000.0 }
            }
            TargetSpec::Pan => (n * 2.0 - 1.0).clamp(-1.0, 1.0),
            TargetSpec::Param(s) => {
                if (n - s.to_norm(s.default)).abs() <= DEFAULT_SNAP { s.default } else { s.clamp(s.from_norm(n)) }
            }
            TargetSpec::Switch | TargetSpec::Trigger => if n >= 0.5 { 1.0 } else { 0.0 },
            TargetSpec::MixChoice => Mix::from_norm(n).index() as f32,
            TargetSpec::RawNorm => n,
        }
    }

    /// Real units -> norm.
    pub fn to_norm(&self, real: f32) -> f32 {
        match self {
            TargetSpec::FaderDb => fader::fader_db_to_pos(real),
            TargetSpec::Pan => ((real + 1.0) * 0.5).clamp(0.0, 1.0),
            TargetSpec::Param(s) => s.to_norm(real),
            TargetSpec::Switch | TargetSpec::Trigger => if real >= 0.5 { 1.0 } else { 0.0 },
            TargetSpec::MixChoice => Mix::from_index(real.max(0.0) as usize).unwrap_or_default().to_norm(),
            TargetSpec::RawNorm => if real.is_finite() { real.clamp(0.0, 1.0) } else { 0.0 },
        }
    }

    /// Human readout of a value ("-6.0 dB", "L25", "ON", "MONITOR", a param's own format).
    pub fn readout(&self, v: &Value) -> String {
        let Some(n) = v.as_norm() else { return "-".into() };
        match self {
            TargetSpec::FaderDb => format!("{} dB", fader::fmt_db(self.to_real(n))),
            TargetSpec::Pan => {
                let p = self.to_real(n);
                let pct = (p.abs() * 100.0).round() as i32;
                if pct == 0 { "C".into() } else if p < 0.0 { format!("L{pct}") } else { format!("R{pct}") }
            }
            TargetSpec::Param(s) => {
                let r = self.to_real(n);
                if s.is_off(r) { "OFF".into() } else { (s.format)(r) }
            }
            TargetSpec::Switch => if n >= 0.5 { "ON".into() } else { "OFF".into() },
            TargetSpec::MixChoice => Mix::from_norm(n).as_str().to_uppercase(),
            TargetSpec::Trigger => "-".into(),
            TargetSpec::RawNorm => format!("{:.0}%", n * 100.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ctx;
    impl ResolveCtx for Ctx {
        fn channel_at(&self, pos: usize) -> Option<u64> { [0x11u64, 0x22, 0x9f3a].get(pos.checked_sub(1)?).copied() }
        fn selected_channel(&self) -> Option<u64> { Some(0x22) }
        fn focus(&self) -> Mix { Mix::Monitor }
        fn bank_strip(&self, group: &str, strip: usize) -> Option<u64> { (group == "mcu").then(|| self.channel_at(strip + 1)).flatten() }
    }

    #[test]
    fn concrete_text_round_trips() {
        let all = [
            Target::Ch(0x9f3a, ChParam::Gain(Mix::Stream)),
            Target::Ch(0x9f3a, ChParam::Pan(Mix::Monitor)),
            Target::Ch(0x1, ChParam::Mute(Mix::Stream)),
            Target::Ch(0xabcdef12, ChParam::Mic),
            Target::Ch(0x5, ChParam::Duck),
            Target::Ch(0x5, ChParam::Cue),
            Target::MixBus(Mix::Monitor, BusParam::Gain),
            Target::MixBus(Mix::Stream, BusParam::Mute),
            Target::MixBus(Mix::Stream, BusParam::DuckerEnable),
            Target::Ui(UiParam::MixFocus),
            Target::InsBypass(0x9f3a, 0x77),
            Target::InsParam(0x9f3a, 0x77, ParamKey::Builtin("drive".into())),
            Target::InsParam(0x9f3a, 0x77, ParamKey::Vst3(4_000_000_000)),
            Target::Ducker("band_lo".into()),
            Target::Snapshot(SnapOp::Recall, 0x2a),
            Target::Snapshot(SnapOp::Store, 0x2a),
            Target::Ndi(NdiParam::Enable),
        ];
        for t in all {
            let s = t.to_string();
            assert_eq!(s.parse::<Target>().unwrap(), t, "{s}");
            let a = Address::parse(&s).unwrap();
            assert!(a.is_concrete());
            assert_eq!(a.to_string(), s);
            assert_eq!(a.resolve(&Ctx), Some(t.clone()));
            // serde: plain strings
            let j = serde_json::to_string(&t).unwrap();
            assert_eq!(j, format!("\"{s}\""));
            assert_eq!(serde_json::from_str::<Target>(&j).unwrap(), t);
        }
        assert_eq!(Target::Ch(0x9f3a, ChParam::Gain(Mix::Stream)).to_string(), "ch/9f3a/main/gain");
        assert_eq!(Target::InsParam(0x9f3a, 0x77, ParamKey::Builtin("drive".into())).to_string(), "ch/9f3a/fx/77/p/drive");
        assert_eq!(Target::MixBus(Mix::Monitor, BusParam::DuckerEnable).to_string(), "mix/monitor/ducker");
        assert_eq!(Target::Ui(UiParam::MixFocus).to_string(), "ui/mix_focus");
    }

    #[test]
    fn aliases_resolve_and_are_not_concrete() {
        let cases = [
            ("ch/#3/main/gain", Target::Ch(0x9f3a, ChParam::Gain(Mix::Stream))),
            ("ch/#3/focus/gain", Target::Ch(0x9f3a, ChParam::Gain(Mix::Monitor))),
            ("ch/sel/mute", Target::Ch(0x22, ChParam::Mic)), // placeholder, replaced below
            ("ch/sel/focus/mute", Target::Ch(0x22, ChParam::Mute(Mix::Monitor))),
            ("ch/#1/fx/77/p/drive", Target::InsParam(0x11, 0x77, ParamKey::Builtin("drive".into()))),
            ("bank:mcu/strip/2/focus/pan", Target::Ch(0x9f3a, ChParam::Pan(Mix::Monitor))),
            ("bank:mcu/strip/1/cue", Target::Ch(0x22, ChParam::Cue)),
            ("mix/focus/gain", Target::MixBus(Mix::Monitor, BusParam::Gain)),
            ("ch/9f3a/focus/gain", Target::Ch(0x9f3a, ChParam::Gain(Mix::Monitor))),
        ];
        for (s, want) in cases {
            if s == "ch/sel/mute" {
                assert!(Address::parse(s).is_err(), "mute needs a mix slot");
                continue;
            }
            let a = Address::parse(s).unwrap_or_else(|e| panic!("{e}"));
            assert!(!a.is_concrete(), "{s}");
            assert_eq!(a.to_string(), s, "alias text round-trips");
            assert_eq!(a.resolve(&Ctx), Some(want), "{s}");
            assert!(matches!(s.parse::<Target>(), Err(ParseError::Alias(_))), "{s} is not persistable as a Target");
        }
        assert!(Address::parse("ch/#3/focus/gain").unwrap().is_focus_bound());
        assert!(!Address::parse("ch/#3/main/gain").unwrap().is_focus_bound());
        // aliases that point nowhere
        assert_eq!(Address::parse("ch/#9/main/gain").unwrap().resolve(&Ctx), None);
        assert_eq!(Address::parse("bank:other/strip/1/mic").unwrap().resolve(&Ctx), None);
    }

    #[test]
    fn bad_text_is_rejected() {
        for s in ["", "ch", "ch/xyz/stream/gain", "ch/9f3a/aux/gain", "ch/9f3a/stream/eq", "ch/#0/mic", "ch/9f3a/fx/zz/bypass",
                  "ch/9f3a/fx/77/vst/-1", "mix/stream/pan", "ui/other", "snap/2a/delete", "bank:/strip/1/mic", "bank:a/strip/0/mic",
                  "ducker/", "ducker/a b", "ndi/disable", "ch/9f3a/mic/extra"] {
            assert!(Address::parse(s).is_err(), "{s:?} should not parse");
        }
    }

    /// `stream` (the upstream's name for the main mix) still parses, everywhere a mix goes, and
    /// prints as `main`; serde reads both and writes `main`.
    #[test]
    fn stream_is_a_parse_only_alias_of_main() {
        for (old, new) in [
            ("ch/9f3a/stream/gain", "ch/9f3a/main/gain"),
            ("ch/9f3a/stream/pan", "ch/9f3a/main/pan"),
            ("ch/1/stream/mute", "ch/1/main/mute"),
            ("mix/stream/gain", "mix/main/gain"),
            ("mix/stream/ducker", "mix/main/ducker"),
            ("ch/#3/stream/gain", "ch/#3/main/gain"),
        ] {
            let a = Address::parse(old).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(a, Address::parse(new).unwrap(), "{old}");
            assert_eq!(a.to_string(), new);
            if a.is_concrete() { assert_eq!(old.parse::<Target>().unwrap().to_string(), new); }
        }
        assert_eq!(Mix::parse("stream"), Some(Mix::Stream));
        assert_eq!(Mix::parse("main"), Some(Mix::Stream));
        assert_eq!(Mix::Stream.as_str(), "main");
        assert_eq!(serde_json::to_string(&Mix::Stream).unwrap(), "\"main\"");
        assert_eq!(serde_json::from_str::<Mix>("\"stream\"").unwrap(), Mix::Stream);
        assert_eq!(serde_json::from_str::<Mix>("\"main\"").unwrap(), Mix::Stream);
        assert_eq!(serde_json::from_str::<Target>("\"ch/9f3a/stream/gain\"").unwrap(), Target::Ch(0x9f3a, ChParam::Gain(Mix::Stream)));
    }

    /// The public grammar: the channel slot is a project track id, even when it is valid hex.
    #[test]
    fn public_addresses_use_track_ids() {
        struct Tracks;
        impl ResolveCtx for Tracks {
            fn channel_at(&self, _: usize) -> Option<u64> { None }
            fn selected_channel(&self) -> Option<u64> { None }
            fn focus(&self) -> Mix { Mix::Stream }
            fn bank_strip(&self, _: &str, _: usize) -> Option<u64> { None }
            fn track(&self, id: &str) -> Option<u64> { ["host", "bed", "add", "guest_2-b"].iter().position(|t| *t == id).map(|i| i as u64 + 1) }
        }
        let cases = [
            ("ch/host/main/gain", Target::Ch(1, ChParam::Gain(Mix::Stream))),
            ("ch/bed/main/mute", Target::Ch(2, ChParam::Mute(Mix::Stream))), // `bed` is hex, still a name
            ("ch/add/main/pan", Target::Ch(3, ChParam::Pan(Mix::Stream))),
            ("ch/guest_2-b/monitor/gain", Target::Ch(4, ChParam::Gain(Mix::Monitor))),
            ("ch/host/stream/gain", Target::Ch(1, ChParam::Gain(Mix::Stream))),
            ("ch/host/mic", Target::Ch(1, ChParam::Mic)),
            ("ch/bed/fx/77/bypass", Target::InsBypass(2, 0x77)),
            ("mix/main/gain", Target::MixBus(Mix::Stream, BusParam::Gain)),
            ("ducker/depth", Target::Ducker("depth".into())),
        ];
        for (s, want) in cases {
            let a = Address::parse_public(s).unwrap_or_else(|e| panic!("{s}: {e}"));
            assert_eq!(a.resolve(&Tracks), Some(want.clone()), "{s}");
            assert_eq!(a.to_string(), s.replace("/stream/", "/main/"), "public text round-trips");
            assert_eq!(Address::parse_public(&a.to_string()).unwrap(), a);
            if a.ch.is_some() {
                assert!(!a.is_concrete(), "{s}: a track name needs resolving");
                assert!(matches!(a.clone().into_concrete(), Err(ParseError::Alias(_))));
            }
        }
        // the internal grammar still reads the same text as hex uids
        assert_eq!(Address::parse("ch/bed/main/mute").unwrap().resolve(&Tracks), Some(Target::Ch(0xbed, ChParam::Mute(Mix::Stream))));
        // an unknown track resolves to nothing
        assert_eq!(Address::parse_public("ch/nobody/main/gain").unwrap().resolve(&Tracks), None);
        // not track ids, and no runtime aliases in the public grammar
        for s in ["ch/Host/main/gain", "ch/a b/main/gain", "ch/#3/main/gain", &format!("ch/{}/main/gain", "a".repeat(33)), "ch//main/gain",
                  "ch/host/focus/gain", "mix/focus/gain", "bank:mcu/strip/1/mic", "ch/host/aux/gain", "ch/host/main/eq", "ch/host"] {
            assert!(Address::parse_public(s).is_err(), "{s:?} should not parse as public");
        }
        assert!(is_valid_track_id("sel") && Address::parse_public("ch/sel/main/gain").unwrap().ch == Some(ChRef::Track("sel".into())));
        assert!(is_valid_track_id(&"z".repeat(32)) && !is_valid_track_id(&"z".repeat(33)) && !is_valid_track_id(""));
    }

    #[test]
    fn spec_conversions_and_coercion() {
        let g = TargetSpec::of(&Target::Ch(1, ChParam::Gain(Mix::Stream)), None);
        assert_eq!(g.to_real(fader::UNITY_POS), 0.0);
        assert_eq!(g.to_real(g.to_norm(-6.5)), -6.5);
        assert_eq!(g.to_real(0.0), fader::MIN_DB);
        assert_eq!(g.readout(&Value::Norm(fader::UNITY_POS)), "+0.0 dB");
        assert_eq!(g.coerce(Value::Norm(1.7), None), Some(Value::Norm(1.0)));
        assert_eq!(g.coerce(Value::Norm(f32::NAN), None), None);
        assert_eq!(g.coerce(Value::Trigger, None), None);

        let p = TargetSpec::of(&Target::Ch(1, ChParam::Pan(Mix::Stream)), None);
        assert_eq!(p.to_real(0.5), 0.0);
        assert_eq!(p.readout(&Value::Norm(0.25)), "L50");
        assert_eq!(p.readout(&Value::Norm(0.5)), "C");

        let m = TargetSpec::of(&Target::Ch(1, ChParam::Mute(Mix::Stream)), None);
        assert_eq!(m.kind(), ValueKind::Switch);
        assert_eq!(m.coerce(Value::Trigger, Some(&Value::Bool(true))), Some(Value::Bool(false)));
        assert_eq!(m.coerce(Value::Trigger, None), Some(Value::Bool(true)));
        assert_eq!(m.coerce(Value::Norm(0.7), None), Some(Value::Bool(true)));

        let f = TargetSpec::of(&Target::Ui(UiParam::MixFocus), None);
        assert_eq!(f.coerce(Value::Trigger, Some(&Value::Norm(0.0))), Some(Value::Norm(1.0)));
        assert_eq!(f.coerce(Value::Trigger, Some(&Value::Norm(1.0))), Some(Value::Norm(0.0)));
        assert_eq!(f.coerce(Value::Norm(0.4), None), Some(Value::Norm(0.0)));
        assert_eq!(f.readout(&Value::Norm(1.0)), "MONITOR");

        let s = TargetSpec::of(&Target::Snapshot(SnapOp::Recall, 1), None);
        assert_eq!(s.coerce(Value::Bool(true), None), Some(Value::Trigger));
        assert_eq!(s.coerce(Value::Bool(false), None), None);

        // ducker params come from the engine's spec table; defaults survive the norm domain
        // exactly even on a Log taper
        let lo = TargetSpec::of(&Target::Ducker("band_lo".into()), None);
        let TargetSpec::Param(spec) = lo else { panic!("ducker spec") };
        assert_eq!(lo.to_real(lo.to_norm(spec.default)), spec.default);
        assert_eq!(lo.readout(&Value::Norm(lo.to_norm(150.0))), "150 Hz");
        let en = TargetSpec::of(&Target::Ducker("enabled".into()), None);
        assert_eq!(en.kind(), ValueKind::Choice(2));
        assert_eq!(en.coerce(Value::Trigger, Some(&Value::Norm(1.0))), Some(Value::Norm(0.0)));
        assert!(matches!(TargetSpec::of(&Target::Ducker("nope".into()), None), TargetSpec::RawNorm));
    }

    /// Every voice ducker parameter id is valid target text (snapshots / bindings store it).
    #[test]
    fn ducker_param_ids_round_trip() {
        for s in DUCKER_PARAMS.iter() {
            let t = Target::Ducker(s.id.into());
            assert_eq!(t.to_string().parse::<Target>().unwrap(), t, "{}", s.id);
        }
    }

    #[test]
    fn mix_choice_encoding() {
        assert_eq!(Mix::from_norm(Mix::Monitor.to_norm()), Mix::Monitor);
        assert_eq!(Mix::from_norm(f32::NAN), Mix::Stream);
        assert_eq!(Mix::Stream.next(), Mix::Monitor);
        assert_eq!(Mix::Monitor.next(), Mix::Stream);
    }
}
