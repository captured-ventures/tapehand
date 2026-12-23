# Three directions for tapehand's look

Round 1 of [the design brief](../../docs/design/brief.md): the mark, the palette and the Session screen, three times.
Pick one; everything else follows in that direction, and the other two folders go.

**These are drawings.** The terminal app isn't built, and tapehand can't play sound today.

| | Spike | Splice | Rule |
|---|---|---|---|
| The tape is | the strips that mark places on a stage floor | the strip that is cut and joined | the tape measure |
| Session starts with | the timeline, with a numbered mark at every change | the source above, the mix below | a ruler of loudness with the target on it |
| Colours | several clear ones, glow yellow-green as accent | muted, oxide orange as accent | greys, one blue; red only when something is wrong |
| Tagline (each fits any direction) | Every change leaves a mark you can check. | Cuts, mixes and measures your audio. Every change can be undone. | Your agent mixes. tapehand measures. |
| Weakest point | a T is a common shape for a logo | the mark needs explaining, and a project without cuts has little to show | the mark needs explaining, and the timeline comes second |

## I would take Spike

It is the one idea that needs both halves of the name: tape, laid by a stagehand. It also solves the hardest part of the
app. What the agent did and where it did it become one thing: mark 1 on the timeline is line 1 in the list, and what waits
for you is a mark of its own, white on dark and black on light. The same marks can carry the Agent screen, and `┳` is in
all three terminal fonts we checked.

What could move into it from the others: Splice's source strip, for comparing before and after a cut in Listen.

---

## 1. Spike

Before a show, stagehands lay short strips of coloured tape on the floor, called spike marks, so that everything lands in
the right place in the dark. tapehand does the same with sound: every cut, level and target gets a numbered mark at the
place it belongs, and the list below says why it is there. The mark is the simplest spike of all, two strips laid as a T,
which also happens to be our first letter.

![The mark of Spike, on dark and light, at 16 pixels and in a terminal](spike/mark.png)
![Drawing of the Session screen, Spike, dark](spike/drawing-session-dark.png)
![Drawing of the Session screen, Spike, light](spike/drawing-session-light.png)
![The palette of Spike](spike/palette.png)

Against it: at 16 pixels the toothed ends are only a slight roughness. On light backgrounds the glow colour turns into a
plain dark olive. A project with dozens of changes needs marks that group.

[Without colour](spike/drawing-session-nocolor.png) · [the exact characters](spike/session.txt)

## 2. Splice

A splicing block holds the tape while a razor cuts it at 45 degrees, so that the two ends meet and nobody hears the join.
tapehand's cuts are like that: each one is exact and listed, and it can be undone because the recording itself is never
changed. So the mark is a piece lifted out above a closed join, and Session shows what went in above what comes out.

![The mark of Splice, on dark and light, at 16 pixels and in a terminal](splice/mark.png)
![Drawing of the Session screen, Splice, dark](splice/drawing-session-dark.png)
![Drawing of the Session screen, Splice, light](splice/drawing-session-light.png)
![The palette of Splice](splice/palette.png)

Against it: at a glance the mark can pass for an abstract S or Z. The idea is about cutting, and says little about ducking
or loudness. The tape bands have three heights, so they show less of the sound than the other two.

[Without colour](splice/drawing-session-nocolor.png) · [the exact characters](splice/session.txt)

## 3. Rule

A stagehand carries two kinds of tape, and this is the one that measures. An agent can say that a mix is right; tapehand
holds a ruler to it and shows where it lands, next to the target it had to meet. The mark is a piece of that tape with the
target line running through it, and on the screen everything lies on a scale like it, with red only for what is over its
limit or has failed.

![The mark of Rule, on dark and light, at 16 pixels and in a terminal](rule/mark.png)
![Drawing of the Session screen, Rule, dark](rule/drawing-session-dark.png)
![Drawing of the Session screen, Rule, light](rule/drawing-session-light.png)
![The palette of Rule](rule/palette.png)

Against it: large, the mark can look like a castle wall. "Close" and "warning" are only a stronger grey, so the word does
the work. Two scales on one screen take longer to read than one timeline.

[Without colour](rule/drawing-session-nocolor.png) · [the exact characters](rule/session.txt)

---

## Measured

| | Spike | Splice | Rule |
|---|---|---|---|
| Lowest contrast of 24 colours on black, `#1e1e1e`, white and `#fdf6e3` (at least 4.5) | 4.83 | 4.73 | 4.67 |
| Session is 24 lines of 80 characters | yes | yes | yes |
| Characters missing from Cascadia Mono | none | none | none |
| Missing from DejaVu Sans Mono | none | none | braille (the waveforms) |
| Missing from Consolas | the low blocks `▁▂▃▅▆▇` (the waveforms), `▙▜` | `▁▔▙▛▜▟` | braille (the waveforms) |
| Closest two tracks without red or green | 17 | 18 | 15 |
| Closest two of fine, close, over | 18 | 16 | 14 |
| Closest two of passed, warning, failed | 18 | 16 | 14 |

Where a font lacks a character, the terminal draws it itself or takes it from another font. We haven't tried the screens in
real terminals yet; that belongs in round 2. The last three rows are distances in CIE Lab, the worst case of simulated protanopia and deuteranopia on dark and on light.
Every colour also has a word or a character. The number behind each colour in the palette pictures is its contrast.
The values for 256 and 16 colours come with `tokens.json` in round 2; on light backgrounds the 256-colour version will
shift some hues visibly, in all three directions.

## What is drawn, and what is real

- All figures and the four steps of the agent are the brief's. 16.0 s for the source is 14.0 s plus the 2.0 s cut.
- The waveforms, and who speaks when, are drawn: the recording wasn't available. All three directions use the same ones.
- The brief gives no pan, mute or effects for this project, so the screens show centre, not muted, none.

## Files and sources

Each folder has `mark.svg`, `mark-16.svg`, `lockup.svg`, the mark as text, `palette.json`, and the screen as `session.txt`
with its colours in `session.ink`. After a change, `python brand/tools/draw.py brand/directions/spike` checks and redraws;
what it needs is at the top of that file.

- Marks, screens and palettes are our own work.
- Wordmarks are outlines of [Archivo](https://github.com/google/fonts/tree/main/ofl/archivo) (Spike, Splice) and
  [Geist Mono](https://github.com/google/fonts/tree/main/ofl/geistmono) (Rule), both under the SIL Open Font License 1.1.
- Text in the pictures is [Cascadia Mono](https://github.com/google/fonts/tree/main/ofl/cascadiamono), SIL Open Font
  License 1.1. No font file is in the repository.
- Colour-blindness simulation: Machado, Oliveira and Fernandes, 2009.
- Looked at, to stay clear of them: [TapeHead](https://www.masseyplugins.com/) (gold panel, dark badge, red dot between the
  words) and [EffeTune Mixwright](https://github.com/Frieve-A/effetune-mixwright) (rainbow spectrum, italic serif).
