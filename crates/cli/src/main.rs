//! `tapeh`: the tapehand command line.
//!
//! Every subcommand is an op from `tapehand-ops` (spec §6.4): the flags are turned into the op's
//! JSON arguments and dispatched by name through the op registry, the same path `plan` and the
//! MCP server use. `tapeh op <name> <project> --args <json|file|->` runs any op with raw JSON
//! arguments; `tapeh schema [op]` prints the argument and report JSON Schemas.
//!
//! Exit codes (spec §6.4): 0 ok; 2 invalid arguments (clap's usage errors, and op arguments that
//! are malformed or out of their domain); 3 validation failure (bad project JSON or schema, a rule
//! broken, arguments that don't fit the project, an unreadable or unsupported audio format);
//! 4 I/O (a file that can't be read or written; for `auto` / `eval` also `claude` not found);
//! 5 (`auto`, and `eval --min-pass-rate`) Claude ran but the result fails tapehand's checks.
//!
//! `tapeh auto` and `tapeh eval` (spec §6.5) are in `tapehand-agent`.
//!
//! With `--json`, success prints one JSON object on stdout: for read ops and `render`, the op's
//! report; for ops that change the project, `{"op", "dry_run", "written", "changes": [{path,
//! before, after}], "report"}`. A failure prints `{"error": {"code": <exit code>, "kind": "...",
//! "message": "..."}}` on stdout (the message also goes to stderr). `--dry-run` applies the op in
//! memory and writes nothing (for `render`: computes the render, writes no WAV).
//!
//! Times on the command line (`edit`, `set --at`): a plain integer is samples at 48 kHz;
//! anything else is a time string (`"1:02.500"`, `"12.5s"`, `"250ms"`). A decimal without a unit
//! (`1.5`) is rejected as ambiguous.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use tapehand_ops::{Ctx, OpError, Plugins};
use serde_json::{json, Map, Value};

#[derive(Parser)]
#[command(name = "tapeh", version, about = "Offline, agent-driven audio mixing")]
struct Cli {
    /// Print JSON on stdout (the report, or an error object).
    #[arg(long, global = true)]
    json: bool,
    /// Apply in memory and report; write nothing.
    #[arg(long, global = true)]
    dry_run: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format { F32, Pcm24, Pcm16 }
#[derive(Clone, Copy, ValueEnum)]
enum Role { Voice, Music, Sfx, Other }
#[derive(Clone, Copy, ValueEnum)]
enum Mono { None, Left, Right, Sum }
#[derive(Clone, Copy, ValueEnum)]
enum Tap { Input, Pre, Post }
#[derive(Clone, Copy, ValueEnum)]
enum DetectKind { Silence, Overlap, Clipping, LevelJumps, Loop }
#[derive(Clone, Copy, ValueEnum)]
enum PresetArg { PodcastClean, MusicBalance, VideoMix }
#[derive(Clone, Copy, ValueEnum)]
enum InsertKind {
    Broadcast,
    /// Also accepted as voice_clean (its name in the project file).
    #[value(alias = "voice_clean")]
    VoiceClean,
    Eq,
    Compressor,
    Reverb,
    Delay,
    /// An installed VST3 plugin (--plugin).
    Vst3,
    /// An installed CLAP plugin (--plugin).
    Clap,
}

#[derive(Clone, Copy, ValueEnum)]
enum PluginKind {
    Vst3,
    Clap,
}

fn name<T: ValueEnum>(v: &T) -> String { v.to_possible_value().expect("no skipped variants").get_name().replace('-', "_") }

#[derive(Subcommand)]
enum Cmd {
    /// Create an empty project file.
    Init {
        project: PathBuf,
        /// Replace an existing file.
        #[arg(long)]
        force: bool,
        /// Crossfade at each edit join, ms (default 10).
        #[arg(long)]
        crossfade_ms: Option<f64>,
    },
    /// Add an audio file as a track: WAV, MP3, FLAC or AAC (M4A, .aac, or the audio of an MP4 or
    /// MOV video). It is referenced by its path relative to the project directory.
    AddTrack {
        project: PathBuf,
        /// The audio file, relative to the project directory (or absolute).
        file: String,
        #[arg(long)]
        id: Option<String>,
        #[arg(long, value_enum)]
        role: Option<Role>,
        #[arg(long, value_enum)]
        mono: Option<Mono>,
        #[arg(long, allow_hyphen_values = true)]
        gain_db: Option<f64>,
        #[arg(long, allow_hyphen_values = true)]
        pan: Option<f64>,
        /// Start the file here on the timeline instead of at 0 (see also `tapeh clip`).
        #[arg(long)]
        start: Option<String>,
        /// Copy the file into the project's audio/ folder (needed for a file outside it).
        #[arg(long)]
        copy: bool,
    },
    /// Place, trim and loop audio on a track. The first clip replaces the track's default (its
    /// whole file from 0).
    Clip {
        project: PathBuf,
        #[command(subcommand)]
        action: ClipCmd,
    },
    /// Remove a track (its file stays on disk).
    RemoveTrack { project: PathBuf, id: String },
    /// Set a track's static settings.
    Track {
        project: PathBuf,
        id: String,
        #[arg(long, value_enum)]
        role: Option<Role>,
        #[arg(long, value_enum)]
        mono: Option<Mono>,
        #[arg(long, allow_hyphen_values = true)]
        gain_db: Option<f64>,
        #[arg(long, allow_hyphen_values = true)]
        pan: Option<f64>,
        #[arg(long)]
        mute: Option<bool>,
    },
    /// Ripple-edit the timeline (source time).
    Edit {
        project: PathBuf,
        #[command(subcommand)]
        action: EditCmd,
    },
    /// Set a control value, static or (with --at) as automation.
    Set {
        project: PathBuf,
        /// Address, e.g. ch/host/main/gain, mix/main/mute, ch/host/fx/bc1/p/drive, ducker/depth.
        target: String,
        /// Number, true/false, or a name.
        #[arg(allow_hyphen_values = true)]
        value: String,
        /// Output time: makes an automation entry.
        #[arg(long)]
        at: Option<String>,
        /// Glide over this many ms (with --at; gain and pan).
        #[arg(long)]
        glide: Option<f64>,
    },
    /// Manage the effects on a track, or with --bus on a bus.
    Insert {
        project: PathBuf,
        #[command(subcommand)]
        action: InsertCmd,
    },
    /// Manage buses: effect returns (--return) and separate mixes, fed by sends.
    Bus {
        project: PathBuf,
        #[command(subcommand)]
        action: BusCmd,
    },
    /// Add, change or remove a track's send to a bus.
    Send {
        project: PathBuf,
        track: String,
        bus: String,
        #[arg(long, allow_hyphen_values = true)]
        level_db: Option<f64>,
        #[arg(long, value_enum)]
        tap: Option<Tap>,
        #[arg(long)]
        remove: bool,
    },
    /// Duck a track under voice tracks.
    Duck {
        project: PathBuf,
        /// The track to duck (e.g. the music bed).
        track: String,
        /// Voice track ids, comma separated; empty to stop ducking.
        #[arg(long, value_delimiter = ',', num_args = 0..)]
        by: Vec<String>,
        /// Ducker setting, e.g. --param depth=12 (repeatable).
        #[arg(long = "param", value_parser = parse_kv)]
        params: Vec<(String, f64)>,
    },
    /// Master and render settings.
    Master {
        project: PathBuf,
        #[arg(long, allow_hyphen_values = true)]
        gain_db: Option<f64>,
        #[arg(long)]
        mute: Option<bool>,
        #[arg(long, allow_hyphen_values = true)]
        target_lufs: Option<f64>,
        #[arg(long, allow_hyphen_values = true)]
        true_peak_dbtp: Option<f64>,
        #[arg(long)]
        no_loudness: bool,
        #[arg(long)]
        limiter: Option<bool>,
        #[arg(long, allow_hyphen_values = true)]
        ceiling_dbtp: Option<f64>,
        #[arg(long)]
        tail_ms: Option<f64>,
        #[arg(long)]
        crossfade_ms: Option<f64>,
        /// Fix the program length: 60s, 1:00.000, 1800f@29.97 (padded or cut off to exactly this).
        #[arg(long)]
        length: Option<String>,
        /// Remove the fixed length.
        #[arg(long)]
        no_length: bool,
    },
    /// Undo the last recorded op.
    Undo { project: PathBuf },
    /// List the recorded ops.
    History {
        project: PathBuf,
        #[arg(long)]
        last: Option<usize>,
    },
    /// Project summary.
    Info {
        project: PathBuf,
        /// Don't read the audio files.
        #[arg(long)]
        no_files: bool,
    },
    /// Dry-run a list of ops: JSON `[{"op": .., "args": {..}}]` inline, a file path, or - for stdin.
    Plan {
        project: PathBuf,
        ops: String,
        #[arg(long)]
        include_project: bool,
    },
    /// List the VST3 and CLAP plugins installed on this computer, or the parameters of one.
    Plugins {
        /// A plugin, by name or id: list its parameters.
        plugin: Option<String>,
        /// Only this format (without it, a plugin installed as both is the VST3 one).
        #[arg(long, value_enum)]
        kind: Option<PluginKind>,
        /// Only what has this in its name (plugins: also vendor and category).
        #[arg(long)]
        search: Option<String>,
        /// List at most this many (default 100).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Print the ops' JSON Schemas (all, or one).
    Schema { op: Option<String> },
    /// Render a project to a stereo 48 kHz WAV file.
    Render {
        /// The project file (*.tapeh.json). Track paths in it are relative to its directory.
        project: PathBuf,
        /// Output WAV path. A relative path is relative to the project file's directory (like the
        /// track paths); an absolute path is used as given. Replaced if it exists, unless it is
        /// this or another project file, audio or a plugin preset the project uses, or in .tapeh/: those
        /// are refused.
        #[arg(short, long)]
        output: String,
        /// Output sample format.
        #[arg(long, value_enum, default_value_t = Format::F32)]
        format: Format,
        /// Render this bus instead of the main mix.
        #[arg(long)]
        bus: Option<String>,
        /// Write only this part, `<start>,<end>` in output time (samples or time strings), e.g.
        /// `--range 1:00,1:30`: a preview, bit-identical to those samples of a full render.
        #[arg(long, value_parser = parse_range)]
        range: Option<(String, String)>,
    },
    /// Measure tracks (edited source; --post-insert: also after their inserts), the rendered
    /// master and audio files: loudness, peaks, clipping, DC, correlation, noise floor, activity
    /// regions, and crosstalk between voice tracks.
    Analyze {
        project: PathBuf,
        /// Track ids, comma separated (default: all; empty: none).
        #[arg(long, value_delimiter = ',', num_args = 0..)]
        tracks: Option<Vec<String>>,
        /// Don't render and analyze the master.
        #[arg(long)]
        no_master: bool,
        #[arg(long)]
        post_insert: bool,
        /// Measure how far the music is ducked while someone speaks (three more renders in memory).
        #[arg(long)]
        ducking: bool,
        /// Measure each bus on its own, and how wet the effect returns make the mix.
        #[arg(long)]
        buses: bool,
        /// Also show each signal's average spectrum in third octaves.
        #[arg(long)]
        spectrum: bool,
        /// An audio file to analyze too, relative to the project directory (repeatable).
        #[arg(long = "file")]
        files: Vec<String>,
        /// Activity regions listed per signal (default 200).
        #[arg(long)]
        max_regions: Option<usize>,
    },
    /// Find silence, overlap (two voices at once), clipping or level jumps. Regions in output
    /// and source time; for silence, suggested `edit cut` steps for `plan`.
    Detect {
        project: PathBuf,
        #[arg(value_enum)]
        kind: DetectKind,
        /// Track ids, comma separated (default depends on the kind; empty with --master: the
        /// master only).
        #[arg(long, value_delimiter = ',', num_args = 0..)]
        tracks: Option<Vec<String>>,
        /// Look at the tracks after their mono mode and inserts.
        #[arg(long)]
        post_insert: bool,
        /// Also look at the rendered main mix.
        #[arg(long)]
        master: bool,
        /// silence / clipping: dBFS (-50 / -0.01); level-jumps: dB (6).
        #[arg(long, allow_hyphen_values = true)]
        threshold_db: Option<f64>,
        /// Shortest region, ms (silence 1500, overlap 200).
        #[arg(long)]
        min_ms: Option<f64>,
        /// Silence: what a suggested cut leaves, ms (500).
        #[arg(long)]
        keep_ms: Option<f64>,
        #[arg(long)]
        max_regions: Option<usize>,
        /// loop: audio files to look at instead of the music tracks' (comma separated).
        #[arg(long, value_delimiter = ',')]
        files: Option<Vec<String>>,
        /// loop: the tempo, if known.
        #[arg(long)]
        bpm: Option<f64>,
        /// loop: beats per bar, if known.
        #[arg(long)]
        beats_per_bar: Option<usize>,
    },
    /// Compare two audio files (paths relative to the project directory).
    Diff {
        project: PathBuf,
        a: String,
        b: String,
        /// A 10 ms frame is changed when some |a - b| is above this, dBFS (default: any difference).
        #[arg(long, allow_hyphen_values = true)]
        threshold_db: Option<f64>,
        #[arg(long)]
        max_regions: Option<usize>,
    },
    /// Serve one project to MCP clients over stdio (one tool per op; stdout is protocol only).
    Mcp {
        /// The project file served (it may not exist yet: the init tool creates it).
        project: PathBuf,
        /// Enforce the approval gate: a full render (no range), a cut longer than
        /// --max-cut-seconds and init --force don't run; they wait for `tapeh approve`.
        #[arg(long)]
        auto_mode: bool,
        /// Approve everything up front (turns the approval gate off).
        #[arg(long)]
        yes: bool,
        /// tapeh auto passes this when it asks the user about held calls itself.
        #[arg(long, hide = true)]
        asks_after: bool,
        /// Directories outside the project directory that tool arguments may name (repeatable).
        #[arg(long = "allow-paths", num_args = 1..)]
        allow_paths: Vec<PathBuf>,
        /// With --auto-mode: cuts longer than this many seconds need approval.
        #[arg(long, default_value_t = 30.0)]
        max_cut_seconds: f64,
        /// With --auto-mode: cutting more than this many seconds in total (since the server
        /// started) needs approval.
        #[arg(long, default_value_t = 120.0)]
        max_cut_total_seconds: f64,
        /// With --auto-mode: a render range longer than this many seconds (or covering 90% of the
        /// program) counts as a full render.
        #[arg(long, default_value_t = 120.0)]
        max_preview_seconds: f64,
        /// Let clients run the plugins installed on this computer (other people's native code).
        #[arg(long)]
        plugins: bool,
    },
    /// List what an agent asked for that waits for your approval (see mcp --auto-mode).
    Requests { project: PathBuf },
    /// Run a request an agent made, and take it off the list.
    Approve {
        project: PathBuf,
        /// Which one, as listed by `tapeh requests` (p1).
        id: String,
        /// Directories outside the project directory that the request may name (repeatable).
        #[arg(long = "allow-paths")]
        allow_paths: Vec<PathBuf>,
    },
    /// Take a request an agent made off the list without running it.
    Reject {
        project: PathBuf,
        /// Which one, as listed by `tapeh requests` (p1).
        id: String,
    },
    /// Let headless Claude Code (`claude -p`) work on the project through the tapeh MCP tools
    /// toward a preset goal, then verify the result with tapehand's own checks and ask about
    /// the calls the approval gate held. Costs money: see --max-budget-usd.
    Auto {
        project: PathBuf,
        /// What to do, in your words (added to the preset's checks).
        #[arg(long)]
        goal: String,
        #[arg(long, value_enum, default_value_t = PresetArg::PodcastClean)]
        preset: PresetArg,
        /// Claude Code's turn limit (--max-turns).
        #[arg(long, default_value_t = 40)]
        max_turns: u32,
        /// Claude Code's spending limit for this run, USD (--max-budget-usd).
        #[arg(long, default_value_t = 2.0)]
        max_budget_usd: f64,
        /// Model for the session (e.g. sonnet, opus); default: Claude Code's.
        #[arg(long)]
        model: Option<String>,
        /// Approve everything up front (the approval gate is off).
        #[arg(long)]
        yes: bool,
        /// Cuts longer than this many seconds need approval.
        #[arg(long, default_value_t = 30.0)]
        max_cut_seconds: f64,
        /// Cutting more than this many seconds in total needs approval.
        #[arg(long, default_value_t = 120.0)]
        max_cut_total_seconds: f64,
        /// The claude executable (default: $TAPEH_CLAUDE_BIN, then claude on PATH).
        #[arg(long)]
        claude_bin: Option<String>,
        /// An extra argument for claude (repeatable), e.g. --claude-arg=--effort --claude-arg=low.
        #[arg(long = "claude-arg", allow_hyphen_values = true)]
        claude_args: Vec<String>,
        /// Let the session run the plugins installed on this computer (other people's native code).
        #[arg(long)]
        plugins: bool,
        /// Stop Claude after this many minutes.
        #[arg(long, default_value_t = 60.0)]
        timeout_minutes: f64,
        /// Answers to the approval questions, in order (y or n each, e.g. "yn"), instead of asking.
        #[arg(long, hide = true)]
        answers: Option<String>,
    },
    /// Run `auto` on every agent task in a folder (corpus/agent) and report the pass rate, turns
    /// and cost. Costs money (one Claude session per task); --dry-run checks the generated tasks
    /// without Claude.
    Eval {
        /// The task folder.
        #[arg(long, default_value = "corpus/agent")]
        dir: PathBuf,
        /// Only tasks whose name contains this (repeatable).
        #[arg(long)]
        only: Vec<String>,
        #[arg(long)]
        claude_bin: Option<String>,
        #[arg(long = "claude-arg", allow_hyphen_values = true)]
        claude_args: Vec<String>,
        /// Override each task's turn limit.
        #[arg(long)]
        max_turns: Option<u32>,
        /// Override each task's budget, USD (tasks default to 1).
        #[arg(long)]
        max_budget_usd: Option<f64>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        yes: bool,
        /// Put the task copies here (default: a new temp folder).
        #[arg(long)]
        work_dir: Option<PathBuf>,
        /// Keep the task copies (with their logs).
        #[arg(long)]
        keep: bool,
        /// Exit 5 when the pass rate is below this (0..1).
        #[arg(long, default_value_t = 0.0)]
        min_pass_rate: f64,
        /// Per task: stop Claude after this many minutes.
        #[arg(long, default_value_t = 30.0)]
        timeout_minutes: f64,
    },
    /// Run any op with JSON arguments.
    Op {
        name: String,
        /// The project file (not for schema).
        project: Option<PathBuf>,
        /// The op's arguments as a JSON object: inline, a file path (relative to the project's
        /// directory), or - for stdin.
        #[arg(long, default_value = "{}")]
        args: String,
    },
}

#[derive(Subcommand)]
enum ClipCmd {
    /// Place a clip. Times: 12.5s, 1:02.500, 250ms, 120f@29.97, or samples.
    Add {
        track: String,
        /// Where it starts on the timeline (default 0).
        #[arg(long)]
        start: Option<String>,
        /// Its own audio file (default: the track's).
        #[arg(long)]
        file: Option<String>,
        /// Copy the file into the project's audio/ folder.
        #[arg(long)]
        copy: bool,
        #[arg(long)]
        id: Option<String>,
        #[command(flatten)]
        part: ClipPart,
    },
    /// Change a clip: only what is given (a loop option replaces the whole loop).
    Set {
        track: String,
        id: String,
        #[arg(long)]
        start: Option<String>,
        /// Stop looping.
        #[arg(long)]
        no_loop: bool,
        #[command(flatten)]
        part: ClipPart,
    },
    /// Remove a clip (not the track's last one).
    Remove { track: String, id: String },
    /// Remove every clip: the track plays its whole file from 0 again.
    Clear { track: String },
}

#[derive(clap::Args)]
struct ClipPart {
    /// First part of the file to play.
    #[arg(long)]
    from: Option<String>,
    /// Where to stop in the file.
    #[arg(long)]
    to: Option<String>,
    /// Loop the clip (to the end of the program, or --loop-length).
    #[arg(long = "loop")]
    looped: bool,
    /// Where the repeated region starts in the file (default: --from).
    #[arg(long)]
    loop_start: Option<String>,
    /// Where it ends in the file (default: --to).
    #[arg(long)]
    loop_end: Option<String>,
    /// How long the looped clip is on the timeline.
    #[arg(long)]
    loop_length: Option<String>,
    /// Crossfade at each seam, ms (default 10).
    #[arg(long)]
    loop_crossfade_ms: Option<f64>,
    #[arg(long, allow_hyphen_values = true)]
    gain_db: Option<f64>,
    #[arg(long)]
    fade_in_ms: Option<f64>,
    #[arg(long)]
    fade_out_ms: Option<f64>,
}

impl ClipPart {
    fn args(self) -> Vec<(&'static str, Option<Value>)> {
        let t = |s: Option<String>| s.map(|s| time(&s));
        let any = self.looped || self.loop_start.is_some() || self.loop_end.is_some() || self.loop_length.is_some() || self.loop_crossfade_ms.is_some();
        let looped = any.then(|| obj(vec![
            ("start", t(self.loop_start)), ("end", t(self.loop_end)), ("length", t(self.loop_length)), ("crossfade_ms", opt(self.loop_crossfade_ms)),
        ]));
        vec![
            ("from", t(self.from)), ("to", t(self.to)), ("loop", looped), ("gain_db", opt(self.gain_db)),
            ("fade_in_ms", opt(self.fade_in_ms)), ("fade_out_ms", opt(self.fade_out_ms)),
        ]
    }
}

#[derive(Subcommand)]
enum EditCmd {
    /// Remove [start, end) from every track.
    Cut {
        start: String,
        end: String,
        #[arg(long)]
        reason: Option<String>,
        #[arg(long)]
        by: Option<String>,
    },
    /// Keep only [start, end).
    KeepOnly {
        start: String,
        end: String,
        #[arg(long)]
        reason: Option<String>,
        #[arg(long)]
        by: Option<String>,
    },
    /// Restore [start, end) (trim or split the cuts covering it).
    Uncut { start: String, end: String },
}

#[derive(Subcommand)]
enum InsertCmd {
    /// Add an insert.
    Add {
        /// Track id (a bus id with --bus).
        track: String,
        #[arg(value_enum)]
        kind: InsertKind,
        #[arg(long)]
        id: Option<String>,
        /// The id names a bus, not a track.
        #[arg(long)]
        bus: bool,
        /// Kinds vst3 and clap: the plugin's name or id (tapeh plugins lists them).
        #[arg(long)]
        plugin: Option<String>,
        /// Kinds vst3 and clap: a preset file in the project directory to start from (a .vstpreset;
        /// for clap one the plugin itself wrote).
        #[arg(long)]
        preset: Option<String>,
        /// Parameter, e.g. --param drive=4 (repeatable). A plugin's by title or number, with a
        /// text as the plugin writes it or the knob's position, a number 0..1: --param "Decay=2.5 s".
        /// Quote a value without units, or it is a position: --param "Ratio='3'".
        #[arg(long = "param", value_parser = parse_param)]
        params: Vec<(String, Value)>,
        #[arg(long)]
        index: Option<usize>,
        #[arg(long)]
        bypass: bool,
    },
    /// Remove an insert.
    Remove {
        /// Track id (a bus id with --bus).
        track: String,
        id: String,
        #[arg(long)]
        bus: bool,
    },
    /// Set one parameter.
    SetParam {
        /// Track id (a bus id with --bus).
        track: String,
        id: String,
        /// Its id; a plugin's title or number.
        param: String,
        /// A number; for a plugin also a text as it writes it, e.g. "-6 dB".
        #[arg(allow_hyphen_values = true)]
        value: String,
        #[arg(long)]
        bus: bool,
    },
    /// Bypass an insert (--off to re-enable it).
    Bypass {
        /// Track id (a bus id with --bus).
        track: String,
        id: String,
        #[arg(long)]
        off: bool,
        #[arg(long)]
        bus: bool,
    },
}

#[derive(Subcommand)]
enum BusCmd {
    /// Add a bus.
    Add {
        id: String,
        #[arg(long, allow_hyphen_values = true)]
        gain_db: Option<f64>,
        #[arg(long)]
        mute: bool,
        /// An effect return: the bus is added to the main mix.
        #[arg(long = "return")]
        returns: bool,
    },
    /// Change a bus.
    Set {
        id: String,
        #[arg(long, allow_hyphen_values = true)]
        gain_db: Option<f64>,
        #[arg(long)]
        mute: Option<bool>,
        /// Add the bus to the main mix (true) or make it a separate mix (false).
        #[arg(long = "return")]
        returns: Option<bool>,
    },
    /// Remove a bus, its inserts and every send to it.
    Remove { id: String },
}

fn parse_range(s: &str) -> Result<(String, String), String> {
    let (a, b) = s.split_once(',').ok_or_else(|| format!("{s:?}: expected <start>,<end>"))?;
    Ok((a.trim().to_string(), b.trim().to_string()))
}

fn parse_kv(s: &str) -> Result<(String, f64), String> {
    let (k, v) = s.split_once('=').ok_or_else(|| format!("{s:?}: expected name=value"))?;
    let v: f64 = v.trim().parse().map_err(|_| format!("{s:?}: the value is not a number"))?;
    Ok((k.trim().to_string(), v))
}

/// An insert parameter: a number, or a text (for a plugin), which a number in quotes is too.
fn param_value(s: &str) -> Value {
    let s = s.trim();
    quoted(s).or_else(|| s.parse::<f64>().ok().filter(|x| x.is_finite()).map(Value::from)).unwrap_or_else(|| Value::from(s))
}

fn quoted(s: &str) -> Option<Value> { ['\'', '"'].iter().find_map(|q| s.strip_prefix(*q)?.strip_suffix(*q)).map(|t| Value::from(t.trim())) }

fn parse_param(s: &str) -> Result<(String, Value), String> {
    let (k, v) = s.split_once('=').ok_or_else(|| format!("{s:?}: expected name=value"))?;
    Ok((k.trim().to_string(), param_value(v)))
}

/// A command-line time: a plain integer is samples (a JSON number), anything else a time string.
fn time(s: &str) -> Value {
    match s.trim().parse::<u64>() {
        Ok(n) => Value::from(n),
        Err(_) => Value::from(s),
    }
}

/// A command-line value: true/false, a number, or a name or (for a plugin) a text.
fn value(s: &str) -> Value {
    match s.trim() {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        t => quoted(t).or_else(|| t.parse::<f64>().ok().filter(|x| x.is_finite()).map(Value::from)).unwrap_or_else(|| Value::from(s)),
    }
}

/// Build an object from (key, optional value) pairs, leaving out the Nones.
fn obj(fields: Vec<(&str, Option<Value>)>) -> Value {
    Value::Object(fields.into_iter().filter_map(|(k, v)| v.map(|v| (k.to_string(), v))).collect::<Map<_, _>>())
}

fn some<T: Into<Value>>(v: T) -> Option<Value> { Some(v.into()) }
fn opt<T: Into<Value>>(v: Option<T>) -> Option<Value> { v.map(Into::into) }
fn flag(b: bool) -> Option<Value> { b.then_some(Value::Bool(true)) }
fn kvs<T: Into<Value>>(v: Vec<(String, T)>) -> Option<Value> {
    (!v.is_empty()).then(|| Value::Object(v.into_iter().map(|(k, x)| (k, x.into())).collect::<BTreeMap<_, _>>().into_iter().collect()))
}

/// Which argument names whose insert it is.
fn on(bus: bool) -> &'static str { if bus { "bus" } else { "track" } }

/// What to run: an op on a project file, or one with no project.
enum Job {
    Project(PathBuf, &'static str, Value),
    Named(PathBuf, String, Value),
    Detached(String, Value),
}

fn job(cmd: Cmd) -> Result<Job, OpError> {
    use Job::Project as P;
    Ok(match cmd {
        Cmd::Init { project, force, crossfade_ms } => P(project, "init", obj(vec![("force", flag(force)), ("crossfade_ms", opt(crossfade_ms))])),
        Cmd::AddTrack { project, file, id, role, mono, gain_db, pan, start, copy } => P(project, "add-track", obj(vec![
            ("file", some(file)), ("id", opt(id)), ("role", role.map(|r| name(&r).into())), ("mono", mono.map(|m| name(&m).into())),
            ("gain_db", opt(gain_db)), ("pan", opt(pan)), ("start", start.map(|s| time(&s))), ("copy", flag(copy)),
        ])),
        Cmd::Clip { project, action } => P(project, "clip", match action {
            ClipCmd::Add { track, start, file, copy, id, part } => {
                let mut v = vec![("action", some("add")), ("track", some(track)), ("start", start.map(|s| time(&s))), ("file", opt(file)), ("copy", flag(copy)), ("id", opt(id))];
                v.extend(part.args());
                obj(v)
            }
            ClipCmd::Set { track, id, start, no_loop, part } => {
                let mut v = vec![("action", some("set")), ("track", some(track)), ("id", some(id)), ("start", start.map(|s| time(&s))), ("no_loop", flag(no_loop))];
                v.extend(part.args());
                obj(v)
            }
            ClipCmd::Remove { track, id } => json!({ "action": "remove", "track": track, "id": id }),
            ClipCmd::Clear { track } => json!({ "action": "clear", "track": track }),
        }),
        Cmd::RemoveTrack { project, id } => P(project, "remove-track", json!({ "id": id })),
        Cmd::Track { project, id, role, mono, gain_db, pan, mute } => P(project, "track", obj(vec![
            ("id", some(id)), ("role", role.map(|r| name(&r).into())), ("mono", mono.map(|m| name(&m).into())),
            ("gain_db", opt(gain_db)), ("pan", opt(pan)), ("mute", opt(mute)),
        ])),
        Cmd::Edit { project, action } => P(project, "edit", match action {
            EditCmd::Cut { start, end, reason, by } => obj(vec![("action", some("cut")), ("start", Some(time(&start))), ("end", Some(time(&end))), ("reason", opt(reason)), ("by", opt(by))]),
            EditCmd::KeepOnly { start, end, reason, by } => obj(vec![("action", some("keep_only")), ("start", Some(time(&start))), ("end", Some(time(&end))), ("reason", opt(reason)), ("by", opt(by))]),
            EditCmd::Uncut { start, end } => obj(vec![("action", some("uncut")), ("start", Some(time(&start))), ("end", Some(time(&end)))]),
        }),
        Cmd::Set { project, target, value: v, at, glide } => P(project, "set", obj(vec![
            ("target", some(target)), ("value", Some(value(&v))), ("at", at.map(|a| time(&a))), ("glide_ms", opt(glide)),
        ])),
        Cmd::Insert { project, action } => P(project, "insert", match action {
            InsertCmd::Add { track, bus, kind, plugin, preset, id, params, index, bypass } => obj(vec![
                ("action", some("add")), (on(bus), some(track)), ("kind", some(name(&kind))), ("plugin", opt(plugin)), ("preset", opt(preset)), ("id", opt(id)), ("params", kvs(params)),
                ("index", index.map(|i| Value::from(i as u64))), ("bypass", flag(bypass)),
            ]),
            InsertCmd::Remove { track, bus, id } => json!({ "action": "remove", on(bus): track, "id": id }),
            InsertCmd::SetParam { track, bus, id, param, value } => json!({ "action": "set_param", on(bus): track, "id": id, "param": param, "value": param_value(&value) }),
            InsertCmd::Bypass { track, bus, id, off } => json!({ "action": "bypass", on(bus): track, "id": id, "bypass": !off }),
        }),
        Cmd::Bus { project, action } => P(project, "bus", match action {
            BusCmd::Add { id, gain_db, mute, returns } => obj(vec![("action", some("add")), ("id", some(id)), ("gain_db", opt(gain_db)), ("mute", flag(mute)), ("return", flag(returns))]),
            BusCmd::Set { id, gain_db, mute, returns } => obj(vec![("action", some("set")), ("id", some(id)), ("gain_db", opt(gain_db)), ("mute", opt(mute)), ("return", opt(returns))]),
            BusCmd::Remove { id } => json!({ "action": "remove", "id": id }),
        }),
        Cmd::Send { project, track, bus, level_db, tap, remove } => P(project, "send", obj(vec![
            ("track", some(track)), ("bus", some(bus)), ("level_db", opt(level_db)), ("tap", tap.map(|t| name(&t).into())), ("remove", flag(remove)),
        ])),
        Cmd::Duck { project, track, by, params } => {
            let by: Vec<String> = by.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            P(project, "duck", obj(vec![("track", some(track)), ("by", some(by)), ("params", kvs(params))]))
        }
        Cmd::Master { project, gain_db, mute, target_lufs, true_peak_dbtp, no_loudness, limiter, ceiling_dbtp, tail_ms, crossfade_ms, length, no_length } => P(project, "master", obj(vec![
            ("gain_db", opt(gain_db)), ("mute", opt(mute)), ("target_lufs", opt(target_lufs)), ("true_peak_dbtp", opt(true_peak_dbtp)),
            ("no_loudness", flag(no_loudness)), ("limiter", opt(limiter)), ("ceiling_dbtp", opt(ceiling_dbtp)), ("tail_ms", opt(tail_ms)),
            ("crossfade_ms", opt(crossfade_ms)), ("length", length.map(|l| time(&l))), ("no_length", flag(no_length)),
        ])),
        Cmd::Undo { project } => P(project, "undo", json!({})),
        Cmd::History { project, last } => P(project, "history", obj(vec![("last", last.map(|n| Value::from(n as u64)))])),
        Cmd::Info { project, no_files } => P(project, "info", json!({ "files": !no_files })),
        Cmd::Plan { project, ops, include_project } => {
            let mut args = match json_arg(ops, Some(&project), "plan: the ops are")? {
                v @ Value::Array(_) => json!({ "ops": v }),
                v @ Value::Object(_) => v,
                _ => return Err(OpError::Usage("plan: expected [{\"op\": .., \"args\": {..}}, ..]".into())),
            };
            if include_project { args["include_project"] = Value::Bool(true); }
            P(project, "plan", args)
        }
        Cmd::Plugins { plugin, kind, search, limit } => Job::Detached("plugins".into(), obj(vec![("plugin", opt(plugin)), ("kind", kind.map(|k| name(&k).into())), ("search", opt(search)), ("limit", limit.map(|n| Value::from(n as u64)))])),
        Cmd::Schema { op } => Job::Detached("schema".into(), obj(vec![("op", opt(op))])),
        Cmd::Render { project, output, format, bus, range } => P(project, "render", obj(vec![
            ("output", some(output)), ("format", some(name(&format))), ("bus", opt(bus)),
            ("range", range.map(|(a, b)| json!({ "start": time(&a), "end": time(&b) }))),
        ])),
        Cmd::Analyze { project, tracks, no_master, post_insert, ducking, buses, spectrum, files, max_regions } => P(project, "analyze", obj(vec![
            ("tracks", tracks.map(clean_ids)), ("master", Some(Value::Bool(!no_master))), ("post_insert", flag(post_insert)), ("ducking", flag(ducking)), ("buses", flag(buses)), ("spectrum", flag(spectrum)),
            ("files", (!files.is_empty()).then(|| files.into())), ("max_regions", max_regions.map(|n| Value::from(n as u64))),
        ])),
        Cmd::Detect { project, kind, tracks, post_insert, master, threshold_db, min_ms, keep_ms, max_regions, files, bpm, beats_per_bar } => P(project, "detect", obj(vec![
            ("kind", some(name(&kind))), ("tracks", tracks.map(clean_ids)), ("signal", post_insert.then(|| "post_insert".into())),
            ("master", flag(master)), ("threshold_db", opt(threshold_db)), ("min_ms", opt(min_ms)), ("keep_ms", opt(keep_ms)),
            ("max_regions", max_regions.map(|n| Value::from(n as u64))), ("files", files.map(clean_ids)), ("bpm", opt(bpm)),
            ("beats_per_bar", beats_per_bar.map(|n| Value::from(n as u64))),
        ])),
        Cmd::Diff { project, a, b, threshold_db, max_regions } => P(project, "diff", obj(vec![
            ("a", some(a)), ("b", some(b)), ("threshold_db", opt(threshold_db)), ("max_regions", max_regions.map(|n| Value::from(n as u64))),
        ])),
        Cmd::Mcp { .. } | Cmd::Requests { .. } | Cmd::Approve { .. } | Cmd::Reject { .. } | Cmd::Auto { .. } | Cmd::Eval { .. } => unreachable!("they run from main"),
        Cmd::Op { name, project, args } => {
            let v = json_arg(args, project.as_deref(), "--args is")?;
            match project {
                Some(p) => Job::Named(p, name, v),
                None => Job::Detached(name, v),
            }
        }
    })
}

/// JSON given in the argument itself, as the name of a file, or on stdin (`-`). `what` starts the
/// error: "--args is".
fn json_arg(arg: String, project: Option<&Path>, what: &str) -> Result<Value, OpError> {
    // cmd hands over single quotes as they are; that is still meant as JSON, not as a file's name
    let inline = arg.trim_start().starts_with(['[', '{', '\'']);
    let bytes = if inline {
        arg.into_bytes()
    } else if arg == "-" {
        let mut b = Vec::new();
        std::io::stdin().read_to_end(&mut b).map_err(|e| OpError::Io(format!("cannot read stdin: {e}")))?;
        b
    } else {
        // like every path in a project: relative to the project file's directory
        let path = project.map(tapehand_project::project_dir).unwrap_or_default().join(&arg);
        std::fs::read(&path).map_err(|e| OpError::Io(format!("cannot read {}: {e}", path.display())))?
    };
    let text = text(bytes).ok_or_else(|| OpError::Usage(format!("{what} not UTF-8 text")))?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| {
        let hint = if inline { " (PowerShell and cmd change the quotes: put the JSON in a file and give its name, or - to read it from stdin)" } else { "" };
        OpError::Usage(format!("{what} not JSON: {e}{hint}"))
    })
}

/// UTF-8, or the UTF-16 that `>` writes in Windows PowerShell.
fn text(bytes: Vec<u8>) -> Option<String> {
    match &bytes[..] {
        [0xff, 0xfe, rest @ ..] => String::from_utf16(&rest.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>()).ok(),
        _ => String::from_utf8(bytes).ok(),
    }
}

/// Comma-separated ids, blanks dropped.
fn clean_ids(v: Vec<String>) -> Value { v.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>().into() }

fn num(v: &Value, unit: &str) -> String { v.as_f64().map_or("-".to_string(), |x| format!("{x:.1}{unit}")) }

/// One line per measured signal (analyze).
fn signal_line(name: &str, a: &Value) -> String {
    format!(
        "{name:<12} {:>8.2}s  I {:>9}  LRA {:>7}  TP {:>10}  peak {:>10}  floor {:>10}  active {:>4.0}%{}{}{}",
        a["duration_s"].as_f64().unwrap_or(0.0), num(&a["integrated_lufs"], " LUFS"), num(&a["loudness_range_lu"], " LU"), num(&a["true_peak_dbtp"], " dBTP"),
        num(&a["sample_peak_dbfs"], " dBFS"), num(&a["noise_floor_dbfs"], " dBFS"), a["activity"]["active_ratio"].as_f64().unwrap_or(0.0) * 100.0,
        if a["clipped_samples"].as_u64().unwrap_or(0) > 0 { format!("  CLIPPED {}", a["clipped_samples"]) } else { String::new() },
        a["silent_channel"].as_str().map_or(String::new(), |c| format!("  {c} channel silent")),
        if a["near_mono"] == true { "  mono" } else { "" },
    )
}

/// `analyze --spectrum`: the third octaves of one signal, ten to a line.
fn spectrum_lines(a: &Value) -> String {
    let bands = a["spectrum"].as_array().map_or(&[][..], Vec::as_slice);
    bands.chunks(10).map(|row| {
        let cells: Vec<String> = row.iter().map(|b| format!("{:>6} {:>6}", b[0].as_f64().unwrap_or(0.0), b[1].as_f64().map_or("-".to_string(), |d| format!("{d:.1}")))).collect();
        format!("  Hz, dBFS {}\n", cells.join(" |"))
    }).collect()
}

/// `detect --kind loop`: the bars and loop points of each music file.
fn render_loops(out: &Value) -> String {
    let secs = |v: &Value| v.as_f64().unwrap_or(0.0);
    let mut lines = Vec::new();
    for m in out["music"].as_array().into_iter().flatten() {
        let file = m["file"].as_str().unwrap_or("");
        if m["bpm"].is_null() {
            lines.push(format!("{file} ({:.3} s): no steady beat", secs(&m["duration_s"])));
            continue;
        }
        lines.push(format!(
            "{file} ({:.3} s): {} BPM, {} beats of {:.3} s to the bar, first bar at {:.3} s (confidence {}, downbeat {})",
            secs(&m["duration_s"]), m["bpm"], m["beats_per_bar"], secs(&m["bar_s"]) / secs(&m["beats_per_bar"]).max(1.0), secs(&m["first_downbeat_s"]), m["confidence"], m["downbeat_confidence"],
        ));
        for l in m["loops"].as_array().into_iter().flatten() {
            lines.push(format!(
                "  {:>9.3}s - {:>9.3}s  samples {}..{}  {} bar{}  score {}  similarity {}  step {:+.1} dB{}",
                secs(&l["start_s"]), secs(&l["end_s"]), l["start"], l["end"], l["bars"], if l["bars"] == 1 { "" } else { "s" }, l["score"],
                if l["similarity"].is_null() { "-".to_string() } else { l["similarity"].to_string() }, secs(&l["level_step_db"]),
                if l["to_end_of_file"] == true { "  (to the end of the file)" } else { "" },
            ));
        }
    }
    if out["regions_truncated"] == true { lines.push("  (more not listed)".into()); }
    let n = out["suggested_ops"].as_array().map_or(0, Vec::len);
    if n > 0 { lines.push(format!("{n} suggested op{} (--json shows them; pass to plan)", if n == 1 { "" } else { "s" })); }
    for n in out["notes"].as_array().into_iter().flatten() { lines.push(format!("note: {}", n.as_str().unwrap_or(""))); }
    lines.join("\n")
}

/// What the compressors on a track or bus did (analyze).
fn reduction_lines(a: &Value) -> String {
    a["gain_reduction"].as_array().into_iter().flatten().map(|g| {
        format!("  {} takes off {} dB on average while working ({:.0}% of the time), {} dB at most\n",
            g["insert"].as_str().unwrap_or(""), g["mean_db"], g["working"].as_f64().unwrap_or(0.0) * 100.0, g["max_db"])
    }).collect()
}

/// `plugins`: a list, or the parameters of one.
fn plugin_lines(out: &Value) -> String {
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let mut lines = Vec::new();
    if out["plugin"].is_object() {
        let p = &out["plugin"];
        // a CLAP plugin may leave its version out
        let version = Some(s(&p["version"])).filter(|v| !v.is_empty()).map(|v| format!(" {v}")).unwrap_or_default();
        lines.push(format!("{}{version} by {} ({})\n{}\nkind {}, id {}", s(&p["name"]), s(&p["vendor"]), s(&p["categories"]), s(&p["file"]), s(&p["kind"]), s(&p["id"])));
        if p["latency"].as_u64().unwrap_or(0) > 0 { lines.push(format!("delays the sound by {} samples (compensated on tracks; not for buses)", p["latency"])); }
        for n in p["notes"].as_array().into_iter().flatten() { lines.push(format!("note: {}", s(n))); }
        for p in out["params"].as_array().into_iter().flatten() {
            let mut scale: Vec<String> = p["scale"].as_array().into_iter().flatten().map(s).collect();
            scale.dedup();
            lines.push(format!("  {:>10}  {}: {}  [{}]", p["id"], s(&p["title"]), s(&p["default"]), scale.join(" | ")));
        }
    } else {
        let list = out["plugins"].as_array().map_or(&[][..], Vec::as_slice);
        let folders: Vec<String> = out["folders"].as_array().into_iter().flatten().map(s).collect();
        lines.push(format!("{} plugin{} in {}", list.len(), if list.len() == 1 { "" } else { "s" }, if folders.is_empty() { "no folder (there is no plugin folder here)".into() } else { folders.join(", ") }));
        for p in list { lines.push(format!("  {}  {}  ({}, {})  {}", s(&p["kind"]), s(&p["name"]), s(&p["vendor"]), s(&p["categories"]), s(&p["id"]))); }
        for u in out["unreadable"].as_array().into_iter().flatten() { lines.push(format!("could not read {}: {}", s(&u["file"]), s(&u["why"]))); }
    }
    if out["omitted"].as_u64().unwrap_or(0) > 0 { lines.push(format!("{} more (--limit, --search)", out["omitted"])); }
    lines.join("\n")
}

/// Human-readable output.
fn human(op: &str, out: &Value) -> String {
    if op == "plugins" { return plugin_lines(out); }
    if op == "analyze" {
        let mut s = String::new();
        for t in out["tracks"].as_array().into_iter().flatten() {
            s.push_str(&signal_line(t["id"].as_str().unwrap_or(""), &t["source"]));
            s.push('\n');
            s.push_str(&spectrum_lines(&t["source"]));
            if t["post_insert"].is_object() { s.push_str(&signal_line("  +inserts", &t["post_insert"])); s.push('\n'); s.push_str(&spectrum_lines(&t["post_insert"])); }
            s.push_str(&reduction_lines(t));
        }
        for b in out["buses"].as_array().into_iter().flatten() {
            s.push_str(&signal_line(&format!("bus {}", b["id"].as_str().unwrap_or("")), b));
            if b["return"] == true { s.push_str(&format!("  return, {} against the tracks that feed it", num(&b["wet_lu"], " LU"))); }
            s.push('\n');
            s.push_str(&spectrum_lines(b));
            s.push_str(&reduction_lines(b));
        }
        if out["master"].is_object() { s.push_str(&signal_line("master", &out["master"])); s.push('\n'); s.push_str(&spectrum_lines(&out["master"])); }
        if let Some(d) = out["ducking"].as_object() {
            let db = |k: &str| d[k].as_f64().map_or("no reading".to_string(), |v| format!("{v:.1} dB"));
            s.push_str(&format!("music under speech: down {} (mid, 300 Hz-3 kHz: {})\n", db("attenuation_db"), db("voice_band_db")));
        }
        for f in out["files"].as_array().into_iter().flatten() { s.push_str(&signal_line(f["file"].as_str().unwrap_or(""), &f["analysis"])); s.push('\n'); s.push_str(&spectrum_lines(&f["analysis"])); }
        for c in out["crosstalk"].as_array().into_iter().flatten() {
            s.push_str(&format!("crosstalk {} -> {}: {} ({}, envelope correlation {})\n", c["from"].as_str().unwrap_or(""), c["to"].as_str().unwrap_or(""),
                if c["detected"] == true { "bleed" } else { "none" }, num(&c["level_db"], " dB"), c["envelope_correlation"]));
        }
        for n in out["notes"].as_array().into_iter().flatten() { s.push_str(&format!("note: {}\n", n.as_str().unwrap_or(""))); }
        return s.trim_end().to_string();
    }
    if op == "detect" {
        if out["kind"] == "loop" { return render_loops(out); }
        let regions = out["regions"].as_array().map_or(&[][..], Vec::as_slice);
        let mut s = format!("{} {} region{}", out["total_regions"], out["kind"].as_str().unwrap_or(""), if out["total_regions"] == 1 { "" } else { "s" });
        for g in regions {
            let who = g["tracks"].as_array().map(|t| t.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("+")).unwrap_or_default();
            s.push_str(&format!("\n  {:>10.3}s - {:>10.3}s ({:.3}s)  source {}..{}  {}{}  score {}",
                g["start_s"].as_f64().unwrap_or(0.0), g["end_s"].as_f64().unwrap_or(0.0), g["duration_s"].as_f64().unwrap_or(0.0),
                g["source_start"], g["source_end"], who, if g["master"] == true { " master" } else { "" }, g["score"]));
            if let Some(d) = g["delta_db"].as_f64() { s.push_str(&format!("  {d:+.1} dB")); }
        }
        if out["regions_truncated"] == true { s.push_str("\n  (more not listed)"); }
        let n = out["suggested_ops"].as_array().map_or(0, Vec::len);
        if n > 0 { s.push_str(&format!("\n{n} suggested op{} (--json shows them; pass to plan)", if n == 1 { "" } else { "s" })); }
        for n in out["notes"].as_array().into_iter().flatten() { s.push_str(&format!("\nnote: {}", n.as_str().unwrap_or(""))); }
        return s;
    }
    if op == "diff" {
        let mut s = format!(
            "{}: {} vs {} frames, max |a-b| {} ({}), rms {}, {} samples differ, {} changed region{}",
            if out["identical"] == true { "identical" } else { "different" },
            out["frames_a"], out["frames_b"], out["max_abs_diff"], num(&out["max_abs_diff_dbfs"], " dBFS"), num(&out["rms_diff_dbfs"], " dBFS"),
            out["differing_samples"], out["changed_regions"].as_array().map_or(0, Vec::len), if out["changed_regions"].as_array().map_or(0, Vec::len) == 1 { "" } else { "s" },
        );
        s.push_str(&format!("\nloudness {} -> {} ({}), true-peak {} -> {} ({})", num(&out["lufs_a"], " LUFS"), num(&out["lufs_b"], " LUFS"), num(&out["lufs_delta"], " LU"),
            num(&out["true_peak_a"], " dBTP"), num(&out["true_peak_b"], " dBTP"), num(&out["true_peak_delta"], " dB")));
        for n in out["notes"].as_array().into_iter().flatten() { s.push_str(&format!("\nnote: {}", n.as_str().unwrap_or(""))); }
        return s;
    }
    if op == "render" {
        let db = |p: &Value| p.as_f64().map_or("silent".to_string(), |v| format!("{v:.2} dBFS"));
        let frames = out["frames"].as_u64().unwrap_or(0);
        let mut s = format!(
            "{} {} frames ({:.3} s, {}) to {}\nsha256 {}\npeak L {}, R {}\nsoft clip shaped {} samples",
            if out["dry_run"] == true { "would render" } else { "rendered" },
            frames,
            frames as f64 / out["sample_rate"].as_f64().unwrap_or(48_000.0),
            out["format"].as_str().unwrap_or(""),
            out["output"].as_str().unwrap_or(""),
            out["sha256"].as_str().unwrap_or(""),
            db(&out["peak_dbfs"][0]),
            db(&out["peak_dbfs"][1]),
            out["clipped_samples"],
        );
        let l = &out["loudness"];
        if l.is_object() {
            if l["applied"] == true {
                s.push_str(&format!("\nloudness {} (target {} LUFS, true-peak <= {} dBTP): measured {}, gain {}, achieved {}, true-peak {}",
                    if l["pass"] == true { "PASS" } else { "FAIL" }, l["target_lufs"], l["true_peak_dbtp"], num(&l["measured_lufs"], " LUFS"),
                    num(&l["gain_db"], " dB"), num(&l["achieved_lufs"], " LUFS"), num(&l["achieved_true_peak_dbtp"], " dBTP")));
            } else {
                s.push_str(&format!("\nloudness target {} LUFS not applied", l["target_lufs"]));
            }
            if let Some(n) = l["note"].as_str() { s.push_str(&format!(": {n}")); }
        }
        if let Some(r) = out["range"].as_array() { s.push_str(&format!("\nrange {}..{} of {} frames", r[0], r[1], out["program_frames"])); }
        for n in out["notes"].as_array().into_iter().flatten() { s.push_str(&format!("\nnote: {}", n.as_str().unwrap_or(""))); }
        return s;
    }
    if let Some(changes) = out.get("changes").filter(|_| out.get("written").is_some()) {
        let n = changes.as_array().map_or(0, Vec::len);
        let mut s = format!("{op}: {n} change{}{}", if n == 1 { "" } else { "s" }, if out["dry_run"] == true { " (dry run: nothing written)" } else { "" });
        let show = |v: &Value| match v { Value::Null => "(absent)".to_string(), v => { let t = v.to_string(); if t.len() > 80 { format!("{}...", &t[..77]) } else { t } } };
        for c in changes.as_array().into_iter().flatten() {
            s.push_str(&format!("\n  {}: {} -> {}", c["path"].as_str().unwrap_or(""), show(&c["before"]), show(&c["after"])));
        }
        if op == "insert" {
            for p in out["report"]["set"].as_array().into_iter().flatten() { s.push_str(&format!("\n{}: {}", p["title"].as_str().unwrap_or(""), p["text"].as_str().unwrap_or(""))); }
            for n in out["report"]["notes"].as_array().into_iter().flatten() { s.push_str(&format!("\nnote: {}", n.as_str().unwrap_or(""))); }
        }
        if let Some(t) = out["report"]["text"].as_str() { s.push_str(&format!("\n{t}")); }
        return s;
    }
    serde_json::to_string_pretty(out).expect("JSON prints")
}

fn run(cli: Cli) -> Result<(String, Value), OpError> {
    let dry_run = cli.dry_run;
    // whoever types the command runs their own plugins
    let plugins = Some(Plugins::here());
    let (project, op, args): (PathBuf, String, Value) = match job(cli.cmd)? {
        Job::Project(p, op, a) => (p, op.to_string(), a),
        Job::Named(p, op, a) => (p, op, a),
        Job::Detached(op, a) => {
            let r = tapehand_ops::run_detached(&op, a, plugins)?;
            return Ok((op, r));
        }
    };
    let o = tapehand_ops::run(&Ctx { dry_run, plugins, ..Ctx::for_file(&project) }, &op, args)?;
    let a = o.applied;
    if a.op.changes_project {
        Ok((op, json!({ "op": a.op.name, "dry_run": o.dry_run, "written": o.written, "changes": a.changes, "report": a.report })))
    } else {
        Ok((op, a.report))
    }
}

fn minutes(m: f64) -> Result<std::time::Duration, OpError> {
    if !(m.is_finite() && m > 0.0) { return Err(OpError::Usage("--timeout-minutes must be a positive number".into())); }
    Ok(std::time::Duration::from_secs_f64(m * 60.0))
}

/// What became of a request, for people.
fn answered(r: &Value) -> String {
    let decision = r["decision"].as_str().unwrap_or("");
    let mut s = format!("{} {decision}", r["id"].as_str().unwrap_or(""));
    if r["dry_run"] == true { s = format!("{s} (dry run: nothing written, and it stays on the list)"); }
    match decision {
        "approved" => format!("{s}\n{}", human(r["op"].as_str().unwrap_or(""), &r["result"])),
        "dropped" => format!("{s}\n{}", r["note"].as_str().unwrap_or("")),
        _ => s,
    }
}

/// The commands of the agent crate: ((report, human text), exit code).
fn agent(cmd: Cmd, dry_run: bool) -> Result<((Value, String), u8), OpError> {
    use tapehand_agent::{auto, eval, requests, Approvals, AutoOptions, Preset};
    use std::io::IsTerminal;
    match cmd {
        Cmd::Requests { project } => Ok((requests::list(&project)?, 0)),
        Cmd::Approve { project, id, allow_paths } => {
            // whoever types the command runs their own plugins, as with every other command
            let allow = allow_paths.iter().map(|p| tapehand_ops::paths::absolute(p)).collect();
            let r = requests::approve(&project, &id, &requests::Limits { allow, plugins: Some(Plugins::here()), dry_run })?;
            let text = answered(&r);
            Ok(((r, text), 0))
        }
        Cmd::Reject { project, id } => {
            let r = requests::reject(&project, &id, dry_run)?;
            let text = answered(&r);
            Ok(((r, text), 0))
        }
        Cmd::Auto { project, goal, preset, max_turns, max_budget_usd, model, yes, max_cut_seconds, max_cut_total_seconds, claude_bin, claude_args, plugins, timeout_minutes, answers } => {
            if dry_run { return Err(OpError::Usage("auto: --dry-run is not supported (use tapeh eval --dry-run to check tasks without Claude)".into())); }
            let preset = match preset { PresetArg::PodcastClean => Preset::PodcastClean, PresetArg::MusicBalance => Preset::MusicBalance, PresetArg::VideoMix => Preset::VideoMix };
            let mut o = AutoOptions::new(project, goal, preset);
            o.max_turns = max_turns;
            o.max_budget_usd = max_budget_usd;
            o.model = model;
            o.yes = yes;
            o.max_cut_seconds = max_cut_seconds;
            o.max_cut_total_seconds = max_cut_total_seconds;
            o.claude_bin = claude_bin;
            o.claude_args = claude_args;
            o.plugins = plugins;
            o.timeout = minutes(timeout_minutes)?;
            o.approvals = match answers {
                Some(a) => Approvals::Answers(
                    a.chars().filter(|c| !c.is_whitespace() && *c != ',').map(|c| match c.to_ascii_lowercase() {
                        'y' => Ok(true),
                        'n' => Ok(false),
                        c => Err(OpError::Usage(format!("--answers: {c:?} is not y or n"))),
                    }).collect::<Result<_, _>>()?,
                ),
                None if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() => Approvals::Ask,
                None => Approvals::Leave,
            };
            let r = auto::run(&o)?;
            let code = r["exit_code"].as_u64().unwrap_or(5) as u8;
            let text = auto::human(&r);
            Ok(((r, text), code))
        }
        Cmd::Eval { dir, only, claude_bin, claude_args, max_turns, max_budget_usd, model, yes, work_dir, keep, min_pass_rate, timeout_minutes } => {
            let mut o = eval::EvalOptions::new(dir);
            o.only = only;
            o.claude_bin = claude_bin;
            o.claude_args = claude_args;
            o.max_turns = max_turns;
            o.max_budget_usd = max_budget_usd;
            o.model = model;
            o.yes = yes;
            o.work_dir = work_dir;
            o.keep = keep;
            o.baseline = dry_run;
            o.timeout = minutes(timeout_minutes)?;
            let r = eval::run(&o)?;
            let code = if r["pass_rate"].as_f64().unwrap_or(0.0) + 1e-12 < min_pass_rate { tapehand_agent::EXIT_CHECKS_FAILED } else { 0 };
            let text = eval::human(&r);
            Ok(((r, text), code))
        }
        _ => unreachable!(),
    }
}

fn main() -> ExitCode {
    // clap's derived parser for this many subcommands needs more than the 1 MiB main-thread stack
    // Windows gives a debug build; run everything on a thread with room.
    std::thread::Builder::new()
        .name("tapeh".into())
        .stack_size(16 << 20)
        .spawn(real_main)
        .expect("start the main thread")
        .join()
        .unwrap_or(ExitCode::from(101))
}

fn real_main() -> ExitCode {
    let cli = Cli::parse();
    if let Cmd::Mcp { project, auto_mode, yes, asks_after, allow_paths, max_cut_seconds, max_cut_total_seconds, max_preview_seconds, plugins } = cli.cmd {
        let opts = tapehand_mcp::Options {
            auto_mode,
            yes,
            asks_after,
            allow_paths,
            max_cut_seconds,
            max_cut_total_seconds,
            max_preview_seconds,
            plugins,
            ..tapehand_mcp::Options::new(project)
        };
        return match tapehand_mcp::run(opts) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("tapeh mcp: {e}");
                ExitCode::from(4)
            }
        };
    }
    let json = cli.json;
    if matches!(cli.cmd, Cmd::Requests { .. } | Cmd::Approve { .. } | Cmd::Reject { .. } | Cmd::Auto { .. } | Cmd::Eval { .. }) {
        let (out, code) = match agent(cli.cmd, cli.dry_run) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("tapeh: {}", e.message());
                if json { println!("{}", json!({ "error": e.to_json() })); }
                return ExitCode::from(e.code());
            }
        };
        if json { println!("{}", serde_json::to_string(&out.0).expect("JSON prints")); } else { println!("{}", out.1); }
        return ExitCode::from(code);
    }
    match run(cli) {
        Ok((op, out)) => {
            if json {
                println!("{}", serde_json::to_string(&out).expect("JSON prints"));
            } else {
                println!("{}", human(&op, &out));
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("tapeh: {}", e.message());
            if json {
                println!("{}", json!({ "error": e.to_json() }));
            }
            ExitCode::from(e.code())
        }
    }
}
