//! Control target addresses, lifted from the control crate of the upstream mixer (see the
//! provenance note in docs/specs/tapehand.md) without its hub, transports or bindings.
//!
//! - [target]: durable, text-addressable targets (`ch/9f3a/main/gain`; public form with project
//!   track ids: `ch/host/main/gain`), runtime aliases
//!   (`ch/#3/focus/gain`, `sel`, `bank:<group>/strip/<n>`), [Value], [ValueKind] and [TargetSpec].
//! - [fader]: the console fader law (position 0..1 <-> dB) that fader targets' norm values use.

pub mod fader;
pub mod target;

pub use target::{is_valid_track_id, Address, BusParam, ChParam, ChRef, Mix, MixRef, NdiParam, ParamKey, ParseError, ResolveCtx, SnapOp, Target, TargetSpec, UiParam, Value, ValueKind};
