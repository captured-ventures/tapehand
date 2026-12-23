"""The Listen screens: the mix is playing, and a part of it repeats, so that the join of the cut can be judged. Run it to write both.

Side B is second t of the mix, side A the same moment of the recording: t before the cut, t + 2.0 s after it. The meters show the
drawn sound of wave.py at that moment. No reading is printed: the numbers are the true peaks of the brief, over the whole length.
"""
import math

import session
import wave
from base import Canvas

HERE = 7.5                              # on side B: the host speaks, the guest doesn't, the music is ducked
PART = (6.0, 9.0)                       # on side B: around the join at 6.55 s
A = wave.source_time
NAMES = ("host", "guest", "music")
MIX_PEAK = 10 ** (-7.9 / 20)
SECONDS = "{:.1f} s".format


def mix(t):
    """The drawn mix at second t of side B: the tracks added up, turned down until the highest point is the brief's."""
    return total(t) * MIX_PEAK / LOUDEST


def total(t):
    return sum(wave.level(n, A(t)) for n in NAMES)


LOUDEST = max(wave.columns(total, 0, 14, 400))


def loudest(n):
    """Side B as one waveform of n columns: the loudest of the three tracks, as side A is drawn."""
    return [max(v) for v in zip(*(wave.peaks(name, 0, 14, n) for name in NAMES))]


def sides(c, x, scale, tall, top, gap):
    """Both sides at the scale of Session, each with its place and the part that repeats. Returns the row below."""
    at = lambda s: x + int(s * scale + 1e-9)
    c0, c1 = at(wave.CUT[0]), at(wave.CUT[1])
    # side A
    c.parts(top, 2, ("Side A 16.0 s", "*"))
    c.put(top + 1, 2, "as recorded", "q")
    c.parts(top, at(A(HERE)), ("▼", "q"), (f" the same moment, {SECONDS(A(HERE))}", "q"))
    c.lane(top + tall, x, session.recorded(16 * scale), "o", tall, .52)
    for row in range(top + 1, top + tall + 1):
        c.put(row, c0, "╱" * (c1 - c0), "c")
    part(c, top + tall + 1, at(A(PART[0])), at(A(PART[1])), f"{SECONDS(A(PART[1]) - A(PART[0]))}, pause 2.5 s")
    # side B
    top += tall + 2 + gap
    c.parts(top, 2, ("Side B 14.0 s", "*"))
    c.put(top + 1, 2, "the mix", "q")
    c.put(top + 2, 2, "playing", "J")
    c.put(top, x, "0 s", "q")
    for s in range(1, 15) if scale > 4 else range(2, 15, 2):
        if abs(s - HERE) > .6 and s != 8:                       # their place is taken by the one below
            c.put(top, at(s) - (1 if s == 14 else 0), str(s), "q")
    c.parts(top, at(HERE), ("▼", "p"), " ", (SECONDS(HERE), "P"))
    c.lane(top + tall, x, loudest(14 * scale), " ", tall, .52)                     # who speaks is in the meters: colour alone can't say it
    for row in range(top, top + tall + 1):
        c.put(row, c0, "┃", "a")
    c.parts(top - 1, c0, ("┃1", "A"), " ", ("cut 6.55–8.55 s: 2.0 s out", "c"))
    part(c, top + tall + 1, at(PART[0]), at(PART[1]), f"{SECONDS(PART[1] - PART[0])}, pause 0.5 s")
    return top + tall + 2


def part(c, row, start, end, text):
    c.parts(row, start, ("[" + "─" * (end - start - 2) + "]", "s"), " ", (text, "s"))


def meters(c, top, wide, x, right, notes=None):
    """One meter a track and one for the mix, one column a decibel up to 0, with the limit's mark. Returns the row below."""
    c.box(top, 2, top + 5, right)
    peak_at = x + wide + 3
    for col, s in ((4, "track"), (12, "heard"), (x, "level now"), (peak_at, "true peak"), *([(peak_at + 21, "notes")] if notes else [])):
        c.put(top, col - 1, f" {s} ", "q")
    c.right(top, " limit −1 ", "t", end=x + wide)
    now = {n: max(wave.level(n, A(HERE + d / 100)) for d in range(-4, 5)) for n in NAMES}
    now["mix"] = max(mix(HERE + d / 100) for d in range(-4, 5))
    peaks = {name: peak for name, *_, peak in session.TRACKS} | {"mix": " −7.9 dBTP"}
    for r, (name, ink) in enumerate((("host", "V"), ("guest", "V"), ("music", "M"), ("mix", "*")), top + 1):
        c.put(r, 4, name, ink)
        if name != "mix":
            c.put(r, 12, "yes")
        v = now[name]
        c.bar(r, x, wide, max(0, min(wide, round(20 * math.log10(v) + wide))) if v > .001 else 0, wide - 1)
        end = c.put(r, peak_at, peaks[name], "*" if name == "mix" else " ")
        if name == "mix":
            c.put(r, end + 1, "fine", "G")
        c.parts(r, peak_at + 21, *(notes or {}).get(name, ()))
    c.put(top + 1, 3, "►", "j")
    for db in range(-wide, 0, 10):
        c.put(top + 5, x + wide + db - 1, f" −{-db} ", "q")
    c.put(top + 5, x + wide - 1, " 0 dB ", "q")
    c.put(top + 5, peak_at + 4, " overall ", "q")
    return top + 6


def small():
    c = Canvas()
    c.frame("Listen", (("space", "pause"), ("←→", "move"), ("↑↓", "track"), ("o", "alone"), ("a", "requests"), ("u", "undo ┃3")))
    c.parts(3, 2, (f"Playing side B, the mix, at {SECONDS(HERE)}", "*"))
    c.parts(3, 59, ("t", "H"), (" turn over to side A", "q"))
    below = sides(c, 16, 4, 2, 5, 1)
    meters(c, below + 1, 40, 20, 79)
    c.parts(22, 2, ("[  ] repeats", "s"), "  6.0–9.0 s, across the cut.  ", ("r", "H"), (" stop repeating  ", "q"), ("[ ]", "H"), (" move its ends", "q"))
    c.parts(23, 2, ("▙▟ 4 waits for you", "W"), "  ", (session.WAITS, "*"), "  ", ("a", "H"), (" to decide", "q"))
    return c.save("listen")


def large():
    c = Canvas(120, 40)
    c.frame("Listen", (("space", "pause"), ("←→", "move"), ("↑↓", "track"), ("o", "alone"), ("t", "turn over"), ("[ ]", "ends"), ("r", "repeat"), ("a", "requests"), ("u", "undo ┃3")))
    c.parts(3, 2, (f"Playing side B, the mix, at {SECONDS(HERE)}", "*"))
    c.parts(3, 99, ("t", "H"), (" turn over to side A", "q"))
    r = sides(c, 16, 6, 4, 5, 2) + 1
    r = meters(c, r, 60, 20, 119, {"host": ("speaks now",), "guest": ("silent now",), "music": (("┃2", "A"), " ducked now"), "mix": (("┃3", "A"), " −16.0 LUFS")}) + 1
    # what there is to hear
    cols = (4, 34, 68)
    c.box(r, 2, r + 4, 119)
    for x, s in zip(cols, ("what to listen for", "on side A, as recorded", "on side B, the mix")):
        c.put(r, x - 1, f" {s} ", "q")
    for i, (n, where, a, b) in enumerate((("1", "at 6.55 s", "a pause of 2.5 s", "0.5 s of it is left"), ("2", "while someone speaks", "the music at full level", "the music 6.3 dB lower"),
                                         ("3", "all the way through", "as loud as it was recorded", "−16 LUFS, peaks no higher than −1 dBTP")), r + 1):
        c.parts(i, cols[0], ("┃" + n, "A"), " ", where)
        c.put(i, cols[1], a)
        c.put(i, cols[2], b)
    r += 6
    c.parts(r, 2, ("[  ] repeats".ljust(20), "s"), "6.0–9.0 s of side B, across the cut. On side A the same part is 6.0–11.0 s.")
    c.parts(r + 1, 2, ("▙▟ 4 waits for you", "W"), "  ", (session.WAITS, "*"), " Held because it is a full render.  ", ("a", "H"), (" to decide", "q"))
    c.parts(r + 3, 2, ("signs  ", "q"), ("╱╱╱ cut", "c"), "  ", ("[  ] repeats", "s"), "  ", ("▼ here", "p"), "  ", ("┃ limit", "t"), "  ", ("┃1 agent", "a"), "  ", ("▙▟ waits", "w"))
    return c.save("listen")


if __name__ == "__main__":
    print(small(), large(), sep="\n")
