<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="brand/mark/lockup-on-dark.svg">
    <img src="brand/mark/lockup-on-light.svg" alt="tapehand" height="64">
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
  <source media="(prefers-color-scheme: dark)" srcset="brand/readme/drawing-session-dark.png">
  <img src="brand/readme/drawing-session-light.png" width="832" alt="Drawing of the planned terminal app with a podcast open. Side A, as recorded, is 16.0 s long, and the agent's change 1 cuts 6.55–8.55 s out of it. Side B, the mix, is 14.0 s long and has the tracks host, guest and music. Change 2: the music is 6.3 dB down while someone speaks. Change 3: the mix is set to −16.0 LUFS, on target, with a true peak of −7.9 dBTP, under the limit of −1. Number 4, rendering the whole mix, waits for approval.">
</picture>

*This is a drawing of the planned terminal app, which isn't built yet. Side A is the recording, side B is the mix, 1 to 3 mark what the
agent did, and 4 waits for you. Its levels come from a different test recording than the examples below. Today you use tapehand through your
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

In a new terminal, `tapeh --version` shows that it worked. Run the same line again to update. [tapehand.sh](https://tapehand.sh) says
what the script changes on your computer. The programs aren't signed, so your system may ask before the first start. Or
[build them from source](docs/install.md#building-from-source) with [Rust](https://rustup.rs), in a few minutes:

```sh
cargo install --locked --git https://github.com/captured-ventures/tapehand tapehand-cli tapehand-plugin-host
```

## With your agent

tapehand is an MCP server, which is how an agent gets its tools. We have tried it with Claude Code. Give each episode a folder of
its own, and connect it there once. On macOS and Linux, and in Git Bash:

```sh
claude mcp add tapeh -- tapeh mcp episode.tapeh.json --auto-mode
```

In PowerShell, with the two dashes in quotes:

```powershell
claude mcp add tapeh "--" tapeh mcp episode.tapeh.json --auto-mode
```

`episode.tapeh.json` is the project file. It doesn't have to exist yet, your agent creates it. Start Claude Code in that folder and say:

> host.wav, guest.wav and music.wav are one podcast episode. Cut the long pauses, keep the music down while someone speaks, bring it to
> −16 LUFS, and render it to final.wav.

LUFS says how loud something is to the ear: our target is −16 for podcasts and −14 for videos. The true peak, in dBTP, is the highest
point of the sound; above 0 it can distort. This is what tapehand reports back to the agent, here for a short test recording. A script
made these calls, not a live agent:

| Asked for | Reported |
|---|---|
| Long pauses | One of 2.5 s, at 6.30–8.80 s. Suggested cut: 6.55–8.55 s, which leaves 0.5 s. |
| That cut, music down under the voices, −16 LUFS | Three changes, recorded in the project. Each can be undone. |
| Measurements | Mix −16.0 LUFS, target −16 ±0.5: passed. True peak −1.3 dBTP, limit −1: passed. Music 5.0 dB down while someone speaks. |
| The whole mix as `final.wav` | `needs_approval`: "a full render (no range) needs the user's approval in auto mode". Nothing is rendered. |

**The final render waits for you,** as a request. tapehand tells the agent to point you to it. You answer in a second terminal, in the
same folder:

```sh
tapeh requests episode.tapeh.json             # what waits, and why: here it is p1
tapeh analyze episode.tapeh.json --ducking    # if you like, measure the mix yourself
tapeh approve episode.tapeh.json p1           # run it: now there is a final.wav
```

If you don't agree, `tapeh reject episode.tapeh.json p1` takes the request off the list. Then tell the agent what to change, or take back its
last change with `tapeh undo episode.tapeh.json`, and again for the one before. Cuts and settings are kept in the project file, not in your
recordings.

Despite its name, `--auto-mode` is what makes full renders and long cuts wait. It covers tapehand's own tools: an agent that may also use
your shell could run `tapeh` there without waiting for you, `tapeh approve` included.

## From the shell

The same mix by hand: add the tracks, look for long pauses, cut one, duck the music under the voices, set the loudness, render, measure.

```sh
tapeh init episode.tapeh.json
tapeh add-track episode.tapeh.json host.wav --role voice
tapeh add-track episode.tapeh.json guest.wav --role voice
tapeh add-track episode.tapeh.json music.wav --role music
tapeh detect episode.tapeh.json silence          # in our test recording: 6.3 to 8.8 s
tapeh edit episode.tapeh.json cut 6.55s 8.55s    # leaves 0.5 s of it; your times will differ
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

`final.wav` is the same file as the agent's, byte for byte.

## What it can do

- **Mix** tracks into one stereo WAV file: levels, panning, and changes over time. See [Commands](docs/commands.md).
- **Cut** the same stretch out of every track, with smooth joins, and put a part of a cut back.
- **Turn music down under voices.** Only its middle goes down, and only in the range where voices are, so the music stays wide.
- **Reach a loudness target** and keep the peaks under a limit, then measure the finished file. See
  [Loudness, analysis and detection](docs/measuring.md).
- **Find** long pauses, clipping, people talking over each other, jumps in level, and places where music can loop.
- **Read** WAV, FLAC, MP3 and AAC, and the sound of MP4 and MOV videos. See [Audio files](docs/audio-files.md).
- **Add effects:** equaliser, compressor, reverb, delay, a broadcast strip and noise removal for voices. See [Effects](docs/effects.md).
- **Use your plugins:** the VST3 and CLAP effects installed on your computer. We have tried several free ones, not all. See
  [Plugins](docs/plugins.md).
- **Undo** the changes to a project, one after the other. The history is part of [the project file](docs/project-file.md), which is JSON
  you can read.

## The sound of a video

Here the sound has to be exactly as long as the picture. In this example a voice-over starts two seconds into a video of 30 seconds, and
the music is looped until the end:

```sh
tapeh init clip.tapeh.json
tapeh master clip.tapeh.json --length 900f@30 --target-lufs -14    # 900 frames, 30 a second
tapeh add-track clip.tapeh.json voiceover.wav --role voice --start 2s
tapeh add-track clip.tapeh.json music.wav --role music
tapeh detect clip.tapeh.json loop                                  # in our music: 2.286 to 11.429 s
tapeh clip clip.tapeh.json add music --loop --loop-start 2.286s --loop-end 11.429s --fade-out-ms 1500
tapeh duck clip.tapeh.json music --by voiceover
tapeh render clip.tapeh.json -o sound.wav
```

`sound.wav` is as long as the picture, to the sample. tapehand doesn't write videos: put the file under the picture in your video editor,
or with [ffmpeg](https://ffmpeg.org):

```sh
ffmpeg -i picture.mp4 -i sound.wav -map 0:v -map 1:a -c:v copy video.mp4
```

More is in [Audio for video](docs/video.md): several clips on a track, and frame rates such as 29.97.

## Give it a goal

**This costs money:** `tapeh auto` runs a real Claude Code session on your login.

It gives Claude Code a goal and tapehand's tools, and nothing else. When Claude stops, tapehand measures the project itself and says which
checks passed.

```sh
tapeh auto episode.tapeh.json --preset podcast-clean --max-budget-usd 0.5 --goal "Cut the long pauses and even out the two voices"
```

`podcast-clean` checks the loudness, the peaks, that no long pause is left, that the voices are about equally loud, and how far the music is
down. The other presets are `music-balance` and `video-mix`. Full renders and long cuts wait here too: at the end, `tapeh` asks you about
each, or leaves them as requests if there is no terminal to ask in. Without `--max-budget-usd`, a run stops at 2 dollars. More is in
[tapeh auto](docs/auto.md).

## What an agent may do

Through tapehand's own tools:

- It stays in the project's folder. Other paths are refused, unless you started `tapeh mcp` with `--allow-paths`.
- It runs no plugins, unless you started tapehand with `--plugins`.
- With `--auto-mode`, full renders wait for you, and so do cuts of more than 30 seconds, or 120 seconds in all, and starting the
  project over.
- It can't render onto a recording the project uses, or onto another project.
- Every change it makes to the project is recorded, and you can undo it. Only starting it over can't be undone.

This holds for tapehand's tools only. An agent that may use your shell can do whatever the shell allows. And a plugin is somebody else's
program, with your user's rights. [SECURITY.md](SECURITY.md) has all of it, and [The MCP server](docs/mcp.md) the settings.

## In scripts and containers

- With `--json`, reports are printed as JSON, and errors too. `tapeh op` also takes its arguments as JSON, and `tapeh schema`
  prints what each operation takes and returns, as JSON Schema.
- `--dry-run` says what would change, and writes nothing.
- The exit code is 0 if it worked, 2 for wrong arguments, 3 if they don't fit the project, 4 if a file can't be read or written, and 5 if
  `tapeh auto` ran but a check failed. A mix that misses its loudness target is no error: look at `loudness.pass` in what
  `tapeh render --json` prints.
- The install lines take the latest release. [Installing](docs/install.md) says how to stay on one version.
- On Linux, `tapeh` is a single static program that runs in any x86-64 container. Only the helper for plugins needs more: glibc 2.34 or later.

## What it can't do

- **Play sound,** record, or work live. The terminal app in the drawing above is planned to play; it isn't built yet.
- **Know what is said.** It goes by pauses, levels and loudness, so it can't find "the part about the holiday" for you.
- **Read** Ogg, Opus, AIFF, ALAC, HE-AAC, or more than two channels. [Convert those first](docs/audio-files.md).
- **Write** anything but stereo WAV files at 48 kHz.
- **Run on** Intel Macs, or Windows and Linux on ARM, out of the box. You would have to build it there, and we haven't tried that.

Also planned: more kinds of edits, and a file for each track.

## Manual, help and contributing

The manual: [Installing](docs/install.md), [Commands](docs/commands.md), [The project file](docs/project-file.md),
[Audio files](docs/audio-files.md), [Effects](docs/effects.md), [Plugins](docs/plugins.md), [Audio for video](docs/video.md),
[Loudness, analysis and detection](docs/measuring.md), [The MCP server](docs/mcp.md), [tapeh auto](docs/auto.md). If these links don't
work where you read this, it is at <https://github.com/captured-ventures/tapehand/tree/main/docs>.

Something doesn't work, or you have an idea? [Open an issue](https://github.com/captured-ventures/tapehand/issues). Please report
security problems [in private](SECURITY.md). To change tapehand itself, start with [CONTRIBUTING.md](CONTRIBUTING.md); how it is built and tested is in
[Working on tapehand](docs/development.md).

## License

MIT, see [LICENSE](LICENSE). Copyright Captured Ventures, LLC. The programs also contain other people's software:
`THIRD-PARTY-LICENSES.txt` in each release archive lists it, with the license texts. Plugins you install yourself come with their own terms.
VST is a trademark of Steinberg Media Technologies GmbH.
