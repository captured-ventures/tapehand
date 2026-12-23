//! tapehand-project: the project file (`*.tapeh.json`, spec §6.3): schema, parsing, validation.
//!
//! The schema: `version`, `sample_rate`, `tracks[{id, file, sha256?, role, gain_db, pan, mute,
//! mono, inserts[{id, kind, plugin?, preset?, params, bypass}], sends[{bus, level_db, tap}], duck_by,
//! clips[{id, start, file?, sha256?, from, to?, gain_db, fade_in_ms, fade_out_ms, loop?}]}]`,
//! `buses[{id, gain_db, mute, return, inserts[]}]`, `master{gain_db, mute, loudness{target_lufs,
//! true_peak_dbtp}, limiter{ceiling_dbtp}, tail_ms, ducker{<param>: value}}`, `timeline{edits,
//! automation, crossfade_ms, length?}` and `history[]`. It deliberately has no engine or audio dependency, so the CLI,
//! the operation set (spec §6.4, crate `tapehand-ops`), the MCP server and the agent loop can all
//! share it. Unknown fields are rejected (`deny_unknown_fields`): a project using something this
//! build doesn't implement fails validation instead of rendering without it. Rules that need the
//! engine (insert and ducker parameter names and ranges, the limiter ceiling range, the bus
//! count) are checked by `tapehand-ops`.
//!
//! Defaults are not written back (`skip_serializing_if`), except a track's `gain_db`, `pan` and
//! `mute`, so a saved project stays short. Writes go through [Project::to_pretty_json]: pretty
//! printed, fields in declaration order and parameter maps sorted, so diffs are readable.
//!
//! [Project::validate] is the full rule set (a render needs at least one track);
//! [Project::validate_draft] is the same without that rule, for a project being set up (`tapeh
//! init` writes one with no tracks).
//!
//! # Times
//!
//! Times are integer samples at 48 kHz (JSON numbers). Wherever a time goes, the JSON may instead
//! hold a time string, converted exactly once on input (1 ms = 48 samples) and written back as an
//! integer:
//! - clock time `"hh:mm:ss[.fff]"` or `"mm:ss[.fff]"` (e.g. `"00:01:30.250"`, `"1:30.25"`; minutes
//!   and seconds below 60 after a larger unit, at most 3 decimals);
//! - a number with a unit: seconds `"12.5s"` (at most 3 decimals) or milliseconds `"250ms"`
//!   (whole);
//! - a video frame index at a frame rate: `"120f@30"`, `"120f@29.97"`, `"120f@30000/1001"`: the
//!   sample nearest to where that frame starts. Each index is converted on its own, so rounding
//!   never adds up. The rates 23.976 (or 23.98), 29.97, 59.94 and 119.88 mean the exact NTSC
//!   ratios (24000/1001, 30000/1001, 60000/1001, 120000/1001).
//!
//! A string of digits alone (`"2"`, `"90.25"`) is rejected as ambiguous (samples or seconds?):
//! write samples as a JSON number, seconds with a unit or colons.
//!
//! # Clips
//!
//! A track without `clips` plays its whole `file` from the start of the timeline. With `clips` it
//! plays only those: each places a part of a file (`from`..`to`, the track's `file` unless the clip
//! names its own) at `start`, optionally looped to a length (`tapehand-timeline`, module
//! `clips`). `start` is on the **pre-edit timeline**, the "source time" cuts are written in (for
//! a track without clips that is the file's own time). `from`, `to` and the loop's `start` and
//! `end` are positions in the file at 48 kHz.
//!
//! `timeline.length` fixes the program length, in output samples: the render is exactly that
//! long, padded with silence (effects ring on into it) or cut off there. A loop without a
//! `length` runs to that point.
//!
//! # Plugins
//!
//! An insert of kind `vst3` is a plugin installed on the computer: `plugin {id, name, vendor,
//! version, file?}` identifies it by class id (never by path), `preset` is a `.vstpreset` in the
//! project directory and `params` holds knob positions 0..=1 by parameter number. The project
//! doesn't contain the plugin: where it isn't installed the render fails and names it.
//!
//! # Timeline
//!
//! - `edits`: ripple cuts `{op: "cut", start, end, reason?, by?}`, half-open `[start, end)` in
//!   **source** samples (the tracks' own time, before any edit; every cut is given in that same
//!   time, whatever other cuts exist). They apply to every track. The renderer normalizes them
//!   (sorted, overlapping or touching cuts merged) and removes them from each track's audio before
//!   any processing, with an equal-power crossfade of `crossfade_ms` (default 10) at each join
//!   (crate `tapehand-timeline`).
//! - `automation`: `{target, at, value_db | value, glide_ms?}`. `at` is in **output** samples
//!   (the rendered, post-edit timeline: what you hear at that sample of the output file), so
//!   automation is written against the edited result and doesn't move when audio is cut before
//!   it. `target` is a public control address (`ch/<track-id>/main/gain`, ...); the CLI checks
//!   and resolves it, since this crate has no engine dependency.
//!
//! Track `file` paths are relative to the directory holding the project file ([resolve]).
//! Forward slashes work on every platform. Absolute paths (`/x`, `\\x`, `C:...`) and `..`
//! components are rejected by validation, so a project only reaches files at or below its own
//! directory and stays portable when the folder moves.
//!
//! The file is UTF-8 JSON; a leading byte-order mark (Windows PowerShell 5.1 writes one) is
//! ignored.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The project format version this build reads and writes.
pub const VERSION: u32 = 1;
/// The only sample rate projects use for now.
pub const SAMPLE_RATE: u32 = 48_000;
/// Most tracks a project may have (the engine's channel limit).
pub const MAX_TRACKS: usize = 64;
/// Highest accepted track gain. Anything at or below -96 dB is silence.
pub const MAX_GAIN_DB: f64 = 24.0;
/// Default crossfade at each edit join, in ms.
pub const DEFAULT_CROSSFADE_MS: f64 = 10.0;
/// Longest accepted crossfade and glide, in ms.
pub const MAX_CROSSFADE_MS: f64 = 1_000.0;
pub const MAX_GLIDE_MS: f64 = 3_600_000.0;
/// Latest accepted time: 24 h at 48 kHz (keeps every sample count far from overflow).
pub const MAX_TIME: u64 = 24 * 3600 * SAMPLE_RATE as u64;

/// Most buses a project may have (the engine's non-main buses).
pub const MAX_BUSES: usize = 7;
/// Most inserts per track or bus (the engine's insert chain).
pub const MAX_INSERTS: usize = 16;
/// Most clips per track.
pub const MAX_CLIPS: usize = 1024;
/// Latest accepted end of a clip, and longest program length: 6 h at 48 kHz (a looped clip is
/// rendered into memory, so its length can't be left open-ended).
pub const MAX_CLIP_END: u64 = 6 * 3600 * SAMPLE_RATE as u64;
/// Default crossfade at each seam of a loop, in ms.
pub const DEFAULT_LOOP_CROSSFADE_MS: f64 = 10.0;
/// Longest accepted clip fade, in ms.
pub const MAX_FADE_MS: f64 = 600_000.0;
/// Longest accepted master tail, in ms.
pub const MAX_TAIL_MS: f64 = 60_000.0;
/// Lowest accepted gain where a level in dB is stored (track, send, bus, master): anything at or
/// below -96 dB is silence anyway.
pub const MIN_GAIN_DB: f64 = -200.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Project {
    /// Format version (1).
    pub version: u32,
    /// Render rate in Hz (48000).
    pub sample_rate: u32,
    pub tracks: Vec<Track>,
    /// Buses fed by track sends: effect returns and separate mixes (at most [MAX_BUSES]). Omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buses: Vec<Bus>,
    /// Master settings. Omitted when all default.
    #[serde(default, skip_serializing_if = "Master::is_default")]
    pub master: Master,
    /// Edits and automation (module docs). Optional; omitted when empty.
    #[serde(default, skip_serializing_if = "Timeline::is_default")]
    pub timeline: Timeline,
    /// Every applied write op with what it changed, oldest first (`tapeh undo` walks it back).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<HistoryEntry>,
}

/// What a track is (informational for now; agents and presets use it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Voice,
    Music,
    Sfx,
    #[default]
    Other,
}
impl Role {
    pub fn is_default(&self) -> bool { *self == Role::Other }
}

/// How a track's stereo file is read: `left` / `right` = that channel on both sides (one mic per
/// side of a stereo recording), `sum` = (L + R) / 2 on both, `none` = as is (default). A mono
/// file plays on both sides either way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Mono {
    #[default]
    None,
    Left,
    Right,
    Sum,
}
impl Mono {
    pub fn is_none(&self) -> bool { *self == Mono::None }
}

/// An insert processor: a built-in one, or an installed plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InsertKind {
    /// Channel strip: trim, 80 Hz HPF, compressor (drive / density), de-esser, LF / HF detail,
    /// expander, output.
    Broadcast,
    /// Neural noise removal with an optional voice-activity gate. Adds latency (compensated).
    VoiceClean,
    /// Equaliser: low and high cut, two shelves, three bells.
    Eq,
    /// Compressor with a soft knee, make-up gain and a dry / wet mix.
    Compressor,
    /// Reverb.
    Reverb,
    /// Repeating echoes, optionally alternating left and right.
    Delay,
    /// A VST3 plugin installed on this computer (`plugin` says which).
    Vst3,
    /// The same, a CLAP plugin.
    Clap,
}
impl InsertKind {
    /// The built-in ones.
    pub const BUILT_IN: [InsertKind; 6] =
        [InsertKind::Broadcast, InsertKind::VoiceClean, InsertKind::Eq, InsertKind::Compressor, InsertKind::Reverb, InsertKind::Delay];
    pub fn as_str(self) -> &'static str {
        match self {
            InsertKind::Broadcast => "broadcast",
            InsertKind::VoiceClean => "voice_clean",
            InsertKind::Eq => "eq",
            InsertKind::Compressor => "compressor",
            InsertKind::Reverb => "reverb",
            InsertKind::Delay => "delay",
            InsertKind::Vst3 => "vst3",
            InsertKind::Clap => "clap",
        }
    }
    /// An installed plugin, not one of tapeh's own.
    pub fn is_plugin(self) -> bool { matches!(self, InsertKind::Vst3 | InsertKind::Clap) }
}

/// Which plugin a `vst3` or `clap` insert is. The id finds it; the rest is for people, and to notice another
/// version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PluginRef {
    /// Its id, the same on every computer. VST3: the class id, 32 hex digits. CLAP: a name like
    /// `org.surge-synth-team.surge-xt`.
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vendor: String,
    /// The version it had when it was added.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    /// The name of the file it was in, when that doesn't tell which plugin it is (many plugins in
    /// one file): where to look first.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file: String,
}

/// An insert on the chain of a track or bus (processed in list order, before the fader).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Insert {
    /// `[a-z0-9_-]{1,32}`, unique in the chain.
    pub id: String,
    pub kind: InsertKind,
    /// Kinds `vst3` and `clap`: the plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<PluginRef>,
    /// Kinds `vst3` and `clap`: a preset file it starts from, relative to the project file's
    /// directory (inside it); `params` are set on top. A `.vstpreset` for VST3, the plugin's own
    /// format for CLAP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// Parameter values by the processor's parameter id, in its own units; missing ones keep
    /// their default. Names and ranges are checked by `tapehand-ops`. A plugin's are keyed by
    /// parameter number: a VST3's hold the knob's position, 0..=1, a CLAP's the value itself.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, f64>,
    /// Bypassed (latency kept, see the engine docs).
    #[serde(default, skip_serializing_if = "is_false")]
    pub bypass: bool,
}

/// Where a send is taken from the track.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Tap {
    /// The track's input, before the inserts.
    Input,
    /// After the inserts, before the fader.
    Pre,
    /// After the fader, pan and mute (default).
    #[default]
    Post,
}
impl Tap {
    pub fn is_default(&self) -> bool { *self == Tap::Post }
}

/// A track's send to a bus.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Send {
    /// A bus id from `buses`.
    pub bus: String,
    /// Send level in dB (default 0).
    #[serde(default)]
    pub level_db: f64,
    #[serde(default, skip_serializing_if = "Tap::is_default")]
    pub tap: Tap,
}

/// A bus (spec §6.3): the sum of the sends to it, through its inserts and fader. With `return` it
/// is an effect return: added to the main mix ahead of the master fader, so a reverb on it is
/// shared by every track that sends to it. Without, it is a separate mix (a mix-minus, a stem),
/// heard only when it is rendered on its own (`tapeh render --bus <id>`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Bus {
    /// `[a-z0-9_-]{1,32}`, unique. `main` is reserved for the main mix.
    pub id: String,
    #[serde(default)]
    pub gain_db: f64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mute: bool,
    /// Add the bus to the main mix (an effect return).
    #[serde(default, rename = "return", skip_serializing_if = "is_false")]
    pub returns: bool,
    /// The bus's effects, before its fader. Kinds with a latency (`voice_clean`) aren't allowed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inserts: Vec<Insert>,
}

/// Loudness target for the master (the render normalizes to it in two passes; see `tapehand-ops`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Loudness {
    /// Integrated loudness target, LUFS (podcast -16, music -14).
    pub target_lufs: f64,
    /// True-peak ceiling, dBTP (default -1).
    #[serde(default = "default_true_peak")]
    pub true_peak_dbtp: f64,
}
fn default_true_peak() -> f64 { -1.0 }

/// The master true-peak limiter (on when present).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Limiter {
    /// Ceiling in dBTP (-6..=-1, default -1).
    #[serde(default = "default_true_peak")]
    pub ceiling_dbtp: f64,
}

/// Master (main mix) settings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Master {
    /// Master fader, dB.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub gain_db: f64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mute: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loudness: Option<Loudness>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limiter: Option<Limiter>,
    /// Extra render time after the longest track, ms (for effects that ring on).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tail_ms: f64,
    /// Voice ducker parameters by id (depth, threshold, range, band_lo, band_hi, attack, hold,
    /// release); missing ones keep the engine default. Who ducks whom is `tracks[].duck_by`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ducker: BTreeMap<String, f64>,
}
impl Master {
    pub fn is_default(&self) -> bool { *self == Self::default() }
}

/// One undo step: the value a JSON pointer `path` held before the op (or that it was absent).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    /// RFC 6901 JSON pointer into the project (history excluded).
    pub path: String,
    /// The value before (when not absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<serde_json::Value>,
    /// The path did not exist before (undo removes it).
    #[serde(default, skip_serializing_if = "is_false")]
    pub absent: bool,
}

/// An applied write op (spec §6.3 `history`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryEntry {
    /// Op name, e.g. `set`.
    pub op: String,
    /// The op's arguments as applied.
    pub args: serde_json::Value,
    /// What the op changed, as the values before: applying these restores the project.
    pub undo: Vec<Patch>,
}

fn is_false(b: &bool) -> bool { !*b }
fn is_zero(v: &f64) -> bool { *v == 0.0 }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Timeline {
    /// Ripple edits, as given (not merged: `tapeh edit uncut` needs them; the renderer
    /// normalizes them).
    #[serde(default)]
    pub edits: Vec<Edit>,
    #[serde(default)]
    pub automation: Vec<Automation>,
    /// Crossfade at each edit join, ms (0 = hard joins).
    #[serde(default = "default_crossfade_ms")]
    pub crossfade_ms: f64,
    /// Program length in output samples (e.g. the picture's length): the render is exactly this
    /// long, padded or cut off. Absent: it ends with the longest track, plus the tail.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_time")]
    #[schemars(schema_with = "opt_time_schema")]
    pub length: Option<u64>,
}

fn default_crossfade_ms() -> f64 { DEFAULT_CROSSFADE_MS }

impl Default for Timeline {
    fn default() -> Self { Self { edits: Vec::new(), automation: Vec::new(), crossfade_ms: DEFAULT_CROSSFADE_MS, length: None } }
}
impl Timeline {
    pub fn is_default(&self) -> bool { *self == Self::default() }
}

/// What an edit does. Only ripple cuts so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EditOp {
    Cut,
}

/// A ripple edit, in source samples (module docs).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub op: EditOp,
    /// First removed sample.
    #[serde(with = "time")]
    #[schemars(schema_with = "time_schema")]
    pub start: u64,
    /// One past the last removed sample (`end > start`).
    #[serde(with = "time")]
    #[schemars(schema_with = "time_schema")]
    pub end: u64,
    /// Why (free text, e.g. "silence").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Who made it (free text, e.g. "agent").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// A value for a non-dB target: a number (pan) or a switch (mute).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum AutoValue {
    Bool(bool),
    Number(f64),
}

/// A timed change of a control target (module docs).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Automation {
    /// Public control address, e.g. `ch/host/main/gain`.
    pub target: String,
    /// Output (post-edit) sample where the change starts.
    #[serde(with = "time")]
    #[schemars(schema_with = "time_schema")]
    pub at: u64,
    /// Gain targets: the level in dB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_db: Option<f64>,
    /// Other targets: pan -1..=1, mute true / false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<AutoValue>,
    /// Glide to the value over this many ms (gain and pan; 0 or absent = a step at `at`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glide_ms: Option<f64>,
}

/// Parse a time string (module docs: `"hh:mm:ss[.fff]"`, `"mm:ss[.fff]"`, `"12.5s"`, `"250ms"`)
/// into samples, exactly. A string of digits alone is ambiguous and gives None ([is_bare_number]);
/// integer samples are JSON numbers.
pub fn parse_time(s: &str) -> Option<u64> {
    const SPMS: u64 = SAMPLE_RATE as u64 / 1000;
    let s = s.trim();
    if s.is_empty() || s.len() > 32 { return None; }
    if let Some((n, rate)) = s.split_once("f@") {
        if n.is_empty() || n.len() > 12 || !n.bytes().all(|b| b.is_ascii_digit()) { return None; }
        let (num, den) = parse_frame_rate(rate)?;
        // round(n * 48000 * den / num), halves up, exact
        let (n, num, den) = (n.parse::<u128>().ok()?, num as u128, den as u128);
        return u64::try_from((2 * n * SAMPLE_RATE as u128 * den + num) / (2 * num)).ok();
    }
    if let Some(v) = s.strip_suffix("ms") {
        if v.is_empty() || v.len() > 15 || !v.bytes().all(|b| b.is_ascii_digit()) { return None; }
        return v.parse::<u64>().ok()?.checked_mul(SPMS);
    }
    let (clock, s) = match s.strip_suffix('s') {
        Some(v) => (false, v),
        None => (true, s),
    };
    // clock time needs a colon (digits alone are ambiguous); seconds with a unit must have none
    if clock != s.contains(':') { return None; }
    let (whole, frac) = match s.split_once('.') {
        Some((w, f)) if !f.is_empty() => (w, f),
        Some(_) => return None,
        None => (s, ""),
    };
    if frac.len() > 3 || !frac.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let parts: Vec<&str> = whole.split(':').collect();
    if parts.len() > 3 || parts.iter().any(|p| p.is_empty() || p.len() > 12 || !p.bytes().all(|b| b.is_ascii_digit())) { return None; }
    let nums: Vec<u64> = parts.iter().map(|p| p.parse().ok()).collect::<Option<_>>()?;
    // minutes and seconds below 60 when a larger unit is given
    if nums.len() >= 2 && nums[1..].iter().any(|v| *v >= 60) { return None; }
    let secs = nums.iter().try_fold(0u64, |acc, v| acc.checked_mul(60)?.checked_add(*v))?;
    let ms = format!("{frac:0<3}").parse::<u64>().ok()?;
    secs.checked_mul(1000)?.checked_add(ms)?.checked_mul(SPMS)
}

/// A video frame rate as a fraction: `"25"`, `"30000/1001"`, or an NTSC rate by its usual decimal
/// name (`"29.97"` = 30000/1001). None for anything else, including other decimals.
pub fn parse_frame_rate(s: &str) -> Option<(u32, u32)> {
    let int = |v: &str| if !v.is_empty() && v.len() <= 9 && v.bytes().all(|b| b.is_ascii_digit()) { v.parse::<u32>().ok() } else { None };
    let (num, den) = match s.trim() {
        "23.976" | "23.98" => (24_000, 1001),
        "29.97" => (30_000, 1001),
        "59.94" => (60_000, 1001),
        "119.88" => (120_000, 1001),
        t => match t.split_once('/') {
            Some((a, b)) => (int(a)?, int(b)?),
            None => (int(t)?, 1),
        },
    };
    // 1..=1000 frames per second
    (den > 0 && num >= den && num as u64 <= 1000 * den as u64).then_some((num, den))
}

/// A string of digits with at most one `.` and nothing else: the ambiguous time [parse_time]
/// rejects (samples or seconds?).
pub fn is_bare_number(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty() && s.bytes().any(|b| b.is_ascii_digit()) && s.bytes().all(|b| b.is_ascii_digit() || b == b'.') && s.bytes().filter(|b| *b == b'.').count() <= 1
}

/// JSON Schema of a time field: integer samples at 48 kHz, or a time string.
pub fn time_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "description": "Integer samples at 48 kHz, or a string: clock time \"hh:mm:ss.fff\" / \"mm:ss.fff\", or a unit, \"12.5s\" / \"250ms\", or a video frame at a frame rate, \"120f@29.97\" / \"120f@25\" (digits alone are rejected as ambiguous).",
        "anyOf": [
            { "type": "integer", "minimum": 0 },
            { "type": "string" }
        ]
    })
}

/// [time_schema] for an optional time.
pub fn opt_time_schema(g: &mut schemars::SchemaGenerator) -> schemars::Schema {
    let mut s = time_schema(g);
    if let Some(a) = s.get_mut("anyOf").and_then(|v| v.as_array_mut()) { a.push(serde_json::json!({ "type": "null" })); }
    s
}

/// Serde for times: integer samples or a time string in, integer samples out. Public so
/// operation arguments read times the same way (`#[serde(with = "tapehand_project::time")]`).
pub mod time {
    use serde::{de, Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> { s.serialize_u64(*v) }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum T {
            Int(u64),
            Text(String),
        }
        const FORMS: &str = "integer samples, \"hh:mm:ss.fff\", \"mm:ss.fff\", \"12.5s\", \"250ms\" or \"120f@29.97\"";
        match T::deserialize(d).map_err(|_| de::Error::custom(format!("a time is {FORMS}")))? {
            T::Int(v) => Ok(v),
            T::Text(s) if super::is_bare_number(&s) => Err(de::Error::custom(format!(
                "{s:?} is ambiguous (samples or seconds?): write samples as a number, or a time with a unit or colons ({FORMS})"))),
            T::Text(s) => super::parse_time(&s).ok_or_else(|| de::Error::custom(format!("{s:?} is not a time ({FORMS})"))),
        }
    }
}

/// [time] for an optional time (absent or null = None).
pub mod opt_time {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<u64>, s: S) -> Result<S::Ok, S::Error> { v.serialize(s) }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
        #[derive(Deserialize)]
        struct T(#[serde(with = "super::time")] u64);
        Ok(Option::<T>::deserialize(d)?.map(|t| t.0))
    }
}

/// A part of an audio file placed on a track (module docs, "Clips").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Clip {
    /// `[a-z0-9_-]{1,32}`, unique on the track.
    pub id: String,
    /// Where the clip starts on the pre-edit timeline.
    #[serde(with = "time")]
    #[schemars(schema_with = "time_schema")]
    pub start: u64,
    /// The clip's own audio file (default: the track's), relative to the project directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// SHA-256 of the clip's own file when it was added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// First sample of the file played (default 0).
    #[serde(default, skip_serializing_if = "is_zero_u64", with = "time")]
    #[schemars(schema_with = "time_schema")]
    pub from: u64,
    /// One past the last sample of the file played (default: the end of the file).
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_time")]
    #[schemars(schema_with = "opt_time_schema")]
    pub to: Option<u64>,
    /// Clip gain in dB (default 0), before the track's inserts and fader.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub gain_db: f64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub fade_in_ms: f64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub fade_out_ms: f64,
    /// Repeat a region of the file until the clip has the wanted length.
    #[serde(default, rename = "loop", skip_serializing_if = "Option::is_none")]
    pub looped: Option<Loop>,
}

/// How a clip loops: it plays from `from` to the loop's `end`, then `[start, end)` again and
/// again. The period is exactly `end - start`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Loop {
    /// First sample of the repeated region, in the file (default: the clip's `from`).
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_time")]
    #[schemars(schema_with = "opt_time_schema")]
    pub start: Option<u64>,
    /// One past the region's last sample, in the file (default: the clip's `to`).
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_time")]
    #[schemars(schema_with = "opt_time_schema")]
    pub end: Option<u64>,
    /// The clip's length on the timeline (default: to the end of the program, which needs
    /// `timeline.length`).
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_time")]
    #[schemars(schema_with = "opt_time_schema")]
    pub length: Option<u64>,
    /// Crossfade at each seam, ms (default 10; 0 = hard seams). It uses the audio around the
    /// region: a loop over the whole file has none, so its seams are hard.
    #[serde(default = "default_loop_crossfade_ms")]
    pub crossfade_ms: f64,
}

fn default_loop_crossfade_ms() -> f64 { DEFAULT_LOOP_CROSSFADE_MS }
fn is_zero_u64(v: &u64) -> bool { *v == 0 }

impl Default for Loop {
    fn default() -> Self { Self { start: None, end: None, length: None, crossfade_ms: DEFAULT_LOOP_CROSSFADE_MS } }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Track {
    /// `[a-z0-9_-]{1,32}`, unique in the project. Used in target addresses (`ch/<id>/main/gain`).
    pub id: String,
    /// Audio file, relative to the project file's directory (no absolute paths, no `..`).
    pub file: String,
    /// SHA-256 of the file when it was added (lowercase hex), so a changed file can be noticed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Role::is_default")]
    pub role: Role,
    /// Fader gain in dB (default 0).
    #[serde(default)]
    pub gain_db: f64,
    /// -1 (left) ..= 1 (right), default 0 (centre).
    #[serde(default)]
    pub pan: f64,
    #[serde(default)]
    pub mute: bool,
    #[serde(default, skip_serializing_if = "Mono::is_none")]
    pub mono: Mono,
    /// Insert chain, in processing order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inserts: Vec<Insert>,
    /// Sends to buses (one per bus).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sends: Vec<Send>,
    /// Track ids whose voices duck this track (e.g. a music bed `["host", "guest"]`). The engine
    /// has one ducker key, so every track that ducks names the same set, and a key track is not
    /// ducked itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub duck_by: Vec<String>,
    /// Placed parts of audio files (module docs, "Clips"). Empty: the whole `file` from 0.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<Clip>,
}

impl Track {
    /// Every audio file the track plays, each once: its `file` (unless every clip names its own)
    /// and the clips' own.
    pub fn files(&self) -> Vec<&str> {
        let mut v: Vec<&str> = Vec::new();
        if self.clips.is_empty() { v.push(&self.file); }
        for c in &self.clips {
            let f = c.file.as_deref().unwrap_or(&self.file);
            if !v.contains(&f) { v.push(f); }
        }
        v
    }

    /// The hashes recorded for `file` (one of [Track::files]): the track's for its own file, a
    /// clip's for the file it names.
    pub fn recorded_hashes<'a>(&'a self, file: &'a str) -> impl Iterator<Item = &'a String> + 'a {
        let own = self.sha256.iter().filter(move |_| file == self.file);
        own.chain(self.clips.iter().filter(move |c| c.file.as_deref() == Some(file)).filter_map(|c| c.sha256.as_ref()))
    }
}

#[derive(Debug)]
pub enum ProjectError {
    /// The project file could not be read.
    Io { path: PathBuf, source: std::io::Error },
    /// Not valid JSON, or not the project schema (wrong types, unknown or missing fields).
    Parse(String),
    /// Parsed, but breaks a rule; one message per problem.
    Invalid(Vec<String>),
}

impl ProjectError {
    pub fn is_io(&self) -> bool { matches!(self, ProjectError::Io { .. }) }
}

impl std::fmt::Display for ProjectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProjectError::Io { path, source } => write!(f, "cannot read project {}: {source}", path.display()),
            ProjectError::Parse(m) => write!(f, "invalid project file: {m}"),
            ProjectError::Invalid(v) => write!(f, "invalid project: {}", v.join("; ")),
        }
    }
}

impl std::error::Error for ProjectError {}

/// Is `id` a valid track id (`[a-z0-9_-]{1,32}`)?
pub fn is_valid_id(id: &str) -> bool {
    (1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Is `file` a relative path that stays inside the project directory? Checked on the text,
/// the same way on every platform: no leading `/` or `\`, no drive letter, no `..` component.
pub fn is_contained_path(file: &str) -> bool {
    let b = file.as_bytes();
    let absolute = b.first().is_some_and(|c| *c == b'/' || *c == b'\\') || (b.len() >= 2 && b[1] == b':');
    !absolute && !file.split(['/', '\\']).any(|c| c == "..")
}

/// A track's file path resolved against the project file's directory. [Project::validate]
/// guarantees `file` is relative with no `..` ([is_contained_path]).
pub fn resolve(project_dir: &Path, file: &str) -> PathBuf { project_dir.join(file) }

/// The directory a project file's relative paths are resolved against.
pub fn project_dir(project_file: &Path) -> PathBuf {
    match project_file.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// A plugin parameter's key: its number, written plainly.
pub fn plugin_param_id(key: &str) -> Option<u32> { key.parse::<u32>().ok().filter(|n| n.to_string() == key) }

/// The rules for a chain of inserts at `at`, on a `what` (track or bus).
fn check_inserts(chain: &[Insert], at: &str, what: &str, bad: &mut Vec<String>) {
    if chain.len() > MAX_INSERTS {
        bad.push(format!("{at}.inserts: {} inserts (at most {MAX_INSERTS})", chain.len()));
    }
    for (j, ins) in chain.iter().enumerate() {
        let at = format!("{at}.inserts[{j}]");
        if !is_valid_id(&ins.id) {
            bad.push(format!("{at}.id: {:?} must match [a-z0-9_-]{{1,32}}", ins.id));
        } else if chain[..j].iter().any(|u| u.id == ins.id) {
            bad.push(format!("{at}.id: {:?} is used by an earlier insert on this {what}", ins.id));
        }
        for (k, v) in &ins.params {
            if !v.is_finite() { bad.push(format!("{at}.params.{k}: {v} is not finite")); }
        }
        match (&ins.plugin, ins.kind.is_plugin()) {
            (Some(pl), true) => {
                let vst = ins.kind == InsertKind::Vst3;
                if vst && (pl.id.len() != 32 || !pl.id.bytes().all(|b| b.is_ascii_hexdigit())) { bad.push(format!("{at}.plugin.id: {:?} must be 32 hex digits", pl.id)); }
                if !vst && (pl.id.trim().is_empty() || pl.id.chars().any(char::is_control)) { bad.push(format!("{at}.plugin.id: {:?} must be the id of a CLAP plugin", pl.id)); }
                for (k, v) in &ins.params {
                    if plugin_param_id(k).is_none() { bad.push(format!("{at}.params: {k:?} must be the number of a plugin parameter")); }
                    if vst && v.is_finite() && !(0.0..=1.0).contains(v) { bad.push(format!("{at}.params.{k}: {v} is outside 0..=1 (the position of the plugin's knob)")); }
                }
            }
            (None, true) => bad.push(format!("{at}: kind {} needs plugin {{id, name}}", ins.kind.as_str())),
            (Some(_), false) => bad.push(format!("{at}.plugin: only for kinds vst3 and clap, not {}", ins.kind.as_str())),
            (None, false) => {}
        }
        if let Some(f) = &ins.preset {
            if !ins.kind.is_plugin() { bad.push(format!("{at}.preset: only for kinds vst3 and clap, not {}", ins.kind.as_str())); }
            if f.trim().is_empty() || !is_contained_path(f) { bad.push(format!("{at}.preset: {f:?} must be a relative path inside the project directory")); }
        }
    }
}

impl Project {
    /// An empty project (no tracks yet): what `tapeh init` writes.
    pub fn new() -> Self {
        Self { version: VERSION, sample_rate: SAMPLE_RATE, tracks: Vec::new(), buses: Vec::new(), master: Master::default(),
               timeline: Timeline::default(), history: Vec::new() }
    }

    /// Parse and validate project JSON (every rule, [Project::validate]).
    pub fn from_json(text: &str) -> Result<Self, ProjectError> {
        let p = Self::parse(text)?;
        p.validate()?;
        Ok(p)
    }

    /// Parse and validate project JSON as a draft ([Project::validate_draft]: no tracks yet is
    /// fine).
    pub fn from_json_draft(text: &str) -> Result<Self, ProjectError> {
        let p = Self::parse(text)?;
        p.validate_draft()?;
        Ok(p)
    }

    fn parse(text: &str) -> Result<Self, ProjectError> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        serde_json::from_str(text).map_err(|e| ProjectError::Parse(e.to_string()))
    }

    fn read_text(path: &Path) -> Result<String, ProjectError> {
        let bytes = std::fs::read(path).map_err(|source| ProjectError::Io { path: path.to_path_buf(), source })?;
        // readable but not text: a content problem (validation), not I/O
        String::from_utf8(bytes).map_err(|e| ProjectError::Parse(format!("not UTF-8 text ({e})")))
    }

    /// Read, parse and validate a project file.
    pub fn load(path: &Path) -> Result<Self, ProjectError> { Self::from_json(&Self::read_text(path)?) }

    /// Read, parse and validate a project file as a draft ([Project::validate_draft]).
    pub fn load_draft(path: &Path) -> Result<Self, ProjectError> { Self::from_json_draft(&Self::read_text(path)?) }

    /// The file text: pretty printed (two-space indent), fields in schema order, maps sorted,
    /// ending in a newline. Stable, so diffs between versions are readable.
    pub fn to_pretty_json(&self) -> String {
        let mut s = serde_json::to_string_pretty(self).expect("a project serializes");
        s.push('\n');
        s
    }

    /// Check every rule; reports all problems at once.
    pub fn validate(&self) -> Result<(), ProjectError> {
        let mut bad = Vec::new();
        if self.tracks.is_empty() {
            bad.push("tracks: a project needs at least one track".into());
        }
        self.check(&mut bad);
        if bad.is_empty() { Ok(()) } else { Err(ProjectError::Invalid(bad)) }
    }

    /// [Project::validate] without "at least one track": a project being set up.
    pub fn validate_draft(&self) -> Result<(), ProjectError> {
        let mut bad = Vec::new();
        self.check(&mut bad);
        if bad.is_empty() { Ok(()) } else { Err(ProjectError::Invalid(bad)) }
    }

    fn check(&self, bad: &mut Vec<String>) {
        if self.version != VERSION {
            bad.push(format!("version: {} is not supported (this build reads version {VERSION})", self.version));
        }
        if self.sample_rate != SAMPLE_RATE {
            bad.push(format!("sample_rate: {} Hz is not supported (the render rate is {SAMPLE_RATE}; track files at other rates are resampled on load)", self.sample_rate));
        }
        if self.tracks.len() > MAX_TRACKS {
            bad.push(format!("tracks: {} tracks (at most {MAX_TRACKS})", self.tracks.len()));
        }
        let gain_ok = |g: f64| g.is_finite() && (MIN_GAIN_DB..=MAX_GAIN_DB).contains(&g);
        // buses first: sends refer to them
        if self.buses.len() > MAX_BUSES {
            bad.push(format!("buses: {} buses (at most {MAX_BUSES})", self.buses.len()));
        }
        for (i, b) in self.buses.iter().enumerate() {
            let at = format!("buses[{i}]");
            if !is_valid_id(&b.id) || b.id == "main" {
                bad.push(format!("{at}.id: {:?} must match [a-z0-9_-]{{1,32}} and not be \"main\"", b.id));
            } else if self.buses[..i].iter().any(|u| u.id == b.id) {
                bad.push(format!("{at}.id: {:?} is used by an earlier bus", b.id));
            }
            if !gain_ok(b.gain_db) { bad.push(format!("{at}.gain_db: {} is outside {MIN_GAIN_DB}..={MAX_GAIN_DB}", b.gain_db)); }
            check_inserts(&b.inserts, &at, "bus", bad);
        }
        let mut duck_set: Option<(usize, Vec<&str>)> = None;
        for (i, t) in self.tracks.iter().enumerate() {
            let at = format!("tracks[{i}]");
            if !is_valid_id(&t.id) {
                bad.push(format!("{at}.id: {:?} must match [a-z0-9_-]{{1,32}}", t.id));
            } else if self.tracks[..i].iter().any(|u| u.id == t.id) {
                bad.push(format!("{at}.id: {:?} is used by an earlier track", t.id));
            }
            if t.file.trim().is_empty() {
                bad.push(format!("{at}.file: empty"));
            } else if !is_contained_path(&t.file) {
                bad.push(format!("{at}.file: {:?} must be relative to the project directory, without '..'", t.file));
            }
            if let Some(h) = &t.sha256 {
                if h.len() != 64 || !h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
                    bad.push(format!("{at}.sha256: not 64 lowercase hex digits"));
                }
            }
            if !t.gain_db.is_finite() || t.gain_db > MAX_GAIN_DB {
                bad.push(format!("{at}.gain_db: {} (at most {MAX_GAIN_DB})", t.gain_db));
            }
            if !(-1.0..=1.0).contains(&t.pan) {
                bad.push(format!("{at}.pan: {} is outside -1..=1", t.pan));
            }
            check_inserts(&t.inserts, &at, "track", bad);
            for (j, s) in t.sends.iter().enumerate() {
                let at = format!("{at}.sends[{j}]");
                if !self.buses.iter().any(|b| b.id == s.bus) {
                    bad.push(format!("{at}.bus: no bus {:?} in buses", s.bus));
                } else if t.sends[..j].iter().any(|u| u.bus == s.bus) {
                    bad.push(format!("{at}.bus: {:?} already has a send from this track", s.bus));
                }
                if !gain_ok(s.level_db) { bad.push(format!("{at}.level_db: {} is outside {MIN_GAIN_DB}..={MAX_GAIN_DB}", s.level_db)); }
            }
            for (j, k) in t.duck_by.iter().enumerate() {
                let at = format!("{at}.duck_by[{j}]");
                if *k == t.id {
                    bad.push(format!("{at}: a track can't duck itself"));
                } else if !self.tracks.iter().any(|u| u.id == *k) {
                    bad.push(format!("{at}: no track {k:?}"));
                } else if t.duck_by[..j].contains(k) {
                    bad.push(format!("{at}: {k:?} is listed twice"));
                }
            }
            self.check_clips(t, &at, bad);
            if !t.duck_by.is_empty() {
                let mut set: Vec<&str> = t.duck_by.iter().map(String::as_str).collect();
                set.sort_unstable();
                set.dedup();
                match &duck_set {
                    None => duck_set = Some((i, set)),
                    Some((first, s)) if *s != set => bad.push(format!(
                        "{at}.duck_by: {:?} differs from tracks[{first}].duck_by {s:?} (the engine has one ducker key: every ducked track names the same voices)", t.duck_by)),
                    _ => {}
                }
            }
        }
        if let Some((_, keys)) = &duck_set {
            for (i, t) in self.tracks.iter().enumerate() {
                if keys.contains(&t.id.as_str()) && !t.duck_by.is_empty() {
                    bad.push(format!("tracks[{i}].duck_by: {:?} ducks other tracks, so it can't be ducked itself", t.id));
                }
            }
        }
        let m = &self.master;
        if !gain_ok(m.gain_db) { bad.push(format!("master.gain_db: {} is outside {MIN_GAIN_DB}..={MAX_GAIN_DB}", m.gain_db)); }
        if let Some(l) = &m.loudness {
            if !(l.target_lufs.is_finite() && (-70.0..=0.0).contains(&l.target_lufs)) {
                bad.push(format!("master.loudness.target_lufs: {} is outside -70..=0", l.target_lufs));
            }
            if !(l.true_peak_dbtp.is_finite() && (-20.0..=0.0).contains(&l.true_peak_dbtp)) {
                bad.push(format!("master.loudness.true_peak_dbtp: {} is outside -20..=0", l.true_peak_dbtp));
            }
        }
        if let Some(l) = &m.limiter {
            if !l.ceiling_dbtp.is_finite() { bad.push(format!("master.limiter.ceiling_dbtp: {} is not finite", l.ceiling_dbtp)); }
        }
        if !(0.0..=MAX_TAIL_MS).contains(&m.tail_ms) {
            bad.push(format!("master.tail_ms: {} is outside 0..={MAX_TAIL_MS}", m.tail_ms));
        }
        for (k, v) in &m.ducker {
            if !v.is_finite() { bad.push(format!("master.ducker.{k}: {v} is not finite")); }
        }
        let tl = &self.timeline;
        if !(0.0..=MAX_CROSSFADE_MS).contains(&tl.crossfade_ms) {
            bad.push(format!("timeline.crossfade_ms: {} is outside 0..={MAX_CROSSFADE_MS}", tl.crossfade_ms));
        }
        if let Some(n) = tl.length {
            if n == 0 || n > MAX_CLIP_END { bad.push(format!("timeline.length: {n} is outside 1..={MAX_CLIP_END} (6 h)")); }
        }
        for (i, e) in tl.edits.iter().enumerate() {
            let at = format!("timeline.edits[{i}]");
            if e.start >= e.end {
                bad.push(format!("{at}: start {} must be before end {}", e.start, e.end));
            }
            if e.end > MAX_TIME {
                bad.push(format!("{at}.end: {} is past the 24 h limit ({MAX_TIME})", e.end));
            }
            for (name, text) in [("reason", &e.reason), ("by", &e.by)] {
                if text.as_ref().is_some_and(|t| t.len() > 256) { bad.push(format!("{at}.{name}: longer than 256 bytes")); }
            }
        }
        for (i, a) in tl.automation.iter().enumerate() {
            let at = format!("timeline.automation[{i}]");
            if a.target.trim().is_empty() { bad.push(format!("{at}.target: empty")); }
            if a.at > MAX_TIME { bad.push(format!("{at}.at: {} is past the 24 h limit ({MAX_TIME})", a.at)); }
            match (a.value_db, a.value) {
                (Some(_), Some(_)) => bad.push(format!("{at}: give value_db or value, not both")),
                (None, None) => bad.push(format!("{at}: value_db (gain targets) or value (pan, mute) is required")),
                (Some(db), None) if !db.is_finite() || db > MAX_GAIN_DB => bad.push(format!("{at}.value_db: {db} (at most {MAX_GAIN_DB})")),
                (None, Some(AutoValue::Number(v))) if !v.is_finite() => bad.push(format!("{at}.value: {v} is not finite")),
                _ => {}
            }
            if let Some(g) = a.glide_ms {
                if !(0.0..=MAX_GLIDE_MS).contains(&g) { bad.push(format!("{at}.glide_ms: {g} is outside 0..={MAX_GLIDE_MS}")); }
            }
        }
    }
}

impl Project {
    /// The clip rules that don't need the audio files (positions against a file's length are
    /// checked when it is read).
    fn check_clips(&self, t: &Track, at: &str, bad: &mut Vec<String>) {
        if t.clips.len() > MAX_CLIPS { bad.push(format!("{at}.clips: {} clips (at most {MAX_CLIPS})", t.clips.len())); }
        for (j, c) in t.clips.iter().enumerate() {
            let at = format!("{at}.clips[{j}]");
            if !is_valid_id(&c.id) {
                bad.push(format!("{at}.id: {:?} must match [a-z0-9_-]{{1,32}}", c.id));
            } else if t.clips[..j].iter().any(|u| u.id == c.id) {
                bad.push(format!("{at}.id: {:?} is used by an earlier clip on this track", c.id));
            }
            if let Some(f) = &c.file {
                if f.trim().is_empty() {
                    bad.push(format!("{at}.file: empty"));
                } else if !is_contained_path(f) {
                    bad.push(format!("{at}.file: {f:?} must be relative to the project directory, without '..'"));
                }
            }
            if let Some(h) = &c.sha256 {
                if h.len() != 64 || !h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) { bad.push(format!("{at}.sha256: not 64 lowercase hex digits")); }
                if c.file.is_none() { bad.push(format!("{at}.sha256: only for a clip with its own file")); }
            }
            if !c.gain_db.is_finite() || !(MIN_GAIN_DB..=MAX_GAIN_DB).contains(&c.gain_db) {
                bad.push(format!("{at}.gain_db: {} is outside {MIN_GAIN_DB}..={MAX_GAIN_DB}", c.gain_db));
            }
            for (name, v) in [("fade_in_ms", c.fade_in_ms), ("fade_out_ms", c.fade_out_ms)] {
                if !(0.0..=MAX_FADE_MS).contains(&v) { bad.push(format!("{at}.{name}: {v} is outside 0..={MAX_FADE_MS}")); }
            }
            if c.to.is_some_and(|to| to <= c.from) { bad.push(format!("{at}: from {} must be before to {}", c.from, c.to.unwrap_or(0))); }
            let length = match &c.looped {
                None => c.to.map(|to| to.saturating_sub(c.from)),
                Some(l) => {
                    if let (Some(s), Some(e)) = (l.start, l.end) {
                        if s >= e { bad.push(format!("{at}.loop: start {s} must be before end {e}")); }
                    }
                    if l.length == Some(0) { bad.push(format!("{at}.loop.length: 0")); }
                    if l.length.is_none() && self.timeline.length.is_none() {
                        bad.push(format!("{at}.loop: give a length, or set the program length (timeline.length) to loop to its end"));
                    }
                    if !(0.0..=MAX_CROSSFADE_MS).contains(&l.crossfade_ms) {
                        bad.push(format!("{at}.loop.crossfade_ms: {} is outside 0..={MAX_CROSSFADE_MS}", l.crossfade_ms));
                    }
                    l.length
                }
            };
            if c.start.saturating_add(length.unwrap_or(0)) > MAX_CLIP_END {
                bad.push(format!("{at}: ends past the 6 h limit for clips ({MAX_CLIP_END} samples)"));
            }
        }
    }
}

impl Default for Project {
    fn default() -> Self { Self::new() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_times() {
        // 48000 / 30 = 1600 samples a frame; 48000 / 25 = 1920
        assert_eq!(parse_time("120f@30"), Some(192_000));
        assert_eq!(parse_time("1f@25"), Some(1920));
        // 29.97 = 30000/1001: 1601.6 samples a frame. Each index is rounded on its own.
        for (n, want) in [(0, 0), (1, 1602), (2, 3203), (3, 4805), (5, 8008), (1800, 2_882_880), (107_892, 172_799_827)] {
            assert_eq!(parse_time(&format!("{n}f@29.97")), Some(want), "frame {n}");
            assert_eq!(parse_time(&format!("{n}f@30000/1001")), Some(want), "frame {n}");
        }
        assert_eq!(parse_time("24f@23.976"), Some(48_048));
        assert_eq!(parse_time("24f@23.98"), parse_time("24f@24000/1001"));
        for bad in ["120f", "120f@", "f@30", "1.5f@30", "-1f@30", "10f@0", "10f@30/0", "10f@29.9", "10f@1/2", "10f@2000", "10f@30/", "99999999999999f@30"] {
            assert_eq!(parse_time(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn clips_round_trip_and_stay_out_of_projects_without_them() {
        let text = r#"{"version": 1, "sample_rate": 48000, "tracks": [
            {"id": "vo", "file": "a.wav", "clips": [{"id": "l1", "start": "2s"}, {"id": "l2", "start": "120f@30", "file": "b.wav", "from": "250ms", "to": "1s"}]},
            {"id": "bed", "file": "m.wav", "clips": [{"id": "c", "start": 0, "gain_db": -3, "loop": {"start": "1s", "end": "9s"}}]}],
            "timeline": {"length": "60s"}}"#;
        let p = Project::from_json(text).unwrap();
        assert_eq!((p.tracks[0].clips[0].start, p.tracks[0].clips[1].start), (96_000, 192_000));
        assert_eq!((p.tracks[0].clips[1].from, p.tracks[0].clips[1].to), (12_000, Some(48_000)));
        assert_eq!(p.timeline.length, Some(2_880_000));
        let l = p.tracks[1].clips[0].looped.as_ref().unwrap();
        assert_eq!((l.start, l.end, l.length, l.crossfade_ms), (Some(48_000), Some(432_000), None, 10.0));
        assert_eq!(p.tracks[0].files(), ["a.wav", "b.wav"]);
        let out = p.to_pretty_json();
        assert_eq!(Project::from_json(&out).unwrap(), p);
        assert!(!out.contains("fade_in_ms") && !out.contains("null"), "defaults are left out: {out}");
        let plain = Project::from_json(r#"{"version": 1, "sample_rate": 48000, "tracks": [{"id": "a", "file": "a.wav"}]}"#).unwrap().to_pretty_json();
        assert!(!plain.contains("clips") && !plain.contains("length"), "{plain}");
    }

    #[test]
    fn clip_rules() {
        let v = invalid(r#"{"version": 1, "sample_rate": 48000, "timeline": {"length": 0}, "tracks": [{"id": "a", "file": "a.wav", "clips": [
            {"id": "x", "start": 0}, {"id": "x", "start": 0}, {"id": "B", "start": 0},
            {"id": "c", "start": 0, "file": "../b.wav"}, {"id": "d", "start": 0, "from": 10, "to": 10},
            {"id": "e", "start": 0, "loop": {"start": 9, "end": 9, "length": 5}}, {"id": "f", "start": 0, "fade_in_ms": -1},
            {"id": "g", "start": "6:00:01", "to": 5}, {"id": "h", "start": 0, "sha256": "zz"}]}]}"#);
        for needle in ["timeline.length", "clips[1].id", "clips[2].id", "clips[3].file", "clips[4]", "clips[5].loop: start 9", "clips[6].fade_in_ms", "clips[7]: ends past", "clips[8].sha256"] {
            assert!(v.iter().any(|m| m.contains(needle)), "{needle} missing in {v:#?}");
        }
        // a loop needs somewhere to stop
        let open = r#"{"version": 1, "sample_rate": 48000, "tracks": [{"id": "a", "file": "a.wav", "clips": [{"id": "x", "start": 0, "loop": {}}]}]}"#;
        assert!(invalid(open)[0].contains("give a length"));
    }

    fn invalid(json: &str) -> Vec<String> {
        match Project::from_json(json) {
            Err(ProjectError::Invalid(v)) => v,
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn minimal_project_with_defaults() {
        let p = Project::from_json(r#"{"version":1,"sample_rate":48000,"tracks":[{"id":"host","file":"audio/host.wav"}]}"#).unwrap();
        assert_eq!(p.tracks[0], Track { id: "host".into(), file: "audio/host.wav".into(), gain_db: 0.0, pan: 0.0, mute: false, ..Track::default() });
        // round trip through serde
        assert_eq!(Project::from_json(&serde_json::to_string(&p).unwrap()).unwrap(), p);
    }

    #[test]
    fn reports_every_problem() {
        let v = invalid(r#"{"version":2,"sample_rate":44100,"tracks":[
            {"id":"Host","file":"a.wav"},
            {"id":"g","file":"","gain_db":30,"pan":1.5},
            {"id":"g","file":"b.wav"}]}"#);
        let all = v.join("\n");
        for needle in ["version: 2", "sample_rate: 44100", "tracks[0].id", "tracks[1].file", "tracks[1].gain_db", "tracks[1].pan", "tracks[2].id"] {
            assert!(all.contains(needle), "missing {needle:?} in:\n{all}");
        }
        assert_eq!(v.len(), 7);
        assert!(invalid(r#"{"version":1,"sample_rate":48000,"tracks":[]}"#)[0].contains("at least one"));
    }

    #[test]
    fn schema_errors_are_parse_errors() {
        for j in [
            "",
            "{",
            r#"{"version":1,"sample_rate":48000}"#,
            // unknown fields (were `"inserts":[]` on a track and a top-level `"buses":[]` before
            // Stage 4a implemented those; before that `"timeline":{}`)
            r#"{"version":1,"sample_rate":48000,"tracks":[{"id":"a","file":"a.wav","plugins":[]}]}"#,
            r#"{"version":1,"sample_rate":48000,"tracks":[],"returns":[]}"#,
            r#"{"version":1,"sample_rate":48000,"tracks":[],"timeline":{"bogus":1}}"#,
            r#"{"version":1,"sample_rate":48000,"tracks":[{"id":"a","file":"a.wav","gain_db":"loud"}]}"#,
            r#"{"version":1,"sample_rate":48000,"tracks":[{"id":"a","file":"a.wav","gain_db":1e999}]}"#,
            r#"{"version":-1,"sample_rate":48000,"tracks":[]}"#,
        ] {
            assert!(matches!(Project::from_json(j), Err(ProjectError::Parse(_))), "{j}");
        }
    }

    #[test]
    fn bom_is_ignored_and_non_utf8_is_a_parse_error() {
        let j = "\u{feff}{\"version\":1,\"sample_rate\":48000,\"tracks\":[{\"id\":\"a\",\"file\":\"a.wav\"}]}";
        assert_eq!(Project::from_json(j).unwrap().tracks[0].id, "a");
        let dir = std::env::temp_dir().join(format!("tapehand-project-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("bom.tapeh.json");
        std::fs::write(&p, j.as_bytes()).unwrap();
        assert!(Project::load(&p).is_ok(), "BOM-prefixed file loads");
        std::fs::write(&p, b"{\"version\": 1, \xff\xfe}").unwrap();
        assert!(matches!(Project::load(&p), Err(ProjectError::Parse(m)) if m.contains("UTF-8")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn track_paths_must_stay_inside_the_project() {
        for ok in ["a.wav", "audio/a.wav", "audio\\a.wav", "./a.wav", "a..b.wav", "..a.wav"] { assert!(is_contained_path(ok), "{ok:?}"); }
        for bad in ["/abs/a.wav", "\\\\server\\a.wav", "\\a.wav", "C:\\a.wav", "c:a.wav", "../a.wav", "audio/../../a.wav", "audio\\..\\a.wav", ".."] {
            assert!(!is_contained_path(bad), "{bad:?}");
        }
        let v = invalid(r#"{"version":1,"sample_rate":48000,"tracks":[{"id":"a","file":"../x.wav"},{"id":"b","file":"/x.wav"}]}"#);
        assert_eq!(v.len(), 2);
        assert!(v[0].contains("tracks[0].file") && v[1].contains("tracks[1].file"), "{v:?}");
    }

    const T: &str = r#""tracks":[{"id":"host","file":"h.wav"},{"id":"bed","file":"b.wav"}]"#;

    #[test]
    fn timeline_parses_with_defaults_and_time_strings() {
        let p = Project::from_json(&format!(r#"{{"version":1,"sample_rate":48000,{T}}}"#)).unwrap();
        assert_eq!(p.timeline, Timeline::default());
        assert_eq!(p.timeline.crossfade_ms, 10.0);
        assert!(!serde_json::to_string(&p).unwrap().contains("timeline"), "an empty timeline is not written");
        let j = format!(r#"{{"version":1,"sample_rate":48000,{T},"timeline":{{
            "edits":[{{"op":"cut","start":1440000,"end":"00:00:31.000","reason":"silence","by":"agent"}},
                     {{"op":"cut","start":"1:00.5","end":"61.25s"}}],
            "automation":[{{"target":"ch/bed/main/gain","at":0,"value_db":-6,"glide_ms":500}},
                          {{"target":"ch/host/main/mute","at":"1ms","value":true}},
                          {{"target":"ch/host/main/pan","at":96000,"value":-0.5}}],
            "crossfade_ms":5}}}}"#);
        let p = Project::from_json(&j).unwrap();
        let tl = &p.timeline;
        assert_eq!(tl.crossfade_ms, 5.0);
        assert_eq!((tl.edits[0].start, tl.edits[0].end), (1_440_000, 1_488_000));
        assert_eq!(tl.edits[0].reason.as_deref(), Some("silence"));
        assert_eq!((tl.edits[1].start, tl.edits[1].end), (2_904_000, 2_940_000));
        assert_eq!(tl.automation[0].value_db, Some(-6.0));
        assert_eq!(tl.automation[0].glide_ms, Some(500.0));
        assert_eq!((tl.automation[1].at, tl.automation[1].value), (48, Some(AutoValue::Bool(true))));
        assert_eq!(tl.automation[2].value, Some(AutoValue::Number(-0.5)));
        // written back with integer times, and reads back the same
        let out = serde_json::to_string(&p).unwrap();
        assert!(out.contains(r#""end":1488000"#) && !out.contains("00:00:31"), "{out}");
        assert_eq!(Project::from_json(&out).unwrap(), p);
    }

    #[test]
    fn times_are_exact() {
        for (s, want) in [("0s", 0), ("1s", 48_000), ("120s", 5_760_000), ("0.001s", 48), ("1.5s", 72_000), ("01:00", 2_880_000),
                          ("1:02:03.004", ((3600 + 2 * 60 + 3) * 1000 + 4) * 48), ("00:00:00.000", 0), ("90.25s", 4_332_000), (" 2.1s ", 100_800),
                          ("1:30.25", 4_332_000), ("90:00", 259_200_000), ("0ms", 0), ("250ms", 12_000), ("1ms", 48), ("00:00.001", 48)] {
            assert_eq!(parse_time(s), Some(want), "{s:?}");
        }
        for s in ["", "-1", "1.0001", "1:60", "1:2:60.0", "1:2:3:4", "a", "1.", ".5", "1:", ":1", "1e3", "1,5", "99999999999999999999999",
                  "1.0001s", "1.s", ".5s", "s", "ms", "1.5ms", "-1s", "1:30s", "1 s", "1sec", "1S", "1m", "1:00ms", "1e3s"] {
            assert_eq!(parse_time(s), None, "{s:?}");
        }
        // digits alone are ambiguous (samples or seconds?): rejected, and named as such
        for s in ["0", "1", "120", "0.001", "1.5", "90.25", " 2.1 "] {
            assert_eq!(parse_time(s), None, "{s:?}");
            assert!(is_bare_number(s), "{s:?}");
        }
        for s in ["1s", "1:00", "", "a", "1.2.3", "."] { assert!(!is_bare_number(s), "{s:?}"); }
    }

    #[test]
    fn timeline_rules() {
        let v = invalid(&format!(r#"{{"version":1,"sample_rate":48000,{T},"timeline":{{
            "crossfade_ms":-1,
            "edits":[{{"op":"cut","start":10,"end":10}},{{"op":"cut","start":0,"end":999999999999}}],
            "automation":[{{"target":"","at":0,"value_db":1}},
                          {{"target":"ch/host/main/gain","at":0,"value_db":1,"value":1}},
                          {{"target":"ch/host/main/gain","at":0}},
                          {{"target":"ch/host/main/gain","at":0,"value_db":30}},
                          {{"target":"ch/host/main/gain","at":0,"value_db":0,"glide_ms":-5}}]}}}}"#));
        let all = v.join("\n");
        for needle in ["crossfade_ms", "edits[0]: start 10", "edits[1].end", "automation[0].target", "automation[1]: give value_db or value",
                       "automation[2]: value_db", "automation[3].value_db", "automation[4].glide_ms"] {
            assert!(all.contains(needle), "missing {needle:?} in:\n{all}");
        }
        assert_eq!(v.len(), 8, "{all}");
        // schema errors inside the timeline are parse errors
        for tl in [r#"{"edits":[{"op":"trim","start":0,"end":1}]}"#, r#"{"edits":[{"op":"cut","start":0,"end":1,"extra":1}]}"#,
                   r#"{"edits":[{"op":"cut","start":-5,"end":1}]}"#, r#"{"edits":[{"op":"cut","start":"soon","end":1}]}"#,
                   r#"{"automation":[{"target":"x","at":0,"value":"loud"}]}"#, r#"{"automation":[{"target":"x","at":0,"value_db":1,"curve":"s"}]}"#] {
            let j = format!(r#"{{"version":1,"sample_rate":48000,{T},"timeline":{tl}}}"#);
            assert!(matches!(Project::from_json(&j), Err(ProjectError::Parse(_))), "{tl}");
        }
        // a bare-digits time string is a parse error that says why
        for t in [r#""2""#, r#""90.25""#] {
            let j = format!(r#"{{"version":1,"sample_rate":48000,{T},"timeline":{{"automation":[{{"target":"x","at":{t},"value_db":1}}]}}}}"#);
            let e = Project::from_json(&j).unwrap_err();
            assert!(matches!(e, ProjectError::Parse(_)) && e.to_string().contains("ambiguous"), "{t}: {e}");
        }
    }

    #[test]
    fn plugin_inserts() {
        const ID: &str = "0123456789ABCDEF0123456789ABCDEF";
        let with = |ins: &str| Project::from_json(&format!(r#"{{"version":1,"sample_rate":48000,"tracks":[{{"id":"a","file":"a.wav","inserts":[{ins}]}}]}}"#));
        let good = format!(r#"{{"id":"verb","kind":"vst3","plugin":{{"id":"{ID}","name":"Room","vendor":"V","version":"1.2"}},"preset":"presets/hall.vstpreset","params":{{"48":0.25,"1000":1}}}}"#);
        let p = with(&good).unwrap();
        let i = &p.tracks[0].inserts[0];
        assert_eq!((i.kind.as_str(), i.plugin.as_ref().unwrap().name.as_str(), i.params["48"]), ("vst3", "Room", 0.25));
        assert_eq!(Project::from_json(&p.to_pretty_json()).unwrap(), p);
        assert!(!p.to_pretty_json().contains("\"file\": \"\""), "what is empty is left out");
        let bad = |ins: &str, want: &str| {
            let e = with(ins).unwrap_err().to_string();
            assert!(e.contains(want), "{ins}: {e}");
        };
        bad(r#"{"id":"x","kind":"vst3"}"#, "needs plugin");
        bad(&good.replace(ID, "0123"), "32 hex digits");
        bad(&good.replace(ID, &"g".repeat(32)), "32 hex digits");
        bad(&good.replace("\"48\":0.25", "\"Gain\":0.25"), "must be the number of a plugin parameter");
        bad(&good.replace("\"48\":0.25", "\"048\":0.25"), "must be the number of a plugin parameter");
        bad(&good.replace("0.25", "-6"), "outside 0..=1");
        for f in ["../hall.vstpreset", "/hall.vstpreset", "C:\\\\hall.vstpreset", ""] { bad(&good.replace("presets/hall.vstpreset", f), "inside the project directory"); }
        bad(&good.replace("\"vst3\"", "\"reverb\""), "only for kinds vst3 and clap, not reverb");
        // a CLAP plugin's id is a name, and its values are its own
        let clap = r#"{"id":"verb","kind":"clap","plugin":{"id":"org.example.Room","name":"Room"},"preset":"presets/hall.room","params":{"48":-6.5}}"#;
        let i = &with(clap).unwrap().tracks[0].inserts[0];
        assert_eq!((i.kind.as_str(), i.kind.is_plugin(), i.params["48"]), ("clap", true, -6.5));
        bad(r#"{"id":"x","kind":"clap"}"#, "kind clap needs plugin");
        bad(&clap.replace("org.example.Room", " "), "must be the id of a CLAP plugin");
        bad(&clap.replace("org.example.Room", "a\\nb"), "must be the id of a CLAP plugin");
        bad(&clap.replace("\"48\"", "\"Gain\""), "must be the number of a plugin parameter");
        bad(&clap.replace("presets/", "../"), "inside the project directory");
    }

    #[test]
    fn ids_and_paths() {
        assert!(is_valid_id("host_2-b"));
        assert!(is_valid_id(&"a".repeat(32)));
        for bad in ["", "Host", "a b", "é", "a/b", &"a".repeat(33)] { assert!(!is_valid_id(bad), "{bad:?}"); }
        assert_eq!(project_dir(Path::new("demo.tapeh.json")), PathBuf::from("."));
        assert_eq!(resolve(&project_dir(Path::new("p/demo.tapeh.json")), "audio/a.wav"), Path::new("p").join("audio/a.wav"));
        assert!(Project::load(Path::new("definitely/not/here.tapeh.json")).unwrap_err().is_io());
    }

    // ---- Stage 4a: the rest of §6.3 ----

    const FULL: &str = r#"{"version":1,"sample_rate":48000,
        "tracks":[
          {"id":"host","file":"audio/host.wav","role":"voice","gain_db":-2.5,"mono":"left",
           "inserts":[{"id":"dn1","kind":"voice_clean","params":{"limit":18}},{"id":"bc1","kind":"broadcast","params":{"drive":0.4},"bypass":true}],
           "sends":[{"bus":"fx","level_db":-12,"tap":"pre"}]},
          {"id":"guest","file":"audio/guest.wav","role":"voice"},
          {"id":"bed","file":"audio/music.wav","role":"music","duck_by":["host","guest"],"sha256":"00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff"}],
        "buses":[{"id":"fx","gain_db":-3}],
        "master":{"gain_db":-1,"loudness":{"target_lufs":-16},"limiter":{"ceiling_dbtp":-1.5},"tail_ms":500,"ducker":{"depth":10}},
        "history":[{"op":"set","args":{"target":"ch/host/main/gain","value":-2.5},"undo":[{"path":"/tracks/0/gain_db","before":0.0}]}]}"#;

    #[test]
    fn the_full_schema_parses_and_round_trips() {
        let p = Project::from_json(FULL).unwrap();
        let h = &p.tracks[0];
        assert_eq!((h.role, h.mono), (Role::Voice, Mono::Left));
        assert_eq!(h.inserts[1].kind, InsertKind::Broadcast);
        assert!(h.inserts[1].bypass && !h.inserts[0].bypass);
        assert_eq!(h.sends[0], Send { bus: "fx".into(), level_db: -12.0, tap: Tap::Pre });
        assert_eq!(p.tracks[2].duck_by, ["host", "guest"]);
        assert_eq!(p.master.loudness, Some(Loudness { target_lufs: -16.0, true_peak_dbtp: -1.0 }));
        assert_eq!(p.master.limiter, Some(Limiter { ceiling_dbtp: -1.5 }));
        assert_eq!(p.history[0].undo[0].before, Some(serde_json::json!(0.0)));
        let text = p.to_pretty_json();
        assert_eq!(Project::from_json(&text).unwrap(), p);
        assert_eq!(Project::from_json(&text).unwrap().to_pretty_json(), text, "stable");
        // defaults are not written back
        assert!(!text.contains("\"tap\": \"post\"") && !text.contains("\"mono\": \"none\"") && !text.contains("\"bypass\": false"));
        let empty = Project::new().to_pretty_json();
        assert_eq!(empty, "{\n  \"version\": 1,\n  \"sample_rate\": 48000,\n  \"tracks\": []\n}\n");
    }

    #[test]
    fn a_draft_may_have_no_tracks() {
        let j = r#"{"version":1,"sample_rate":48000,"tracks":[]}"#;
        assert!(Project::from_json_draft(j).is_ok());
        assert!(invalid(j)[0].contains("at least one"));
        assert!(Project::new().validate_draft().is_ok() && Project::new().validate().is_err());
    }

    #[test]
    fn rules_for_buses_sends_inserts_and_ducking() {
        let v = invalid(r#"{"version":1,"sample_rate":48000,
            "tracks":[
              {"id":"a","file":"a.wav","inserts":[{"id":"x","kind":"broadcast"},{"id":"x","kind":"voice_clean","params":{"limit":1e308}}],
               "sends":[{"bus":"nope"},{"bus":"fx","level_db":99},{"bus":"fx"}],"duck_by":["a","zz","b","b"],"sha256":"ABC"},
              {"id":"b","file":"b.wav","duck_by":["c"]},
              {"id":"c","file":"c.wav"}],
            "buses":[{"id":"fx"},{"id":"fx"},{"id":"main"},{"id":"d","inserts":[{"id":"v","kind":"eq"},{"id":"v","kind":"eq"},{"id":"V","kind":"eq"}]},
                     {"id":"e"},{"id":"f"},{"id":"g"},{"id":"h"}],
            "master":{"gain_db":30,"loudness":{"target_lufs":5},"tail_ms":-1}}"#);
        let all = v.join("\n");
        for needle in ["buses: 8 buses", "buses[1].id", "buses[2].id", "buses[3].inserts[1].id: \"v\" is used by an earlier insert on this bus", "buses[3].inserts[2].id", "tracks[0].sha256", "inserts[1].id", "sends[0].bus: no bus", "sends[1].level_db",
                       "sends[2].bus: \"fx\" already", "duck_by[0]: a track can't duck itself", "duck_by[1]: no track \"zz\"", "duck_by[3]: \"b\" is listed twice",
                       "tracks[1].duck_by", "one ducker key", "master.gain_db", "target_lufs", "master.tail_ms"] {
            assert!(all.contains(needle), "missing {needle:?} in:\n{all}");
        }
        // a key track can't be ducked
        let v = invalid(r#"{"version":1,"sample_rate":48000,"tracks":[{"id":"a","file":"a.wav","duck_by":["b"]},{"id":"b","file":"b.wav","duck_by":["a"]}]}"#);
        assert!(v.iter().any(|m| m.contains("can't be ducked itself")), "{v:?}");
        // unknown enum values and insert kinds are schema (parse) errors
        for t in [r#"{"id":"a","file":"a.wav","role":"drums"}"#, r#"{"id":"a","file":"a.wav","mono":"both"}"#,
                  r#"{"id":"a","file":"a.wav","inserts":[{"id":"d","kind":"ducker"}]}"#, r#"{"id":"a","file":"a.wav","sends":[{"bus":"fx","tap":"mid"}]}"#] {
            let j = format!(r#"{{"version":1,"sample_rate":48000,"tracks":[{t}]}}"#);
            assert!(matches!(Project::from_json(&j), Err(ProjectError::Parse(_))), "{t}");
        }
    }

}
