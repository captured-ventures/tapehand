<!--
DRAFT for v0.1.0. It replaces the README.md in the root of the repository at the release, not before. True first:

- Both install lines work, on Windows and Linux (x86-64) and macOS (Apple silicon). The scripts are written, in install/, but tapehand.sh
  doesn't serve them yet, and there is no release for them to install.
- The repository is public. Until then nobody else can use the cargo line or the links.
- The terminal app is built and the two drawings are replaced by screenshots, or the drawings keep their names and the words under them.
- "claude mcp add" has been tried on each system, in Windows PowerShell too. It wasn't for this draft. Every tapeh line was run, in Bash
  and in Windows PowerShell, and the cargo line only against a local copy of the repository.
- The outline at the end has become text, and the pages it names exist.

Then adapt the paths: ../mark/ becomes brand/mark/, the drawings are in brand/readme/, and "build from source" goes to docs/install.md.
AGENTS.md sends people to this file for "Adding an op" and the exit codes: change that too. The release archives contain this file without
its pictures, so the text has to do without them. social.png is uploaded in the repository's settings; nothing links to it.
-->

<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="../mark/lockup-on-dark.svg">
    <img src="../mark/lockup-on-light.svg" alt="tapehand" height="64">
  </picture>
</h1>

**Hand your agent the tape.**<br>
Agentic audio mixing and editing

tapehand is a free, open-source command-line tool that mixes podcasts and the sound of videos, made for AI agents to use. You say what
you want to hear, and your agent cuts the long pauses, turns the music down while someone speaks, and sets the loudness. tapehand
measures the result, so you don't have to take the agent's word for it.

It is for people who make podcasts and videos with a coding agent such as Claude Code, and for developers who need an audio step that
takes JSON and gives the same file every time on the same system (third-party plugins aside). tapehand runs entirely on your computer;
only the agent may need a network.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="drawing-session-dark.png">
  <img src="drawing-session-light.png" width="832" alt="Drawing of the planned terminal app with a podcast open. Side A, as recorded, is 16.0 s long, and the agent's change 1 cuts 6.55–8.55 s out of it. Side B, the mix, is 14.0 s long and has the tracks host, guest and music. Change 2: the music is 6.3 dB down while someone speaks. Change 3: the mix is set to −16.0 LUFS, on target, with a true peak of −7.9 dBTP, under the limit of −1. Number 4, rendering the whole mix, waits for approval.">
</picture>

*This is a drawing of the planned terminal app, which isn't built yet. Side A is the recording, side B is the mix, 1 to 3 mark what the
agent did, and 4 waits for you. The levels are from another test recording than the examples below. Today you use tapehand through your
agent or from the shell. It can't play sound: listen in any player.*

## Install

macOS (Apple silicon) and Linux (x86-64):

```sh
curl -fsSL https://tapehand.sh/install.sh | sh
```

Windows (x86-64), in PowerShell:

```powershell
irm https://tapehand.sh/install.ps1 | iex
```

The programs aren't signed, so your system may ask before the first start. Or [build them from source](../../README.md#install) with
[Rust](https://rustup.rs), in a few minutes:

```sh
cargo install --locked --git https://github.com/captured-ventures/tapehand tapehand-cli tapehand-plugin-host
```

## With your agent

tapehand is an MCP server, which is how an agent gets its tools. We have tried it with Claude Code. Connect it once, in the folder with
your recordings:

```sh
claude mcp add tapeh -- tapeh mcp episode.tapeh.json --auto-mode
```

In PowerShell, put the two dashes in quotes, `"--"`: it may drop them otherwise. `episode.tapeh.json` is the project file. It doesn't have to exist yet, your agent creates it. Start Claude Code in that folder and say:

> host.wav, guest.wav and music.wav are one podcast episode. Cut the long pauses, keep the music down while someone speaks, bring it to
> −16 LUFS, and render it to final.wav.

LUFS says how loud something is to the ear. −16 is our target for podcasts, −14 for videos. This is what tapehand reports back to the
agent, here for a short test recording, with a script making the agent's calls:

| Asked for | Reported |
|---|---|
| Long pauses | One of 2.5 s, at 6.30–8.80 s. Suggested cut: 6.55–8.55 s, which leaves 0.5 s. |
| That cut, ducked music, −16 LUFS | Three changes, recorded in the project. Each can be undone. |
| Measurements | Mix −16.0 LUFS, target −16 ±0.5: passed. True peak −1.3 dBTP, limit −1: passed. Music 5.0 dB down while someone speaks. |
| The whole mix as `final.wav` | `needs_approval`: "a full render (no range) needs the user's approval in auto mode". Nothing is rendered. |

**The final render waits for you,** as a request. tapehand tells the agent to point you to it. You answer in a terminal, in the same folder:

```sh
tapeh requests episode.tapeh.json      # what waits, and why
tapeh approve episode.tapeh.json p1    # run it: now there is a final.wav
```

If you don't agree, `tapeh reject episode.tapeh.json p1` takes the request off the list. Then tell the agent what to change, or take back its
last change with `tapeh undo episode.tapeh.json`, and again for the one before. Cuts and settings are kept in the project file, not in your
recordings.

`--auto-mode` is what makes full renders and long cuts wait. It holds what goes through tapehand's own tools. An agent that may also use
your shell could run `tapeh` there without waiting for you, `tapeh approve` included.

## From the shell

The same mix by hand: add the tracks, look for long pauses, cut one, duck the music under the voices, set the loudness, render, measure.

```sh
tapeh init episode.tapeh.json
tapeh add-track episode.tapeh.json host.wav --role voice
tapeh add-track episode.tapeh.json guest.wav --role voice
tapeh add-track episode.tapeh.json music.wav --role music
tapeh detect episode.tapeh.json silence
tapeh edit episode.tapeh.json cut 6.55s 8.55s
tapeh duck episode.tapeh.json music --by host,guest
tapeh master episode.tapeh.json --target-lufs -16 --true-peak-dbtp -1
tapeh render episode.tapeh.json -o final.wav
tapeh analyze episode.tapeh.json --ducking
```

For the same test recording, the last two print this, among other things (shortened at …):

```text
loudness PASS (target -16.0 LUFS, true-peak <= -1.0 dBTP): … achieved -16.0 LUFS, true-peak -1.3 dBTP
music under speech: down 5.0 dB …
```

`final.wav` is the same file as the agent's, byte for byte. Add `--json` to any command and it prints its report as JSON.

---

# Outline of the rest

Not text yet. Each line says what the section holds, and which part of today's README moves to which page.

1. **What it can do.** The list of what works, one line each, with links to the pages. "Audio files" moves to `docs/audio-files.md`,
   "Effects and effect returns" to `docs/effects.md`, "Plugins" to `docs/plugins.md`. "Status: pre-v1" goes.
2. **The sound of a video.** A second, shorter example: an exact length, looped music, −14 LUFS. "Audio for video" moves to `docs/video.md`.
3. **Let it work alone.** `tapeh auto`: a goal, the checks, and a question for each call that waits. First of all, that it costs money.
   "tapeh auto" moves to `docs/auto.md`, with the presets, the model and the effort.
4. **What an agent may do.** The promises of `SECURITY.md` in five lines, and what they don't cover. "MCP server" with the approval gate
   moves to `docs/mcp.md`.
5. **In scripts and containers.** JSON in and out, exit codes, the static Linux program. "Usage" moves to `docs/commands.md` with the exit
   codes, targets and times, and its project file to `docs/project-file.md`. "Loudness, analysis and detection" moves to `docs/measuring.md`.
6. **What it can't do.** Play sound, the terminal app, the formats it doesn't read, and what is still to come.
7. **Help and contributing.** Links to `CONTRIBUTING.md`, `SECURITY.md` and `AGENTS.md`. "Adding an op", "Build and test", "Conformance
   corpus", "tapeh eval" and how to publish a release move to `docs/development.md`. "Install" moves to `docs/install.md`.
8. **License.** MIT, copyright Captured Ventures, LLC, the licences of what is built in, and the line on the VST trademark. "Where it comes
   from" moves to `docs/development.md`.
