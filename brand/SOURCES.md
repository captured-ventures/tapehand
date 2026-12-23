# Where things come from

Everything here was made for tapehand and is under the repository's [MIT licence](../LICENSE), except what is listed first.

## Borrowed
- **Archivo**, SIL Open Font License 1.1, [github.com/google/fonts](https://github.com/google/fonts/tree/main/ofl/archivo): the letters of the
  name and of the social image, as outlines, and the text of the page for tapehand.sh.
- **Martian Mono**, SIL Open Font License 1.1, [github.com/google/fonts](https://github.com/google/fonts/tree/main/ofl/martianmono): the
  commands on that page.
- **Cascadia Mono**, SIL Open Font License 1.1, [github.com/google/fonts](https://github.com/google/fonts/tree/main/ofl/cascadiamono): the
  text in the drawings, as pictures.
- **Colour blindness** in `tools/draw.py`: the matrices of Machado, Oliveira and Fernandes, *A Physiologically-based Model for Simulation of Color
  Vision Deficiency*, 2009.
- **Contrast** in `tools/draw.py`: the formula of WCAG 2.

The font files aren't in the repository, except that `install/index.html` has the letters it needs from Archivo and Martian Mono inside it,
with their copyright and licence notes. Names of plugins, of Claude Code and of systems are used only to name them. No logos of others.

## Numbers in the screens
- **From the brief:** both projects, the agent's four steps, the five checks, the failed check ("−18.2 LUFS", which the brief made up).
- **By arithmetic:** 16.0 s before the cut and 2.5 s of pause (14.0 + 2.0, 0.5 + 2.0). −10.1 dBTP in the failed state (−7.9 − 2.2). On Listen,
  7.5 s on side B is 9.5 s on side A. 205 plugins is 1 + 199 + 3 + 1 + 1.
- **From the manual and the spec:** what waits for approval and from which length, `--plugins`, `--allow-paths`, Claude Code 2.1.354, the names
  and settings of plugins, why a 32-bit one can't be loaded, and that a missing file is a problem that stops the render.
- **From the plugins' own source**, read on 2026-12-22: their makers. CHOWTapeModel says "chowdsp", Surge XT "Surge Synth Team", LSP "LSP" (its
  VST3 adds " VST3"), Dragonfly Hall Reverb "Michael Willis and Rob vd Berg", the other three "Michael Willis".

## Made up, so replace it when the app is built
- The waveforms, who speaks when, and the meters on Listen: drawn by `tools/screens/wave.py` to agree with the numbers above, not recorded.
- Pan centre, not muted, no effects, and 0.0 dB for `vo`: the defaults, because the brief gives none.
- `OldReverb.vst3`, and trying a plugin before keeping it. That "Compressor Stereo" is one of LSP's. The words that explain a setting.
- The names host.wav, guest.wav and music.wav on Session, that music.wav is missing in one drawing, and the fade at the end of the video's music.
- The part that repeats on Listen, 6.0–9.0 s. All health checks on Setup and what to do about each.
- The 256-colour values on a light background are close to each other for someone who can't see red or green (fine and close, passed and
  warning, voice and effects), and voice and warning share one. The signs tell them apart.
- The number 4 of the request: it follows the agent's three steps. tapehand itself calls it `p1` (`tapeh requests`).
- All keys. `x` stops the agent, `v` looks for an update, `s` switches to ASCII, and the two reels `(/)────(\)` turn while it works.

## What the drawn app needs that tapehand doesn't have
- Playing sound, and the app itself.
- Except for cuts, the history doesn't say who made a change or why, and undoing one deletes it. The columns "who" and "undone" need both.
- The five checks outside `tapeh auto`, seeing whether an agent is working, and stopping it.
- The checks on Setup, looking for an update, and a switch to ASCII.

## Looked at, to stay clear of
- **TapeHead**, an effect plugin by Massey (masseyplugins.com): a gold panel with a dark badge and a red dot.
- **EffeTune Mixwright** (github.com/Frieve-A/effetune-mixwright): a rainbow spectrum and an italic serif.

Nobody has searched the trademark registers for the name yet.

## The levels in the README
From a test recording made in code, with the commands printed there, on 2026-12-22, and again with v0.1.0 on 2026-12-23: the same. They differ
from those in the drawing, and the README says so. The loop in the video example, 2.286 s to 11.429 s, is what `detect loop` suggests for the
music of the same recording.

## The mix on the page
The podcast of the eval task `podcast_music_bed`: 16 s, made in code, so nobody's voice. `tools/page.py` runs the four steps on it with `tapeh`
and prints what `tapeh analyze` says after each. These are the brief's numbers too. The waveforms show the loudest point and the average of
every 40 ms.
