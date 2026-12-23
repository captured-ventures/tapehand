"""The Session screens: the podcast at both sizes, in every state, in ASCII, and the video. Run it to write them all."""
import wave
from base import Canvas, EIGHTHS

KEYS = (("←→", "move"), ("↑↓", "track"), ("enter", "details"), ("a", "requests"), ("u", "undo ┃3"))      # undo takes back the newest change, so it says which
CUT = wave.CUT
WAITS = "Render the whole mix to renders/final.wav."
TRACKS = (("host", "voice", "V", "−13.7 LUFS", " −6.0 dBTP"), ("guest", "voice", "V", "−14.7 LUFS", " −6.9 dBTP"), ("music", "music", "M", "−22.7 LUFS", "−12.7 dBTP"))


def recorded(n, missing=""):
    """Side A: the loudest of the three tracks, over the 16.0 s as recorded."""
    return [max(v) for v in zip(*(wave.peaks(t, 0, 16, n, ducked=False, mix_time=False) for t in ("host", "guest", "music") if t != missing))]


def legend(c, marks):
    """Whose the numbered marks are: the first thing a newcomer has to know."""
    col = 2
    for n in marks:
        col = c.put(3, col, f"┃{n}", "A") + 1
    c.put(3, col, "done by the agent", "q")


def ducked(c, row, x, n, word="ducked"):
    """A bracket under each stretch where the drawn music is down."""
    low, start = [p < .15 for p in wave.peaks("music", 0, 14, n)] + [False], None
    for i, v in enumerate(low):
        if v and start is None:
            start = i
        if not v and start is not None:
            w = i - start
            if c.ascii:
                c.put(row, x + start, "\\" + word.center(w - 2, "_") + "/", "d")
            else:
                c.put(row, x + start, "└" + word.center(w - 2, "─") + "┘", "d")
            start = None


def sides(c, x, scale, tall=1, marks=(1, 2), top=4, clips=False, missing=""):
    """Side A above side B, both at scale columns a second. clips: a line above each track that names its file. Returns the row below."""
    at = lambda s: x + int(s * scale + 1e-9)
    c0, c1 = at(CUT[0]), at(CUT[1])
    r = top + tall - 1
    c.parts(top, 2, ("Side A", "*"), " ", ("16.0 s", "*"))
    values = recorded(16 * scale, missing)
    if tall == 1:
        for i, v in enumerate(values):
            c.put(r, x + i, EIGHTHS[max(1, min(8, round(v / .52 * 8 + .5)))], "o")
    else:
        c.lane(r, x, values, "o", tall, .52)
    for row in range(top, r + 1):
        c.put(row, c0, "╱" * (c1 - c0), "c")
    c.put(r + 1, 2, "as recorded", "q")
    if 1 in marks:
        c.parts(r + 1, c0, ("┃1", "A"), " ", ("cut 6.55–8.55 s: 2.0 s out", "c"))
    r += 1 if tall == 1 else 2
    c.parts(r + 1, 2, ("Side B", "*"), " ", ("14.0 s", "*"))
    c.put(r + 2, 2, "the mix", "q")
    c.put(r + 2, x, "".join("┬" if i % scale == 0 else "─" for i in range(14 * scale)), "l")
    for s in range(1 if scale > 4 else 2, 15, 1 if scale > 4 else 2):
        c.put(r + 1, at(s) - (1 if s == 14 else 0), str(s), "q")
    c.parts(r + 1, x, ("▼", "p"), ("0 s", "q"))
    ruler, r = r + 1, r + 2
    for name, ink, rows in (("host", "v", tall + 1), ("guest", "v", tall + 1), ("music", "m", tall)):
        c.put(r + 1, 2, name, ink.upper())
        if name == "host":
            c.put(r + 1, 1, "►", "j")
        if clips:
            r += 1
            c.put(r, x, "├" + f"{name}.wav ".ljust(14 * scale - 2, "─") + "┤", ink)
        r += rows
        if name == missing:
            c.put(r, x, f"{name}.wav not found", "x")
        else:
            c.lane(r, x, wave.peaks(name, 0, 14, 14 * scale), ink, rows, .52 * rows / (tall + 1))      # the same scale on every track
    if 1 in marks:                                      # the join, through everything on side B
        for row in range(ruler, r + 1):
            c.put(row, c0, "╂" if row == ruler + 1 else "┃", "a")
    if 2 in marks:
        c.parts(r + 1, 2, ("┃2", "A"), " ", ("6.3 dB down", "d"))
        ducked(c, r + 1, x, 14 * scale)
    return r + 2


def card(c, top, mix=("−16.0 LUFS", " −7.9 dBTP"), notes=None, verdict=("both fine", "G"), missing=""):
    """The card that lies in the cassette's box: one line per track, then the mix and its targets."""
    notes = notes or {}
    c.box(top, 2, top + 6, 79)
    col = dict(track=4, kind=12, level=20, loud=30, peak=44, notes=57)
    for k, s in (("track", "track"), ("kind", "kind"), ("level", "level"), ("loud", "loudness"), ("peak", "true peak"), ("notes", "notes")):
        c.put(top, col[k] - 1, f" {s} ", "q")
    for r, (name, kind, ink, loud, peak) in enumerate(TRACKS, top + 1):
        c.put(r, col["track"], name, ink)
        c.put(r, col["kind"], kind)
        c.put(r, col["level"], "0.0 dB")
        if name == missing:
            c.put(r, col["loud"], "file missing", "X")
        else:
            c.put(r, col["loud"], loud)
            c.put(r, col["peak"], peak)
        c.parts(r, col["notes"], *notes.get(name, ()))
    c.put(top + 4, col["track"], "mix", "*")
    c.put(top + 4, col["loud"], mix[0], "*")
    c.put(top + 4, col["peak"], mix[1], "*")
    c.parts(top + 4, col["notes"], *notes.get("mix", ()))
    c.put(top + 5, col["track"], "target", "q")
    c.put(top + 5, col["loud"], "−16 ±0.5", "t")
    c.right(top + 5, "limit −1 dBTP", "t", end=54)
    c.put(top + 5, col["notes"], *verdict)
    c.put(top + 6, 4, " all tracks: pan centre, not muted, no effects ", "q")


def small(state="", ascii_only=False):
    c = Canvas(80, 24, ascii_only)
    marks = {"working": (1, 2), "failed": (1, 2)}.get(state, (1, 2, 3))
    missing = "music" if state == "problem" else ""
    notes = {"music": (("┃2", "A"), " ducks under voices"), "mix": (("┃3", "A"), " set to −16 LUFS") if 3 in marks else ()}
    if state == "working":
        c.frame("Session", (*KEYS[:2], KEYS[3], ("x", "stop the agent")), agent="Claude Code is working", agent_ink="A", waiting=0)
        notes["mix"] = (("┃3", "A"), " being set now")
        mix, verdict = ("measuring", "measuring"), ("not checked yet", "q")
    elif state == "failed":
        c.frame("Session", (*KEYS[:4], ("u", "undo ┃2")), waiting=0)
        mix, verdict = ("−18.2 LUFS", "−10.1 dBTP"), ("loudness failed", "X")
    elif state == "problem":                            # the render that waited is gone: it couldn't be made without the file
        c.frame("Session", KEYS, waiting=0)
        mix, verdict = ("not measured", "not measured"), ("can't be checked", "q")
    else:
        c.frame("Session", KEYS)
        mix, verdict = ("−16.0 LUFS", " −7.9 dBTP"), ("both fine", "G")
    legend(c, marks)
    if state == "failed":
        c.right(3, " 1 check failed ", "3")
    elif state == "problem":
        c.right(3, " 1 problem ", "3")
    elif state == "working":
        c.right(3, "No problems so far", "q")
    else:
        c.right(3, "No problems", "G")
    below = sides(c, 16, 4, marks=(1,) if missing else marks, missing=missing)
    if state == "waiting":
        c.box(below + 1, 2, 23, 79, ink="w")
        c.put(below + 1, 4, " ▙▟ 4 waits for you ", "W")
        c.put(below + 2, 5, WAITS, "*")
        c.put(below + 3, 5, "Held because it is a full render. Nothing is written until you approve.")
        for r, what, value, target in ((5, "loudness ", "−16.0 LUFS", "target −16 ±0.5"), (6, "true peak", " −7.9 dBTP", "limit −1 dBTP")):
            c.parts(below + r, 5, (what, "q"), "  ", (value, "*"), "  ", (target.ljust(15), "t"), "  ", ("fine", "G"))
        c.parts(22, 5, ("y", "H"), " approve   ", ("n", "H"), " reject   ", ("l", "H"), " listen first   ", ("esc", "H"), " decide later")
    else:
        card(c, below + 1, mix, notes, verdict, missing)
        if state == "working":
            c.parts(23, 2, ("┃3 now", "A"), "  Setting the mix to −16 LUFS, with peaks no higher than −1 dBTP.")
        elif state == "failed":
            c.parts(22, 2, ("failed", "X"), "  Loudness −18.2 LUFS, target −16 ±0.5: too quiet by 2.2 LU.")
            c.parts(23, 2, ("next", "*"), "    Tell Claude Code: bring the mix to −16 LUFS.")
        elif state == "problem":
            c.parts(22, 2, ("problem", "X"), "  music.wav isn't there, so the mix can't be rendered.")
            c.parts(23, 2, ("next", "*"), "     Put it back, or tell Claude Code which file to use instead.")
        else:
            c.parts(23, 2, ("▙▟ 4 waits for you", "W"), "  ", (WAITS, "*"), "  ", ("a", "H"), (" to decide", "q"))
    return c.save("session" + (f"-{state}" if state else "") + ("-ascii" if ascii_only else ""))


def large():
    c = Canvas(120, 40)
    c.frame("Session", (*KEYS[:3], ("space", "listen"), *KEYS[3:]))
    legend(c, (1, 2, 3))
    c.right(3, "No problems", "G")
    r = sides(c, 16, 6, tall=2, clips=True) + 1
    # the card, with a column for everything there is to know about a track
    c.box(r, 2, r + 6, 119)
    col = dict(track=4, kind=12, level=20, pan=29, mute=38, effects=45, loudness=55, peak=69, notes=84)
    for k, x in col.items():
        c.put(r, x - 1, f" {'true peak' if k == 'peak' else k} ", "q")
    for i, (name, kind, ink, loud, peak) in enumerate(TRACKS, r + 1):
        c.put(i, col["track"], name, ink)
        for k, s in (("kind", kind), ("level", "0.0 dB"), ("pan", "centre"), ("mute", "no"), ("effects", "none"), ("loudness", loud), ("peak", peak)):
            c.put(i, col[k], s)
    c.parts(r + 3, col["notes"], ("┃2", "A"), " ducks under host and guest")
    c.put(r + 4, col["track"], "mix", "*")
    c.put(r + 4, col["loudness"], "−16.0 LUFS", "*")
    c.put(r + 4, col["peak"], " −7.9 dBTP", "*")
    c.parts(r + 4, col["notes"], ("┃3", "A"), " set to −16 LUFS")
    c.put(r + 5, col["track"], "target", "q")
    c.put(r + 5, col["loudness"], "−16 ±0.5", "t")
    c.right(r + 5, "limit −1 dBTP", "t", end=78)
    c.put(r + 5, col["notes"], "both fine", "G")
    r += 8
    # meters: one column is 1 LU or 1 dB, from -60 to 0
    for i, (what, value, filled, mark, target) in enumerate((("loudness", "−16.0 LUFS", 44, 44, "target −16 ±0.5"), ("true peak", " −7.9 dBTP", 52, 59, "limit −1 dBTP"))):
        c.parts(r + i, 4, (what.ljust(10), "q"), (value, "*"))
        c.bar(r + i, 26, 60, filled, mark)
        c.parts(r + i, 88, (target.ljust(17), "t"), ("fine", "G"))
    r += 3
    for i, (n, what) in enumerate((("1", "Cut 6.55–8.55 s: 2.0 s of a long pause. 0.5 s is left."), ("2", "Music now ducks under host and guest, 6.3 dB down while someone speaks."),
                                   ("3", "Set the mix to −16 LUFS, with peaks no higher than −1 dBTP.")), r):
        c.parts(i, 2, ("┃" + n, "A"), "   ", ("agent".ljust(15), "a"), what)
    r += 3
    c.parts(r, 2, ("▙▟ 4", "W"), " ", ("waits for you".ljust(15), "W"), (WAITS, "*"), " Held because it is a full render.  ", ("a", "H"), (" to decide", "q"))
    c.parts(r + 2, 2, ("signs  ", "q"), ("╱╱╱ cut", "c"), "  ", ("╱ ╲ fade", "f"), "  ", ("└──┘ ducked", "d"), "  ", ("├──┤ clip", "o"), "  ", ("[  ] selected", "s"), "  ", ("▼ here", "p"), "  ", ("┃ agent", "a"), "  ", ("│ you", "y"), "  ",
            ("▙▟ waits", "w"))
    return c.save("session")


def no_project():
    c = Canvas()
    c.frame("Session", (("n", "new project here"), ("o", "open another folder"), ("5", "setup")), project="no project in this folder", length="", agent="no agent connected", waiting=0)
    c.put(5, 4, "There is no project in this folder yet.", "*")
    c.put(6, 4, "A project is one small file. It lists your recordings and keeps the")
    c.put(7, 4, "cuts and settings: in that file, not in your recordings.")
    c.put(10, 4, "Let your agent start one", "H")
    c.put(11, 4, "Connect Claude Code, once. In another terminal, in this folder:")
    c.put(12, 6, "claude mcp add tapeh -- tapeh mcp show.tapeh.json --auto-mode", "*")
    c.put(13, 4, "Then tell it what you have and what you want to hear.")
    c.put(16, 4, "Or start one yourself, in another terminal", "H")
    c.put(17, 6, "tapeh init show.tapeh.json", "*")
    c.put(18, 6, "tapeh add-track show.tapeh.json host.wav --role voice", "*")
    c.put(21, 4, "The project opens here as soon as the file exists.", "q")
    return c.save("session-no-project")


def video():
    c = Canvas()
    c.frame("Session", (*KEYS[:4], ("u", "undo")), project="explainer.tapeh.json", length="20.000 s", waiting=0)
    c.put(3, 2, "exactly as long as the picture", "q")
    c.right(3, "No problems", "G")
    x, scale = 16, 3
    at = lambda s: x + int(s * scale + 1e-9)
    c.parts(5, 2, ("Side A", "*"))
    c.put(5, x, "nothing was cut", "q")
    c.parts(7, 2, ("Side B", "*"))
    c.put(8, 2, "the mix", "q")
    c.put(8, x, "".join("┬" if i % scale == 0 else "─" for i in range(20 * scale)), "l")
    for s in range(2, 21, 2):
        c.put(7, at(s) - (2 if s == 20 else 0), str(s), "q")
    c.parts(7, x, ("▼", "p"), ("0 s", "q"))
    lines = ((1.0, 5.0, "line1.wav"), (8.5, 13.5, "line2.wav"))
    speaks = lambda t: any(a <= t < b for a, b, _ in lines)
    vo = lambda t: next((wave.words(t, a, b, .45, 4) for a, b, _ in lines if a <= t < b), 0)
    c.put(9, 1, "►", "j")
    c.put(9, 2, "vo", "V")
    for a, b, name in lines:
        c.put(9, at(a), "├" + (name + " ").ljust(at(b) - at(a) - 2, "─") + "┤", "v")
    c.lane(11, x, wave.columns(vo, 0, 20, 60), "v", 2, .47)
    c.put(12, 2, "music", "M")
    c.put(12, x, "├" + "looped on the bar, to the end of the picture ".ljust(49, "─") + " fade ╲╲╲┤", "m")
    c.put(12, x + 51, "fade ╲╲╲", "f")
    c.lane(13, x, wave.columns(lambda t: wave.bed(t, .26) * (10 ** (-9.8 / 20) if speaks(t) else 1) * min(1, 20 - t), 0, 20, 60), "m", 1, .28)
    c.put(14, 2, "9.8 dB down", "d")
    for a, b, _ in lines:
        c.put(14, at(a), "└" + "ducked".center(at(b) - at(a) - 2, "─") + "┘", "d")
    c.box(16, 2, 21, 79)
    for col, s in ((4, "track"), (12, "kind"), (20, "level"), (30, "effects"), (46, "notes")):
        c.put(16, col - 1, f" {s} ", "q")
    for r, (name, kind, ink, level, fx, note) in enumerate((("vo", "voice", "V", " 0.0 dB", "broadcast", "2 clips"), ("music", "music", "M", "−6.0 dB", "none", "loops, ducks under vo")), 17):
        c.put(r, 4, name, ink)
        c.put(r, 12, kind)
        c.put(r, 20, level)
        c.put(r, 30, fx)
        c.put(r, 46, note)
    c.parts(19, 4, ("mix", "*"))
    c.parts(19, 30, ("loudness   ", "q"), ("−14.0 LUFS", "*"), "   ", ("target −14", "t"), "      ", ("fine", "G"))
    c.parts(20, 30, ("true peak  ", "q"), (" −2.0 dBTP", "*"), "   ", ("limit −1 dBTP", "t"), "   ", ("fine", "G"))
    c.put(21, 4, " all tracks: pan centre, not muted ", "q")
    return c.save("session-video")


if __name__ == "__main__":
    for state in ("", "working", "waiting", "failed", "problem"):
        print(small(state))
    print(small(ascii_only=True), large(), no_project(), video(), sep="\n")
