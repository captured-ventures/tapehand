# Working on tapehand

The rules for a change are in [AGENTS.md](../AGENTS.md), and what was decided, and why, in the [spec](specs/tapehand.md).

## Build and test

Needs a stable Rust toolchain. CI runs on Windows, Linux and macOS.

```sh
cargo test --workspace --locked
cargo build --release --locked
```

How to contribute is in [CONTRIBUTING.md](../CONTRIBUTING.md), and how to report a security problem in
[SECURITY.md](../SECURITY.md).

`cargo test` includes the [conformance corpus](#conformance-corpus) and the engine's numeric selftest (`crates/engine/tests/selftest.rs`). It runs
the real-time engine with two test tones for a few seconds and checks gain, pan, mute, solo, insert
bypass and master gain against closed-form RMS values. If the machine pauses it long enough for a
tone to run dry, that attempt is repeated (three in all at most) and the log says so; a wrong value
while nothing ran dry fails at once. On a machine that is always too slow, set `TAPEHAND_SLOW_MACHINE=1`: the test then
passes with a warning if every attempt ran dry.

Two ignored tests need data that is not in the repo. Set both variables, then run
`cargo test -p tapehand-engine -- --ignored`; with only one, put `loudness` or `denoise_speech` before the `--`:

- `TAPEHAND_EBU_TESTSET=<folder>`: the R128 meter against the official EBU test set
  (`crates/engine/tests/loudness_r128.rs`).
- `TAPEHAND_SPEECH_WAV=<file>`: Voice Clean quality on a real 48 kHz speech recording
  (`crates/engine/src/denoise.rs`).

`cargo run -p tapehand-cli --example make_demo -- demo` writes a demo project,
`demo/demo.tapeh.json`, and two WAVs.

## Adding an op

Write `crates/ops/src/ops/<name>.rs` with a type implementing `tapehand_ops::Op` (name, an
LLM-facing description, kind, serde + `schemars` args and report, `run`), and add one line to the
`registry!` list in `crates/ops/src/ops/mod.rs`. History, undo, `--dry-run`, `plan`, `schema` and
`tapeh op <name> --args` work for it with no more code; a dedicated CLI subcommand is optional.

## Crates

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

## Conformance corpus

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

## tapeh eval: agent tasks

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

## Publishing a release

To publish a release: set `version` in `Cargo.toml` (and run a build, for `Cargo.lock`), merge that,
and push the tag `v<version>`. The Release workflow does the rest, and publishes nothing if the install scripts fail with the new
archives. The scripts themselves stay as they are. Then it starts the Site workflow, which puts the manual for this version on
[tapehand.sh](https://tapehand.sh/docs/).

Afterwards, run `python .claude/skills/sync/check.py`: it compares the README, the manual, the site, the About box and the release notes with the
program people now get. [The skill next to it](../.claude/skills/sync/SKILL.md) says what to do about each difference.

The workflows name every action by its full commit, with the version behind it: `actions/checkout@3d3c42e… # v7.0.1`. A tag can be
moved to other code, a commit can't. Once a month, Dependabot opens one pull request with the newer versions
(`.github/dependabot.yml`). `dtolnay/rust-toolchain` has to be a commit from its `master` branch: the others disappear in time.

## Where it comes from

The mixing engine (`crates/core`, `crates/engine`), the grammar for control targets (`crates/addr`) and the beginnings of the
VST3 host (`crates/plugin-host`) come from the author's own desktop mixer for streamers, a separate program that isn't
public. Everything else was made for tapehand. The history here starts with a single commit; what was decided before
it, and why, is in [the spec](specs/tapehand.md).
