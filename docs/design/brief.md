# Design brief: tapehand

For the designer (a person or an agent) who gives tapehand its look for the first public release, v0.1.0.
Everything you need is on this page. Written 2026-12-22.

## In short

**tapehand** is a free, open-source command-line tool that mixes audio, made to be used by AI agents. You tell your
agent "put this music under my voiceover, make it loop to the end of the video, and get it to YouTube's level". The agent
does it with tapehand, and tapehand measures the result, so nobody has to take the agent's word for it.

We need a mark, a palette, a README, an install page, and the design of a terminal app. They should look like one
thing, and that thing should look at home in a terminal.

**Start with round 1** (see [How we work](#how-we-work)): two or three directions, then stop, and the owner picks one.

## Who it is for

1. **People who make videos, motion pieces and podcasts with a coding agent** such as Claude Code. They know what
   good sound is, but don't want to open an audio editor for it. They will see the README, the installer and the terminal app.
2. **Developers who build workflows with agents,** and need an audio step that runs in a container, takes JSON and gives
   the same result every time. They read the README for five minutes and decide.
3. **Agents.** They never see the design, but the README has to work as plain text for them too.

## What is true, and what isn't yet

Please keep these three apart. Everything public may only claim what is in the first list.

**Works today**
- Mixes tracks into one stereo WAV file (48 kHz): levels, panning, fades, music that ducks under voices, loops,
  cuts with smooth joins, and a loudness target (such as −16 LUFS for podcasts and −14 for video).
- Reads WAV, FLAC, MP3 and AAC, and the sound of MP4 and MOV videos.
- Built-in effects: equaliser, compressor, reverb, delay, a broadcast voice strip, and noise removal for voices.
- Uses the VST3 and CLAP plugins installed on the computer. We tried several free ones, not all of them.
- Finds silences, clipping, people talking over each other, and good loop points in music.
- Agents use it as an MCP server or through JSON on the command line. Tried with Claude Code.
- `tapeh auto` has Claude Code work on a project towards a goal, then checks the result with its own measurements.
  The final render, and long cuts, wait for a person to approve them.
- Every change is recorded and can be undone. Without third-party plugins, the same project gives exactly the same file every time.
- Runs on Windows and Linux (x86-64) and macOS (Apple silicon), entirely on your computer. The agent may need a network; tapehand doesn't.

**Decided, not built**
- The terminal app described below, including playing sound. **tapehand can't play anything today.**
- Installing with one line, and building from source for those who prefer it. The programs won't be signed.
- Open source under the MIT licence, copyright Captured Ventures, LLC. The repository isn't public yet.

**Proposed, not decided**
- The commands `tapeh setup`, `tapeh update` and `tapeh doctor`.
- What is on the install page.
- After v0.1.0: a small local web page for listening, comparing and approving. Don't design it, but don't choose
  anything that only works in a terminal.

**Please don't claim:** "AI mastering", "real time", "works with every plugin", numbers of users, or anything
about how it compares with other tools.

## The name

- **tapehand** is the product: one word, lower case, also at the start of a sentence.
- **`tapeh`** is what you type, always in code style. Files, folders and settings follow it: `show.tapeh.json`.
- The domain is **tapehand.sh**.
- The idea is a **stagehand for your audio**: someone in black who knows where everything goes, does it
  quietly, and is never the star. "Tape" is what people cut and spliced before screens.

This is a starting point, not a rule. If you use tape, think of the craft (splicing block, razor, grease pencil, leader
tape) before the cassette, which everybody has seen. A hand is an obvious idea too, so it needs a good reason.

**Steer clear of**
- **TapeHead,** an audio plugin by Massey, and **EffeTune Mixwright,** another plugin. Look at both, so that ours can't be
  mistaken for them.
- The logos of Anthropic, Claude, plugin makers, YouTube or anyone else.
- Robots, sparkles, purple gradients and glowing waveforms. It is a tool that measures things.

## How it sounds

Plain, short and exact. It says what happened and by how much, and admits what it couldn't do. It doesn't cheer.

| Yes | No |
|---|---|
| Cut 2.0 s of the long pause and left 0.5 s. | Optimized your podcast's pacing! |
| Music drops 6 dB while someone speaks. | Smart ducking applied. |
| The full render waits for your approval. | Oops! We need your permission. |

We have no tagline. Please propose three.

## What to deliver

Put the files in `brand/`, with sources that can be edited. Everything ships in a public MIT repository, so it has to be
your own work, or carry a licence that allows that (fonts: SIL Open Font License or similar). List where
anything borrowed comes from.

### 1. Mark
- The mark, the wordmark, and both together, as SVG, for light and dark backgrounds.
- It has to work **in one colour**, at **16 pixels**, and **in a terminal**: at most 5 lines by 40 columns, in one version with Unicode
  block characters and one in plain ASCII.
- Favicon: SVG, plus PNG at 32 and 180 pixels.

### 2. Palette, as a file programs read
One `brand/tokens.json` that the terminal app loads, and web pages can turn into CSS variables. Each colour is named after its job,
not its hue, and has a value for:

| | Dark background | Light background |
|---|---|---|
| True colour | hex | hex |
| 256 colours | index | index |
| 16 colours | name | name |

Jobs that need a colour:
- **Tracks:** voice, music, sound effects, other.
- **On the timeline:** playhead, selection, cut-out part, fade, and where music is ducked.
- **Meters:** fine, close to the limit, over the limit, and the target line.
- **Changes:** made by the agent, made by you, waiting for approval, undone.
- **Results:** passed, warning, failed.
- **Interface:** quiet text, borders, focus, one accent.

Rules:
- **Colour is never the only sign.** Everything has to work with colour switched off (`NO_COLOR`), and for people who can't tell
  red from green. Add a character, a word or a position.
- Ordinary text and the background stay the terminal's own. We don't know what colour they are.
- Text in colour has a contrast of at least 4.5:1, checked on black, on `#1e1e1e`, on white and on `#fdf6e3`.
- In 16 colours the user's theme decides what "red" looks like, so meaning can't depend on a shade.

### 3. Terminal app
See the next section. For each of the five screens, one picture at **80 × 24** characters and one at **120 × 40**. Also these states of
Session and Agent:
- no project in this folder yet (the first thing most people will see)
- the agent is working
- something waits for approval
- a check failed
- no colour, ASCII only (Session at 80 × 24)

Give each as a text file with the exact characters, plus a picture of it in colour. If it can't be typed in a
terminal, it can't be built.

### 4. README
- The order of the sections and a draft of the text, from the top to the end of the first example. Someone new should understand
  within 20 seconds what it is, who it is for and how to try it.
- Install in one line, one example with an agent, one from the shell. Today's README is a long manual, which moves to
  separate pages.
- A main image for light and dark mode, showing the Session screen. Until the app exists this is a drawing: **say so in the file name,**
  so that it can't be published as a screenshot by accident.
- GitHub removes CSS and scripts. `<picture>` with `prefers-color-scheme` works.
- Social image: PNG, 1280 × 640, under 1 MB, readable at the size of a thumbnail.

### 5. Install page (tapehand.sh)
- One HTML file that loads nothing from elsewhere: no fonts, no trackers, no scripts it needs to be readable.
- The install line for each system, with the visitor's own first; what the line does; how to build it from source; a link
  to the repository. That is all.
- Use `curl -fsSL https://tapehand.sh/install.sh | sh` as the text for macOS and Linux, and
  `irm https://tapehand.sh/install.ps1 | iex` for Windows. Neither exists yet.
- What the installer prints: about 10 lines, for when it works, and for when the system isn't supported.

### 6. One page of rules
`brand/README.md`: how to use the mark, the palette and the name, and what not to do. One page.

## The terminal app

`tapeh` without a command opens it, in the folder of a project. It is a **window onto what the agent is doing**, where you listen, check,
approve and undo. It isn't an audio editor: no dragging clips, no windows of plugins.

It works entirely by keyboard, with the mouse as an extra. It runs in Windows Terminal, macOS Terminal, VS Code's terminal, tmux,
and over SSH. Use characters most terminal fonts have (box drawing, blocks, braille), and no icon fonts.

**Every screen shows** which project is open, whether an agent is working, whether something waits for approval, and which keys do what.

| Screen | The question it answers | What is on it |
|---|---|---|
| **Session** | What is in this mix, and is it right? | Tracks on a timeline with waveforms, clips and loops, fades, cuts, and where the music ducks. Per track: name, kind, level, pan, mute, effects. Loudness and true peak against their targets. Problems, such as a missing file. |
| **Listen** | How does it sound? | Play, pause, move, repeat a part. Hear one track alone. Switch between before and after without losing the place. Level meters. |
| **Agent** | What did it do, and do I agree? | Changes as they come in, in plain words, with old and new value. What waits for approval and why: approve or reject. Undo. Results of the checks at the end. |
| **Plugins** | What do I have, and what does it do to the sound? | Installed plugins by maker, and those that couldn't be loaded, with the reason. Settings in their own units ("2.5 s"), and hearing the change. Which tracks use it. |
| **Setup** | Is everything connected? | Agents and whether they are connected. Whether they may use plugins. Whether there is an update. Health checks, each with what to do if it fails. |

**The one to get right is Session,** as most people will see it first, and it is the main image of the README. **Agent** is the one no
other audio tool has.

### Real data for your drawings
Please use this, not invented numbers. Both come from real runs with short test recordings.

**A podcast,** `interview.tapeh.json`, 14.0 s after the cut:

| Track | Kind | Level | Loudness | Peak (true) | |
|---|---|---|---|---|---|
| host | voice | 0.0 dB | −13.7 LUFS | −6.0 dBTP | |
| guest | voice | 0.0 dB | −14.7 LUFS | −6.9 dBTP | |
| music | music | 0.0 dB | −22.7 LUFS | −12.7 dBTP | ducks under host and guest |
| **mix** | | | **−16.0**, target −16 ±0.5 | **−7.9**, limit −1 | |

What the agent did, as tapehand could put it:
1. Cut 6.55–8.55 s: 2.0 s of a long pause. 0.5 s is left.
2. Music now ducks under host and guest.
3. Set the mix to −16 LUFS, with peaks no higher than −1 dBTP.
4. **Waiting for approval:** render the whole mix to `renders/final.wav`. Held because it is a full render.

Checks: loudness −16.00 LUFS, passed. True peak −7.91 dBTP, passed. No silence of 1.5 s or more, passed. Voices within 1.0 LU of
each other (3 allowed), passed. Music 6.3 dB down while someone speaks (at least 4), passed.

**A video,** `explainer.tapeh.json`, exactly 20.000 s, to match the picture:
- `vo`, voice, through the broadcast strip: `line1.wav` at 1.0–5.0 s, `line2.wav` at 8.5–13.5 s.
- `music`, at −6.0 dB, looped on the bar to the end of the picture, ducked under `vo`: 9.8 dB down while someone speaks.
- −14.0 LUFS (target −14), true peak −2.0 dBTP (limit −1).

**For a failed check:** "Loudness −18.2 LUFS, target −16 ±0.5: too quiet by 2.2 LU." (This one is made up.)

### Words you will meet
- **LUFS:** how loud something is to the ear, over its whole length. Closer to 0 is louder.
- **dBTP, true peak:** the highest point of the signal. Above 0 it distorts.
- **Ducking:** turning music down automatically while someone speaks.
- **Render:** computing the final file.

## How we work

1. **Directions.** Two or three that really differ. For each: the mark, the palette on dark and light, Session at 80 × 24, and
   three sentences on the idea. Say which one you would take, and why. **Then stop: the owner picks.**
2. **Everything else,** in the chosen direction.
3. **Check** against the list below, and one round of changes.

Work on a branch and open a pull request. Don't register names, publish pages or change the repository's settings.

**It is done when**
- the mark can be recognized at 16 pixels, in one colour, and in a terminal without colour
- `tokens.json` has every job above, with all six values, and the contrast has been measured, not judged by eye
- every screen can be typed in a terminal at its size, and makes sense without colour
- README, install page and drawings claim nothing outside "Works today" and "Decided", and show nothing undone as if it were a screenshot
- everything may be published under MIT, with sources listed

## Open points

- **The name is not cleared.** We found nobody else using it on the web, in package registries or on GitHub, but nobody has searched
  the trademark registers. Do that before paying for a logo.
- The name `tapehand` on GitHub is free and not registered yet.
