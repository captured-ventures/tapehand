# tapehand

[![CI](https://github.com/captured-ventures/tapehand/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/captured-ventures/tapehand/actions/workflows/ci.yml)

tapehand (the command is `tapeh`) is a Rust command-line tool for offline, agent-driven audio mixing: podcasts, music, and
the audio of videos and motion pieces. Multitrack files go in; mixed, edited and
loudness-normalized files come out. Every operation can be driven as JSON by an agent such as
Claude. The plan is in [docs/specs/tapehand.md](docs/specs/tapehand.md).

## Status: pre-v1

A project can be set up, edited and rendered entirely from a shell, JSON in and out: tracks with
role, gain, pan, mute and mono mode, built-in effects (equaliser, compressor, reverb, delay,
Broadcast channel strip, Voice Clean noise removal), the VST3 and CLAP plugins installed on the computer, effect returns and other buses fed by sends, a
mid-side voice ducker for music beds, master gain / mute /
true-peak limiter / tail, clips placed and looped on tracks, a fixed program length, ripple cuts
with crossfaded joins, sample-accurate automation, and an undo history. Rendering is offline and
deterministic to a stereo 48 kHz WAV, from WAV, FLAC, MP3 and AAC files at any common sample rate, and
normalized to a loudness target in two passes. `analyze`, `detect` and `diff` measure tracks,
renders and files, find silences, overlaps, clipping and level jumps, and compare renders.
`tapeh mcp` serves a project to MCP clients such as Claude Code, `tapeh auto` lets headless Claude
Code work on a project toward a checkable goal and then verifies the result itself, and
`tapeh eval` runs that over a set of agent tasks (below).

### Install

macOS (Apple silicon) and Linux (x86-64):

```sh
curl -fsSL https://tapehand.sh/install.sh | sh
```

Windows (x86-64), in PowerShell:

```powershell
irm https://tapehand.sh/install.ps1 | iex
```

The two scripts are in [install/](install). They fetch the archive for the system from the
[latest release](https://github.com/captured-ventures/tapehand/releases/latest), compare its checksum, copy its two programs into a
folder of the user and add that to the `PATH`. Run again, they update. [tapehand.sh](https://tapehand.sh) says what goes where. An
archive can also be unpacked by hand.

There is nothing else to install. `tapeh` is the program to use; `tapeh-plugin-host` is only needed for [plugins](#plugins) and has to
stay next to it.

The Linux `tapeh` is static, so it runs in any container; its `tapeh-plugin-host` needs glibc 2.34 or later (Ubuntu
22.04, Debian 12; not Alpine). The programs aren't signed by a known publisher: Windows may ask before the first start, and
macOS may block them if the archive came through a browser; `xattr -d com.apple.quarantine tapeh tapeh-plugin-host`
takes the mark off that it goes by.

To build them from source instead takes a current stable [Rust](https://rustup.rs) (on Windows also Visual Studio's C++ build tools,
which the Rust installer offers) and a few minutes:

```sh
cargo install --locked --git https://github.com/captured-ventures/tapehand tapehand-cli tapehand-plugin-host
```

To publish a release: set `version` in `Cargo.toml` (and run a build, for `Cargo.lock`), merge that,
and push the tag `v<version>`. The Release workflow does the rest, and publishes nothing if the install scripts fail with the new
archives. The scripts themselves stay as they are.

### Usage

Every command is an operation from `crates/ops` (spec §6.4). `--json` prints a JSON report,
`--dry-run` applies the change in memory and writes nothing, and every change is recorded so
`tapeh undo` can revert it. Paths inside a project are relative to the project file's directory.

A render replaces the output file if it exists, but never a file the project needs: the project file, audio its tracks and
clips play, a plugin's preset, or anything in `.tapeh/`, where tapehand keeps its own files. Nor does it replace another project
(`*.tapeh.json`). Undo couldn't bring those back, so such an output is refused (exit 2) before anything is mixed, on a dry run
too. Audio that only another project plays can be replaced: it may be a render of this one.

```sh
tapeh init show.tapeh.json
tapeh add-track show.tapeh.json audio/host.wav  --role voice          # id "host" from the file name
tapeh add-track show.tapeh.json audio/guest.wav --role voice --mono left
tapeh add-track show.tapeh.json ~/music/bed.wav --role music --id bed --copy   # outside: copy into audio/
tapeh set show.tapeh.json ch/bed/main/gain -8                         # static value
tapeh set show.tapeh.json ch/bed/main/gain -14 --at 1:30 --glide 2000 # automation (output time)
tapeh insert show.tapeh.json add host voice-clean
tapeh insert show.tapeh.json add host broadcast --id bc --param drive=4 --param output=-8
tapeh duck show.tapeh.json bed --by host,guest --param depth=10       # duck the bed under the voices
tapeh clip show.tapeh.json add bed --loop --loop-length 1:30          # loop the bed (see below)
tapeh edit show.tapeh.json cut 12:03.500 12:05 --reason silence       # source time
tapeh edit show.tapeh.json uncut 12:04 12:05                          # restore part of a cut
tapeh master show.tapeh.json --ceiling-dbtp -1 --target-lufs -16 --tail-ms 500
tapeh analyze show.tapeh.json                                         # loudness, peaks, noise floor, activity, crosstalk
tapeh detect show.tapeh.json silence --json                           # regions + suggested edit cuts
tapeh detect show.tapeh.json overlap                                  # also: clipping, level-jumps
tapeh detect show.tapeh.json loop                                     # tempo, bars and loop points of the music
tapeh render show.tapeh.json -o out/preview.wav --range 10:00,10:30   # a preview slice (output time)
tapeh diff show.tapeh.json out/a.wav out/b.wav                        # compare two renders
tapeh info show.tapeh.json --json
tapeh history show.tapeh.json
tapeh undo show.tapeh.json
tapeh requests show.tapeh.json                                        # what an agent asked for that waits for you (see below)
tapeh approve show.tapeh.json p1                                      # run it; or: tapeh reject show.tapeh.json p1
tapeh plan show.tapeh.json '[{"op": "edit", "args": {"action": "keep_only", "start": "0:10", "end": "58:00"}}]' --json
tapeh plan show.tapeh.json cuts.json --json                           # the same from a file, or - for stdin
tapeh render show.tapeh.json -o out/show.wav --format pcm24 --json
tapeh schema set                                                     # JSON Schemas of an op's args and report
tapeh op set show.tapeh.json --args '{"target": "mix/main/gain", "value": -1}'   # any op, raw JSON args
tapeh op set show.tapeh.json --args gain.json                         # the same from a file, or - for stdin
```

The examples here are for Bash and similar shells (macOS, Linux, Git Bash). **JSON in quotes needs one of those:** Windows
PowerShell and cmd change the quotes. There, give `plan` and `op --args` a file (its path is relative to the project
directory), or in PowerShell pipe the JSON in. Use a file if it has letters like `é`: Windows PowerShell pipes them as `?`.

```powershell
'{"target": "mix/main/gain", "value": -1}' | tapeh op set show.tapeh.json --args -
'[{"op": "edit", "args": {"action": "keep_only", "start": "0:10", "end": "58:00"}}]' | tapeh plan show.tapeh.json - --json
'{"target": "mix/main/gain", "value": -1}' > gain.json; tapeh op set show.tapeh.json --args gain.json
```

Other ops: `remove-track`, `track` (several track settings at once), `bus add|set|remove`,
`send <track> <bus> --level-db --tap input|pre|post`, `insert remove|set-param|bypass`,
`edit keep-only`, `plugins`. For effects and buses see [below](#effects-and-effect-returns), for plugins
[here](#plugins).

`set` targets: `ch/<track>/main/gain|pan|mute` and `mix/main/gain|mute` (these can be automated
with `--at`), and statically `ch/<track>/role|mono`, `ch/<track>/fx/<insert>/p/<param>`,
`ch/<track>/fx/<insert>/bypass`, `ch/<track>/send/<bus>/level`, `bus/<bus>/gain|mute`,
`bus/<bus>/fx/<insert>/p/<param>` and `.../bypass`, `ducker/<param>`.

Times are integer samples at 48 kHz or strings: clock time `"hh:mm:ss.fff"` / `"mm:ss.fff"`, or a
unit, `"12.5s"` / `"250ms"`, or a video frame at its rate, `"120f@29.97"` / `"120f@30000/1001"`
(23.976, 29.97, 59.94 and 119.88 mean the exact NTSC ratios; each frame is rounded to a sample on
its own, so nothing drifts). A decimal without a unit (`1.5`) is rejected as ambiguous. Cuts are
in source time (the files' own timeline) and apply to every track before any processing, with an
equal-power crossfade at each join; automation `at` is in output time (the edited render). Track
files are WAV, FLAC, MP3 or AAC, see [below](#audio-files).

Exit codes: 0 ok, 2 invalid arguments, 3 validation failure (the arguments don't fit the
project, or the result would break a project rule; nothing is written), 4 I/O (for `auto` and
`eval` also: `claude` not found), 5 `tapeh auto` ran but the project fails a goal check (and
`tapeh eval --min-pass-rate` not met). With `--json` a failure prints
`{"error": {"code", "kind", "message"}}`.

A project file (`*.tapeh.json`, spec §6.3; written pretty-printed with a stable key order, any
unknown field is rejected):

```json
{
  "version": 1,
  "sample_rate": 48000,
  "tracks": [
    { "id": "host", "file": "audio/host.wav", "role": "voice", "gain_db": -2.0, "pan": 0.0, "mute": false,
      "inserts": [ { "id": "voice_clean", "kind": "voice_clean" },
                   { "id": "bc", "kind": "broadcast", "params": { "drive": 4.0, "output": -8.0 } } ],
      "sends": [ { "bus": "room", "level_db": -16.0 } ] },
    { "id": "bed", "file": "audio/bed.wav", "role": "music", "gain_db": -8.0, "pan": 0.0, "mute": false,
      "duck_by": [ "host" ] }
  ],
  "buses": [ { "id": "room", "gain_db": 0.0, "return": true,
               "inserts": [ { "id": "reverb", "kind": "reverb", "params": { "decay": 0.8, "mix": 100.0 } } ] } ],
  "master": { "loudness": { "target_lufs": -16.0, "true_peak_dbtp": -1.0 }, "limiter": { "ceiling_dbtp": -1.0 },
              "tail_ms": 500.0, "ducker": { "depth": 10.0 } },
  "timeline": {
    "edits": [ { "op": "cut", "start": 34728000, "end": 34800000, "reason": "silence" } ],
    "automation": [ { "target": "ch/bed/main/gain", "at": 4320000, "value_db": -14.0, "glide_ms": 2000.0 } ],
    "crossfade_ms": 10.0
  },
  "history": [ { "op": "set", "args": { "target": "ch/bed/main/gain", "value": -8.0 },
                 "undo": [ { "path": "/tracks/1/gain_db", "before": 0.0 } ] } ]
}
```

### Audio files

| Content | Files |
|---|---|
| WAV: PCM 16, PCM 24 or float 32 | `.wav` |
| FLAC: the same samples as the WAV it was made from | `.flac` |
| MP3 | `.mp3` |
| AAC-LC | `.m4a`, `.aac`, and the first audio track of an `.mp4` or `.mov` video |

Mono or stereo, 8-384 kHz; the content decides, not the name. Not read: HE-AAC (`tapeh` says so
instead of decoding half of its spectrum), ALAC, Ogg, Opus, AIFF, more than two channels. Convert those first:
`ffmpeg -i in.webm -ac 2 out.wav`. Renders are WAV.

MP3 and AAC encoders put silence in front of the sound, 20 to 50 ms of it. Where the file states how
much (nearly every MP3 made by LAME, MP4s with an edit list, iTunes files) it is taken off to the sample,
at both ends; the audio of a video starts where it does in the video. Where the file doesn't, `tapeh`
leaves it in, as ffmpeg does, and the report has a note: `tapeh clip ... --from` can skip it. Damaged
parts become silence of the same length, with a note, so the rest stays in sync.

### Effects and effect returns

| `insert ... add <track>` | What it does | Parameters |
|---|---|---|
| `eq` | low and high cut, two shelves, three bells; flat until set | `low_cut`, `low_freq`, `low_gain`, `bell1_freq`, `bell1_gain`, `bell1_q` (also `bell2`, `bell3`), `high_freq`, `high_gain`, `high_cut`, `output` |
| `compressor` | one gain for both channels, soft knee, dry / wet mix | `threshold`, `ratio`, `knee`, `attack`, `release`, `makeup`, `sc_low_cut`, `mix` |
| `reverb` | a room, hall or church; `decay` is the time to fall by 60 dB | `decay`, `size`, `predelay`, `damp`, `low_cut`, `high_cut`, `width`, `mix` |
| `delay` | repeating echoes, side to side with `ping_pong` | `time`, `feedback`, `ping_pong`, `low_cut`, `high_cut`, `mix` |
| `broadcast` | a voice channel strip: compressor, de-esser, detail, expander | `tapeh insert` reports them all, with their ranges |
| `voice-clean` | neural noise removal (delays the sound; compensated) | the same |

They run in chain order before the fader. The first four add no latency. A **bus** is the sum of what
tracks send to it, through its own inserts and fader. With `--return` it is an **effect return**: it
is added to the main mix, so several tracks can share one reverb, each by as much as its send says.

```sh
tapeh analyze song.tapeh.json --spectrum                                    # third octaves: what sticks out
tapeh insert song.tapeh.json add vox eq --param low_cut=90 --param bell1_freq=400 --param bell1_gain=-5
tapeh insert song.tapeh.json add vox compressor --param threshold=-26 --param ratio=3 --param makeup=4
tapeh analyze song.tapeh.json --post-insert                                 # and what the compressor takes off
tapeh bus song.tapeh.json add room --return
tapeh insert song.tapeh.json add room reverb --bus --param decay=0.9 --param size=9
tapeh send song.tapeh.json vox room --level-db -12
tapeh send song.tapeh.json drums room --level-db -18
tapeh analyze song.tapeh.json --buses                                       # how wet that is, in LU
```

- **On a return, `mix` is 100:** the tracks are in the main mix already. `insert add` sets it when a
  reverb or delay is added to a return bus, and `render` says so when it isn't.
- **A return is ducked like the tracks that feed it:** what a ducked bed sends is ducked there too,
  what the voices send isn't. Returns come before the master fader, limiter and loudness target.
- **Without `--return`** a bus is a separate mix (a mix-minus, a stem): not in the main render,
  `tapeh render --bus <id>` renders it. A return can be rendered on its own in the same way.
- **Reverb and echoes ring on.** The render ends where the longest track does, unless `master
  --tail-ms` or `--length` gives them time; `render` notes how much is cut off.
- `voice-clean` can't go on a bus: its delay is compensated on tracks only. At most 7 buses. Sends,
  buses and effect parameters can't be automated yet, and the master takes no inserts.

### Plugins

An insert can be any VST3 or CLAP effect installed on the computer, on Windows, Linux and macOS.

```sh
tapeh plugins                                                              # what is installed (--search reverb)
tapeh plugins "Dragonfly Hall Reverb"                                      # its parameters, and how they read
tapeh insert song.tapeh.json add vox vst3 --plugin "Compressor Stereo" --param "Ratio=3:1" --param "Attack time=10 ms"
tapeh bus song.tapeh.json add hall --return
tapeh insert song.tapeh.json add hall vst3 --bus --plugin "Dragonfly Hall Reverb" --id verb --param "Dry Level=0 %" --param "Decay=2.5 s"
tapeh send song.tapeh.json vox hall --level-db -12
tapeh set song.tapeh.json "bus/hall/fx/verb/p/Low Cut" "120 Hz"
tapeh insert song.tapeh.json add drums vst3 --plugin "CHOWTapeModel" --preset presets/warm.vstpreset
tapeh insert song.tapeh.json add bass clap --plugin "Compressor Stereo"     # the CLAP version of a plugin
```

- **The kind is the format,** `vst3` or `clap`, and `tapeh plugins` shows it. Many plugins come as both and sound the
  same in either; `tapeh plugins <name>` shows the VST3 one unless `--kind clap` is given.
- **Values** are texts, as the plugin shows them (`"2.5 s"`, `"-6 dB"`, `"Tank"`), or a number from 0 to 1, the
  position of the knob. Quote a value that has no units, or it is taken for a position: `--param "Ratio='3'"`.
  The report says how each value reads afterwards. One the plugin doesn't have is refused, with its scale.
- **Presets** are `.vstpreset` files inside the project's directory. Values set on top of one win. CLAP has no
  common preset file: a CLAP plugin can only be given one it reads itself, and many read none. Use its VST3
  version there.
- **On a return, turn the plugin's dry sound off:** the tracks are in the main mix already.
- **Look-ahead is compensated** on tracks. On a bus a plugin that delays the sound is refused. A render
  notes when a reverb's tail is cut off; many reverbs don't say how long they ring, so that is a guess.
- **A plugin runs in its own process.** One that crashes, hangs (60 s without an answer) or puts out invalid
  samples ends the render with an error that names it, and no file is written.
- **Repeatable is up to the plugin.** tapeh's own effects give the same samples every time on one system (between
  Windows, Linux and macOS the last digits can differ). Many plugins do too on one computer, but not all, and renders that used one say so. The project records the plugin's
  version, and a render notes when another one is installed.
- **On another computer,** whatever its system, the plugin has to be installed too. A bypassed insert isn't loaded, so `tapeh insert ...
  bypass` renders the project without it.
- **What doesn't work:** instruments, side-chain inputs and further outputs, automating a plugin's parameters, its
  own window, 32-bit plugins, plugins for Intel Macs only, and formats other than VST3 and CLAP (so no AU). Licences are the plugin's business: activate
  it in its own program or a DAW first.

Plugins are looked for in the system's VST3 and CLAP folders and those in `TAPEH_PLUGIN_PATH` and `CLAP_PATH`.
`TAPEH_PLUGIN_HOST` names the helper if it isn't next to `tapeh`, `TAPEH_PLUGIN_TIMEOUT` the seconds a plugin may
take. In a Linux container many plugins need X11 libraries though no window is opened; the error says which is
missing.

A plugin is somebody else's native code, with your user's rights. `tapeh mcp` and `tapeh auto` therefore run none
unless they are started with `--plugins`.

VST is a trademark of Steinberg Media Technologies GmbH.

### Audio for video: clips, loops and an exact length

A track without clips plays its whole file from the start. `clip` places parts of files on a track
instead: where each starts, which part of the file plays, its gain and fades, and a loop. With a
program length (`master --length`) the render is exactly that long, to the sample, and a loop with no
length of its own runs to its end.

```sh
tapeh init spot.tapeh.json
tapeh master spot.tapeh.json --length 540f@29.97 --target-lufs -14           # the picture's length
tapeh add-track spot.tapeh.json audio/line1.wav --role voice --id vo --start 45f@29.97
tapeh clip spot.tapeh.json add vo --file audio/line2.wav --start 210f@29.97  # more lines, same track
tapeh add-track spot.tapeh.json audio/bed.wav --role music
tapeh detect spot.tapeh.json loop                                            # where the bed can loop
tapeh clip spot.tapeh.json add bed --loop --loop-start 0 --loop-end 9.6s --fade-out-ms 1500
tapeh insert spot.tapeh.json add vo broadcast                                # the channel strip
tapeh duck spot.tapeh.json bed --by vo --param depth=12                      # mid-side ducking
tapeh analyze spot.tapeh.json --ducking                                      # how far the bed is really down
tapeh render spot.tapeh.json -o out/spot.wav
```

- **Loops** repeat exactly every `end − start` samples, so a loop cut on the bar stays on the beat.
  Each seam is crossfaded (`--loop-crossfade-ms`, default 10) with the audio just before and after the
  region, at equal power corrected for how alike the two sides are, so matching material gets no level
  bump. A loop over a whole file has no audio around it: its seams are hard, and the report says so.
- <a id="finding-where-to-loop"></a>**Finding where to loop:** `detect loop` measures the tempo and the bars of the music tracks' files
  (or of `--files`) and lists stretches of whole bars that can repeat, best first, as positions in the
  file; with `--json`, `suggested_ops` has the `clip` step for the best one. What comes before the loop
  plays once, as an intro. It needs a steady beat and says so when it finds none (pads, ambience).
  The tempo may come out as half of what you would call it: a bar is then two of yours, and the loops
  hold. If it comes out as twice, take an even number of bars. A faint beat (`confidence` below 0.25)
  or another tempo that fits nearly as well (`other_bpm`) gets a note: listen first, or settle it with
  `--bpm` and `--beats-per-bar`.
- **Clip positions** are on the timeline before cuts, the one `edit` uses. Cuts move everything after
  them, which breaks sync with a picture: `edit` warns when the program length is fixed.
- **Ducking is mid-side**: the ducker lowers the middle of the music between 150 Hz and 5 kHz, where
  the voice sits, and leaves the sides, the lows and the air alone, so the music keeps its size.
  `analyze --ducking` measures it from renders, over the parts where someone speaks: `voice_band_db`
  is the mid between 300 Hz and 3 kHz, `attenuation_db` the whole signal. On wide music the second is
  small however well the voice is cleared.

A demo project: `cargo run -p tapehand-cli --example make_demo -- demo` writes
`demo/demo.tapeh.json` and two WAVs.

### Loudness, analysis and detection

**Two-pass loudness.** With `master.loudness` set (`tapeh master --target-lufs -16`; presets:
podcast -16 LUFS / -1 dBTP, music -14 / -1), `render` measures the mix's integrated loudness
(EBU R128, without the limiter), applies a static master gain (it also scales `mix/main/gain`
automation), runs the true-peak limiter at the ceiling (the lower of `true_peak_dbtp` and
`limiter.ceiling_dbtp`, within the limiter's -6..-1 dBTP) and measures again; if the limiter
moved it by more than 0.1 LU, one more render corrects the gain. The report's `loudness` gives
`measured_lufs`, `gain_db`, the `achieved_lufs` and `achieved_true_peak_dbtp` of the file as
written, and `pass` (±0.5 LU, true-peak ≤ the target). Bus renders and silent mixes are not
normalized (`applied: false`). `render --range <start>,<end>` (output time) writes a slice of the
full render: the same samples, the full program's gain.

**`analyze`** measures each track's edited source (pre-fader; `--post-insert` also after its
inserts), the rendered master and any `--file`: integrated LUFS, LRA, max momentary and
short-term, true-peak, sample peak, RMS, clipped samples, DC offset, L/R correlation, balance,
near-mono and a silent channel (set `--mono`), a noise floor, activity regions, crosstalk
between voice tracks, with `--ducking` how far the music is down while someone speaks, with
`--spectrum` the level per third octave, and with `--buses` each bus on its own. **`detect <kind>`** finds `silence` (every selected track below -50 dBFS for
1.5 s; defaults are the unmuted voice tracks), `overlap` (two voices at once, beyond their
bleed), `clipping`, `level-jumps` and `loop` (music, see [above](#finding-where-to-loop)); each
region has output and source times, samples and seconds, and a score. For silence, `suggested_ops` holds `edit cut` steps (source time) that
trim each silence to 0.5 s: pass `{"ops": suggested_ops}` to `plan`, then apply them. **`diff`**
compares two audio files (sample-exact or not, max and RMS difference, changed regions, LUFS and
true-peak deltas). Methods and thresholds (a simple energy VAD with hysteresis, an envelope-
correlation bleed estimate) are documented in `crates/analysis`. A mono file is measured as
played, on both channels (+3 LU over a one-channel reading).

### Conformance corpus

`corpus/projects/*.tapeh.json` are the corpus v1 cases (spec §8): gains, pans and mutes, cuts with
crossfades, automation, latency compensation with Voice Clean, Broadcast, Voice Clean, the
ducker, clips and loops with a fixed length, the effects, effect returns, compressed files, and podcast and music
loudness targets. Their inputs are generated (the compressed ones copied from `crates/media`), not committed:
`cargo run -p tapehand-corpus -- generate` writes `corpus/projects/inputs/` (bit-identical on
every platform). `corpus/expected/*.json` are the reference metrics. `cargo test` renders every
case twice (bit-identical), checks frames and input hashes exactly, LUFS within 0.05 LU and
true-peak within 0.1 dB, and the render's SHA-256 on the reference platform (Windows x86-64,
built with MSVC) only. `cargo run -p tapehand-corpus -- bless` (or `TAPEHAND_CORPUS_BLESS=1 cargo test -p
tapehand-corpus`) rewrites the expected metrics after an intended change.

### MCP server

`tapeh mcp <project>` serves one project over stdio (MCP, built on the official Rust SDK `rmcp`).
Every op in the registry is a tool with the same name (`add-track`, `edit`, `render`, ...), the
op's description and its argument schema; ops that write also take `dry_run`. Read ops are marked
read-only, destructive ops (`edit`, `remove-track`, `undo`, `render`) destructive. A tool returns
the same JSON as `tapeh <op> --json`; a failure is a tool error carrying the exit-code class
(`{"error": {"code": 2|3|4, "kind", "message"}}`). Paths are relative to the project directory,
and any argument that would reach outside it is refused unless it is under `--allow-paths <dir>`.
Resources: `tapeh://project` (the project file) and `tapeh://render/latest`. stdout carries only the
protocol; logs go to stderr.

Add it to Claude Code (the project path is fixed per server, so use an absolute path, or a path
relative to where Claude Code starts):

```sh
claude mcp add tapeh -- tapeh mcp /path/to/show.tapeh.json
claude mcp add -s project tapeh -- tapeh mcp show.tapeh.json   # writes .mcp.json for the repo
claude mcp add tapeh -- tapeh mcp /path/to/show.tapeh.json --auto-mode   # with the approval gate, see below
```

In PowerShell, write `"--"` with the quotes when a flag like `--auto-mode` follows. If `claude` is a script there, as after an
npm install, PowerShell drops a bare `--`, and `claude` takes the flag for one of its own.

or write `.mcp.json` yourself:

```json
{ "mcpServers": { "tapeh": { "type": "stdio", "command": "tapeh", "args": ["mcp", "show.tapeh.json"] } } }
```

The tools then appear as `mcp__tapeh__info`, `mcp__tapeh__edit`, and so on.

**Approval gate.** With `--auto-mode` (what `tapeh auto` uses) and without `--yes`, these calls
are not run:

- `full_render`: a `render` without `range`, or with a `range` covering 90% or more of the
  program or longer than `--max-preview-seconds` (default 120). Shorter previews run.
- `long_cut`: a call that would newly cut a region longer than `--max-cut-seconds` (default 30;
  each contiguous region removed from the timeline, in source time, clipped to the longest track:
  `edit cut`, `edit keep_only`, an `undo` that restores a cut; a cut next to earlier ones counts
  with them).
- `cut_total`: a call that newly cuts something and would bring the material cut since the server
  started above `--max-cut-total-seconds` (default 120, summed over every region, so many short
  cuts are caught too; restoring material lowers the total).
- `replace_project`: `init` with `force` on the served project.

They return `{"status": "needs_approval", "pending_id": "p1", "op", "args", "kind", "reason",
...}` (not an error) and wait as a **request** in `<project dir>/.tapeh/pending.json`; asking again for the same call
doesn't add it twice. Dry runs are never gated.

You answer a request, during the session or after it:

```sh
tapeh requests show.tapeh.json       # what waits, why, and the commands to answer it
tapeh approve show.tapeh.json p1     # run it, and take it off the list
tapeh reject show.tapeh.json p1      # take it off without running it
```

`tapeh auto` also asks about them when its session ends (see below). With any other client nobody asks by itself, so the
agent is told to point you to `tapeh requests`.

An approved request goes through the same checks as a call from the agent: it can't leave the project's folder
(`--allow-paths <dir>` allows another one, as for the server) or replace a file the project needs, even if the list was
edited. Otherwise it runs like a command of yours, so with the project's plugins. If it fails, it stays on the list. A held
`undo` is dropped, not run: it would undo a different change by now. Ids are not used twice.

`--yes` approves everything up front and turns the gate off. In any mode, a render may not overwrite a file the project needs or another project (the same
check as on the command line, see [Usage](#usage)); a render creates missing folders for an output inside the project directory.

**Plugins.** Without `--plugins` the server runs none: there is no `plugins` tool, `insert` refuses kinds
`vst3` and `clap`, and a project that has such inserts can't be rendered until they are bypassed. See [Plugins](#plugins).

### tapeh auto: let Claude do it, then check

> **Costs money.** `tapeh auto` runs a real Claude Code session on your Claude Code login and
> spends from your plan or account. `--max-budget-usd` (default 2) and `--max-turns` (default 40)
> cap one run; start low. `tapeh eval` runs one session per task.

```sh
tapeh auto show.tapeh.json --goal "Trim the dead air, even out the two voices, duck the bed" \
    --preset podcast-clean --max-budget-usd 0.5 --max-turns 20
```

`tapeh auto` writes a temporary MCP config (`.tapeh/auto-<run>.mcp.json`) that runs this `tapeh` as
`mcp <project> --auto-mode`, then starts headless Claude Code with the prompt (preset, your goal,
the checks, the working method) on stdin:

```sh
claude -p --output-format stream-json --verbose --mcp-config <file> --strict-mcp-config \
  --tools "" --allowedTools "mcp__tapeh__*" --permission-mode dontAsk --permission-prompts none \
  --restricted --max-turns <n> --max-budget-usd <x> [--model <m>]
```

Claude gets the tapeh tools and nothing else: `--tools ""` removes every built-in tool (Bash,
Edit, Read, web, ...), `--strict-mcp-config` drops other MCP servers (and claude.ai connectors
are turned off in its environment), `--allowedTools` pre-approves the tapeh tools, `dontAsk`
refuses anything else, and `--restricted` ignores settings files so no allow rules or hooks leak
in. A call to any other tool is still reported (`tool_violations`). Claude's stream-json events
go to `.tapeh/auto-log.jsonl` (appended, one run id per run, timestamps), and a compact view
(tool calls and short results) to stderr.

**Model and effort.** `tapeh auto` pins neither. Because `--restricted` ignores settings files, a
model or effort level saved in Claude Code doesn't apply here: without flags you get Claude Code's
defaults. Set them per run:

```sh
tapeh auto show.tapeh.json --goal "..." --model claude-opus-5-6 --claude-arg=--effort --claude-arg=medium
```

Claude Opus 5.6 needs Claude Code 2.1.354 or later (`claude update`); in older versions the `opus`
alias means an earlier Opus. Its default effort is `medium`, and a level doesn't mean the same amount
of thinking as on Opus 5.5, so compare levels, `low` included, with `tapeh eval` and the same flags
before settling on one. The environment is passed on to `claude`, so `ANTHROPIC_MODEL` still applies
when `--model` isn't given, and `CLAUDE_CODE_EFFORT_LEVEL` overrides `--effort`.

After Claude stops, **tapehand verifies the goal itself** (it never reads Claude's claims):

| Preset | Checks |
|---|---|
| `podcast-clean` | master −16 LUFS integrated ±0.5 LU; true-peak ≤ −1 dBTP; `detect silence` finds no silence of 1.5 s or more in the voice tracks; voice tracks within 3 LU of each other (after inserts and fader); an unmuted music track measurably ducked by ≥ 4 dB while someone speaks (rendered with and without it, compared over the voices' activity) |
| `music-balance` | master −14 LUFS ±0.5 LU; true-peak ≤ −1 dBTP; every unmuted track at most 6 LU above and 12 LU below the median track (a heuristic for "nothing sticks out, nothing is buried") |
| `video-mix` | master −14 LUFS ±0.5 LU (the level YouTube plays at); true-peak ≤ −1 dBTP; the program length is fixed, and still what it was at the start if it was set then; no new ripple cuts; every unmuted voice track goes through a `broadcast` insert; voice tracks within 3 LU of each other; an unmuted music track ducked by ≥ 6 dB in the voice band while someone speaks |

For `video-mix`, set the length before the run (`tapeh master --length`); otherwise put it in the goal.

Then it lists the calls the gate queued. On a terminal it asks y/n for each and runs the approved
ones through the same op code as the CLI, then verifies again; without a terminal (scripts, CI)
they stay as [requests](#mcp-server) and are listed with the `tapeh approve` command that runs each; it can be pasted into
PowerShell, cmd and Bash. A held `undo` is dropped either way. `--yes`
turns the gate off. Exit code 0 when every check passes, 5 when one fails. `--json` prints the
report (checks with their measurements, Claude's result with turns and cost, approvals, pending
calls). Other flags: `--model`, `--max-cut-seconds`, `--max-cut-total-seconds`, `--claude-bin`
(or `TAPEH_CLAUDE_BIN`), `--claude-arg` (extra arguments for claude), `--timeout-minutes`, `--plugins` (Claude may
use the installed [plugins](#plugins); a project that has some needs it).

### tapeh eval: agent tasks

`corpus/agent/*.json` holds agent tasks: a goal, a preset, an input generated at run time
(speech-like voices with pauses, level mismatches and music beds; music stems out of balance;
voiceover lines and a short music file for a video; a boxy voice, one that wanders off the mic, dry
stems that need a room),
optional setup ops, source regions that must not be cut (the speech), and overrides of the
preset's numbers. `tapeh eval` runs `tapeh auto` on a fresh copy of each and reports the pass rate,
turns and cost (from Claude's result event):

```sh
tapeh eval --dry-run                           # generate and check each task untouched, no Claude
tapeh eval --only podcast_music_bed --max-budget-usd 0.5 --keep   # one task, keep its folder and log
tapeh eval --max-budget-usd 0.5 --json         # all 20 tasks: up to 20 x $0.50
```

The tests run `auto` and `eval` against `tapeh-fake-claude` (a stand-in that speaks to the real
MCP server and prints canned stream-json; it never calls a model).

### Adding an op

Write `crates/ops/src/ops/<name>.rs` with a type implementing `tapehand_ops::Op` (name, an
LLM-facing description, kind, serde + `schemars` args and report, `run`), and add one line to the
`registry!` list in `crates/ops/src/ops/mod.rs`. History, undo, `--dry-run`, `plan`, `schema` and
`tapeh op <name> --args` work for it with no more code; a dedicated CLI subcommand is optional.

Crates:

- `crates/core` (`tapehand-core`): the sample contract (48 kHz, stereo, f32), the `AudioEffect`
  trait and dB helpers.
- `crates/engine` (`tapehand-engine`): the mixing engine with channel strips, inserts, buses,
  sends and effect returns, the equaliser, compressor, reverb and delay, the voice ducker, an EBU R128 loudness meter, a true-peak limiter and auto-ride, the
  Broadcast channel-strip insert and Voice Clean noise removal. It runs as a real-time thread on a
  wall clock, or offline through `engine::offline::Renderer` (synchronous, no thread, no rings;
  sample-accurate scheduled commands and latency compensation; its module docs list the default
  processing state).
- `crates/wavio` (`tapehand-wavio`): WAV read and write, and resampling to 48 kHz on load.
- `crates/media` (`tapehand-media`): decodes MP3, FLAC and AAC, in sync (WAV goes to `wavio`).
- `crates/timeline` (`tapehand-timeline`): ripple-cut edit lists, the output-to-source sample
  mapping, equal-power joins, and clips and loops (pure, no engine dependency).
- `crates/project` (`tapehand-project`): the project file schema and validation.
- `crates/ops` (`tapehand-ops`): the operation set: the op registry with JSON Schemas, history
  and undo, the render (with two-pass loudness) and the analysis ops.
- `crates/analysis` (`tapehand-analysis`): measurements on buffers for `analyze`, `detect` and
  `diff` (the engine's R128 meter and true-peak, activity, silence, overlap, bleed, clipping,
  level jumps, spectrum, loops, diffs).
- `crates/plugins` (`tapehand-plugins`): finds installed VST3 and CLAP plugins and talks to the
  helper process that runs one; the protocol, preset files, and what a plugin's texts mean.
- `crates/plugin-host` (`tapehand-plugin-host`): that helper, the `tapeh-plugin-host` binary. The only crate
  that loads other people's code.
- `crates/test-plugin`: a VST3 and CLAP plugin for the tests, which also misbehaves on request. Not shipped.
- `crates/corpus` (`tapehand-corpus`): the conformance corpus generators, runner and check.
- `crates/cli` (`tapehand-cli`): the `tapeh` binary.
- `crates/mcp` (`tapehand-mcp`): the MCP server (`tapeh mcp`): tools generated from the op
  registry, the path guard and the approval gate.
- `crates/agent` (`tapehand-agent`): `tapeh auto` (headless Claude Code, presets, the prompt,
  verification, approvals) and `tapeh eval` (agent tasks and their input generators).
- `crates/addr` (`tapehand-addr`): the text grammar for control targets
  (public form with project track ids: `ch/host/main/gain`; `mix/main/mute`, `ducker/depth`, ...),
  the fader law and the value types.

Still to come (spec §6.4): more edit ops (fade, gap-close, nudge) and `--stems`.

## Build and test

Needs a stable Rust toolchain. CI runs on Windows, Linux and macOS.

```sh
cargo test --workspace --locked
cargo build --release --locked
```

How to contribute is in [CONTRIBUTING.md](CONTRIBUTING.md), and how to report a security problem in
[SECURITY.md](SECURITY.md).

`cargo test` includes the conformance corpus (above) and the engine's numeric selftest (`crates/engine/tests/selftest.rs`). It runs
the real-time engine with two test tones for a few seconds and checks gain, pan, mute, solo, insert
bypass and master gain against closed-form RMS values. If the machine pauses it long enough for a
tone to run dry, that attempt is repeated (three in all at most) and the log says so; a wrong value
while nothing ran dry fails at once. On a machine that is always too slow, set `TAPEHAND_SLOW_MACHINE=1`: the test then
passes with a warning if every attempt ran dry.

Two ignored tests need data that is not in the repo. Set the variable, then run
`cargo test -p tapehand-engine -- --ignored`:

- `TAPEHAND_EBU_TESTSET=<folder>`: the R128 meter against the official EBU test set
  (`crates/engine/tests/loudness_r128.rs`).
- `TAPEHAND_SPEECH_WAV=<file>`: Voice Clean quality on a real 48 kHz speech recording
  (`crates/engine/src/denoise.rs`).

## Where it comes from

The mixing engine (`crates/core`, `crates/engine`), the grammar for control targets (`crates/addr`) and the beginnings of the
VST3 host (`crates/plugin-host`) come from the author's own desktop mixer for streamers, a separate program that isn't
public. Everything else was made for tapehand. The history here starts with a single commit; what was decided before
it, and why, is in [the spec](docs/specs/tapehand.md).

## License

MIT, see [LICENSE](LICENSE). The programs also contain other people's software: `THIRD-PARTY-LICENSES.txt` in each
release archive lists it, with the license texts. Plugins you install yourself come with their own terms.
