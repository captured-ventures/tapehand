# How tapehand looks

A cassette has two sides and a tab. **Side A** is what was recorded, **side B** is the mix, and what was cut can still be seen on side A.
Break out the tab and nothing can be recorded over it: here that is **your approval**. What the agent did carries a numbered pencil mark.

**Hand your agent the tape.** Below it: *Agentic audio mixing and editing*

| What | Where |
|---|---|
| Mark, name, both together, favicons, the mark for a terminal | [mark/](mark), all on one [sheet](mark/sheet.png) |
| Colours, as a file programs read | [tokens.json](tokens.json), to look at: [palette.png](palette.png) |
| The planned terminal app: exact characters (`.txt`), their colours (`.ink`, by [ink.json](screens/ink.json)), drawings | [screens/](screens): the five screens at 80×24 and 120×40, Session and Agent also while working, waiting, after a failed check and without a project, Session also with a missing file, for a video and in ASCII without colour |
| The pictures in the README, and the social image | [readme/](readme) |
| The page for tapehand.sh, and what the installer prints | [install/](install) |
| What is borrowed, derived or made up | [SOURCES.md](SOURCES.md) |

## The name
- **tapehand**, one word, always lower case, also at the start of a sentence. The command is `tapeh`, always as code.
- Say what happened and by how much: "Cut 2.0 s of the long pause and left 0.5 s." Don't cheer, and say what couldn't be done.

## The mark
- A cassette: one pack full and one nearly empty, the tape between them, the opening for the tape head below, and top left the gap of the
  broken-out tab. Keep the tape and the opening at every size: without them people see a camera.
- One colour: cream `#f7ecd2` on dark, near-black `#2a2722` on light (`-on-dark.svg`, `-on-light.svg`), or the colour of the text around it.
  Only `favicon-32.png` is `#00868f`, because it can't know the browser's background.
- Below 24 pixels use `mark-16.svg`. Leave the width of the tab's gap free on every side, or more.
- Don't turn, stretch, outline or animate it, don't fill the gap, don't make the packs the same size (it turns into a face), and don't put it
  on a picture. Don't set the name in another font: use the files.

## The colours
- Named after the job, never after the hue. Turquoise is what the agent did, and what is in focus. Orange is voice, blue is music, cream waits
  for you. Need a colour for something new? Find its job in `tokens.json` first.
- **Colour is never the only sign.** Print the `sign` of the job too, or its `ascii`. With `NO_COLOR` every screen has to say the same.
- Ordinary text and the background stay the terminal's own. In 16 colours the user's theme decides, so never rely on a shade.

## The signs
- `┃1` a step that was done, by the agent (in the app) or the installer. The same number everywhere, on the timeline and in every list.
- `│2 you` a change of yours. `▙▟ 4` waits for you. `undone` was taken back. `╱╱╱` was cut. `└ducked┘` is turned down. `├──┤` is a clip.
- Every screen: project, agent, what waits on the top two lines, the keys on the last. `▶` and `⏸` turn into emoji: use words.
- These keys mean the same on every screen: `a` requests, `u` takes back the newest change and says which (`undo ┃3`), `x` stops the agent,
  `esc` goes back or decides later. What the others do is on the last line of each screen.
- At 80×24 the lower edge of the card says what holds for all tracks ("pan centre, not muted"). A track that differs says so in its notes.
- Consolas has no `▁▂▃▅▆▇` and no `▙▟`. Where they don't show, print the ASCII signs: `s` on Setup switches.
- In PowerShell, print `claude mcp add tapeh "--" tapeh mcp ...` with the quotes: a bare `--` can get lost there.

## The web page
- [install/index.html](install/index.html) is one file and loads nothing. Fonts: **Archivo**, wide for headings (`font-stretch` 118 to 125%), and
  **Martian Mono** for what is typed or printed. Both are inside the file, only with the letters listed in `tools/page.py`.
- The top is `#3fcfcf`, the agent's colour, with `#171512`. Below it: ground `#171512` with text `#f1e9d9`, or `#fdf6e3` with `#2a2722`.
- The tape is brown (`#30241d`) and has the three tracks on it. Its waveforms and numbers are measured, not drawn: `tools/page.py` makes them.
  A cut goes slanted through the tape, and a turquoise line joins the ends.
- Colour has the same jobs as everywhere, and text a contrast of at least 4.5:1. Everything can be read without scripts, and nothing moves for
  people who asked their system for less motion.
- The manual at tapehand.sh/docs/ takes its fonts and colours from that page (`site/manual.py`, `site/manual.css`): turquoise on top with the
  edge of a tape below it, then only text, code and tables. No scripts.

## Until it exists
- Pictures of the app are drawings: `drawing-` in the file name, and the words "drawing of the planned app" next to them. tapehand can't play
  sound today. No robots, sparkles, glowing waveforms, "AI mastering" or comparisons, ever.

## Changing something
Screens are made by `tools/screens/*.py`, the mark by `tools/marks.py`, the README's pictures by `readme/pictures.py`. Then run
`python brand/tools/draw.py`: it measures every contrast (4.5:1 on black, `#1e1e1e`, white and `#fdf6e3`), checks every screen's size,
characters and frame, and draws the pictures again.
