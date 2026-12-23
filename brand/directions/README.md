# Three directions for tapehand's look

Round 1 of [the design brief](../../docs/design/brief.md), second pass: the mark, the palette and the Session screen,
three times. Pick one; everything else follows in that direction, and the other two folders go.

**What the owner decided, 2026-12-22.** The first pass read "tape" as spike tape, splicing tape and a tape measure. The
tape is to be **magnetic tape, reel or cassette**, and the tagline a riff on "agentic audio mixing and editing with a hand
on the tape". This goes before the brief's advice to think of other things than the cassette. The first pass is in this
branch's history.

**These are drawings.** The terminal app isn't built, and tapehand can't play sound today.

| | Cassette | Ribbon | Reel |
|---|---|---|---|
| The tape is | in its shell, with a side A and a side B | loose, in an editor's hands | on a machine, running between two reels |
| The mark | a cassette with its write-protect tab broken out | a t laid from one strip of tape | a full reel, a nearly empty one, and the tape between them |
| Session starts with | side A as recorded, side B the mix | one strip of tape with numbered pencil marks | the tape between two reels, then a ruler of loudness |
| The hand is | your approval, the tab | the pencil marks, the agent's and yours | what stops the reels, only in words so far |
| Colours | turquoise, orange, dark blue, cream | iron oxide, grey-blue, orange | greys and one blue |
| Weakest point | everybody has seen a cassette | says "t" first and "tape" second | when small, the mark can pass for a whistle |

## I would take Cassette, with Ribbon's pencil marks in its Session

In the blind tests (AI viewers, see below) the cassette was named at once, large and small, and the name was read fastest
next to it. Its two sides are something the app needs anyway: before and after. Its tab stands for the other thing the app
is about: your approval. What it lacks is the hand, and Ribbon's Session has that: a numbered mark wherever the agent
touched the tape, and a line below that says why. The two fit together.

## Taglines

Three riffs on the owner's line. Each fits any direction.

1. **Hand your agent the tape.** With "Agentic audio mixing and editing" as the line below it.
2. **Your agent mixes and edits. You keep a hand on the tape.**
3. **Agentic audio mixing and editing, with a hand on the tape.**

I would take the first: it is short, it explains the name, and the line below it says what the tool is.

---

## 1. Cassette

A cassette has two sides and a tab. Side A is what was recorded and side B is the mix, and Session shows one above the
other, so that a piece that was cut out can still be seen on side A. Break out the tab of a cassette and nothing can be
recorded over it; here that is your approval, and a full render or a long cut waits until you give it.

![The mark of Cassette, on dark and light, at 16 pixels and in a terminal](cassette/mark.png)
![Drawing of the Session screen, Cassette, dark](cassette/drawing-session-dark.png)
![Drawing of the Session screen, Cassette, light](cassette/drawing-session-light.png)
![The palette of Cassette](cassette/palette.png)

Against it: it is the obvious picture, so the notch and the uneven reels have to make it ours. The tab needs a sentence
for anyone who never owned a cassette. The two sides help Session and Listen, and the other screens less.

[Without colour](cassette/drawing-session-nocolor.png) · [the exact characters](cassette/session.txt)

## 2. Ribbon

Before there were screens, an editor held the tape itself: marked it with a grease pencil, cut it, and joined it again.
tapehand shows your sound as such a strip of tape, and every place a hand has touched has a pencil mark, the agent's or
yours, with the reason below it. The mark is one more piece of that tape, laid by hand into the t of tapehand, with its
loose ends cut at the angle a splice is cut.

![The mark of Ribbon, on dark and light, at 16 pixels and in a terminal](ribbon/mark.png)
![Drawing of the Session screen, Ribbon, dark](ribbon/drawing-session-dark.png)
![Drawing of the Session screen, Ribbon, light](ribbon/drawing-session-light.png)
![The palette of Ribbon](ribbon/palette.png)

Against it: without the name, the mark is a striped t from a company of the 1970s, or a road. When small it can read as a
cross with a foot. In the word, the t is solid, because the striped one was read as a sign plus "ape hand".

[Without colour](ribbon/drawing-session-nocolor.png) · [the exact characters](ribbon/session.txt)

## 3. Reel

On a tape machine the tape runs from a full reel to an empty one, and an editor with a hand on the reel can stop it at any
point. tapehand works like that: the agent moves the tape, every change is written down, and what needs your approval waits
until you let go. The mark is a full reel and a small one with the tape between them, and the two a's in the name are the
same two reels.

![The mark of Reel, on dark and light, at 16 pixels and in a terminal](reel/mark.png)
![Drawing of the Session screen, Reel, dark](reel/drawing-session-dark.png)
![Drawing of the Session screen, Reel, light](reel/drawing-session-light.png)
![The palette of Reel](reel/palette.png)

Against it: at 16 pixels the mark looks like a whistle. The first a is a dark spot in the word, and next to the mark it
tells the same joke twice. It could also be a roll of sticky tape.

[Without colour](reel/drawing-session-nocolor.png) · [the exact characters](reel/session.txt)

---

## Measured

| | Cassette | Ribbon | Reel |
|---|---|---|---|
| Lowest contrast of 24 colours on black, `#1e1e1e`, white and `#fdf6e3` (at least 4.5) | 4.80 | 4.54 | 4.67 |
| Session is 24 lines of 80 characters | yes | yes | yes |
| Closest two tracks without red or green | 15 | 15 | 15 |
| Closest two of fine, close, over | 15 | 19 | 17 |
| Closest two of passed, warning, failed | 15 | 19 | 17 |
| Characters missing from Cascadia Mono | none | none | none |
| Characters missing from DejaVu Sans Mono | none | none | braille (the waveforms) |
| Characters missing from Consolas | `▁▂▃▅▆▇▖▗▘▙▛▜▝▟` | `▁▂▃▅▆▇▜` | braille (the waveforms), `▖▗▘▙▛▜▝▟` |

Every colour also has a word or a character. The number behind each colour in the palette pictures is its contrast. The
rows "without red or green" are distances in CIE Lab, the worst case of simulated protanopia and deuteranopia on dark and
on light. Where a font lacks a character, the terminal draws it itself or takes it from another font. We haven't tried the
screens in real terminals yet; that belongs in round 2, together with the values for 256 and 16 colours.

**The marks were tested blind,** on AI viewers, not on people: a fresh agent saw the shapes without names or explanation
and said what they look like. That ruled out a finger on a reel (a letter d, a bomb), a hand of four fingers (a "Like"), reels
with round holes (a skull) and a cassette with two bare holes (a face). Two things changed after
the last test and haven't been tested again: the cassette's version for terminals, and the t in Ribbon's word.

## What is drawn, and what is real

- All figures and the four steps of the agent are the brief's. 16.0 s for side A is 14.0 s plus the 2.0 s cut.
- The waveforms, and who speaks when, are drawn: the recording wasn't available. All three directions use the same ones.
- The brief gives no pan, mute or effects for this project, so the screens show centre, not muted, none.

## Files and sources

Each folder has `mark.svg`, `mark-16.svg`, `lockup.svg`, the mark as text, `palette.json`, and the screen as `session.txt`
with its colours in `session.ink`. After a change, `python brand/tools/draw.py brand/directions/cassette` checks and
redraws; what it needs is at the top of that file.

- Marks, screens and palettes are our own work.
- Wordmarks are outlines of [Archivo](https://github.com/google/fonts/tree/main/ofl/archivo) (Cassette),
  [Schibsted Grotesk](https://github.com/google/fonts/tree/main/ofl/schibstedgrotesk) (Ribbon, except the t) and
  [Hanken Grotesk](https://github.com/google/fonts/tree/main/ofl/hankengrotesk) (Reel, except the a's), all under the SIL
  Open Font License 1.1.
- Text in the pictures is [Cascadia Mono](https://github.com/google/fonts/tree/main/ofl/cascadiamono), SIL Open Font
  License 1.1. No font file is in the repository.
- Colour-blindness simulation: Machado, Oliveira and Fernandes, 2009.
- Looked at, to stay clear of them: [TapeHead](https://www.masseyplugins.com/) (gold panel, dark badge, red dot between the
  words) and [EffeTune Mixwright](https://github.com/Frieve-A/effetune-mixwright) (rainbow spectrum, italic serif).
