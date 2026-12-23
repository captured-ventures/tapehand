"""The Agent screens: what the agent did to the podcast, whether it holds up, and what waits for you. Run it to write them all."""
import wave
from base import Canvas

WAITS = "Render the whole mix to renders/final.wav."
# Undo always takes back the newest change (`tapeh undo`), whichever one is in focus, so its key says which one that is.
KEYS = lambda newest: (("↑↓", "change"), ("enter", "details"), ("a", "requests"), ("u", f"undo ┃{newest}"))

# number: what it did, before, now; two lines each
CHANGES = {
    1: (("Cut 6.55–8.55 s:", "2.0 s of a long pause."), ("pause 2.5 s", "mix 16.0 s"), ("pause 0.5 s", "mix 14.0 s")),
    2: (("Music now ducks under", "host and guest."), ("always at its level", ""), ("6.3 dB down while", "someone speaks")),
    3: (("Set the loudness target", "and a limit for peaks."), ("no loudness target", ""), ("−16 LUFS", "peaks ≤ −1 dBTP")),
}
# check, what that is, measured, must be
CHECKS = (
    ("loudness", "to the ear, over the whole length", "−16.00 LUFS", "−16 LUFS ±0.5"),
    ("true peak", "the highest point of the signal", " −7.91 dBTP", "−1 dBTP or lower"),
    ("long silences", "in the voice tracks", "none", "none of 1.5 s or more"),
    ("host and guest", "how far apart in loudness", "1.0 LU apart", "3 LU apart or less"),
    ("music under voices", "while someone speaks", "6.3 dB down", "4 dB down or more"),
)


def legend(c, status, ink, numbers=(1, 2, 3)):
    col = 2
    for n in numbers:
        col = c.put(3, col, f"┃{n}", "A") + 1
    c.put(3, col, "done by the agent, numbered as on Session", "q")
    c.right(3, status, ink)


def changes(c, top, numbers, focus, now=None):
    """The changes, two lines each, old value beside new value. now: the one that is being made."""
    for col, s in ((6, "who"), (13, "what changed"), (41, "before"), (63, "now")):
        c.put(top, col, s, "q")
    r = top + 1
    for n in numbers:
        what, before, after = CHANGES[n]
        if n == now:
            what, after = ("Setting the loudness:", "−16 LUFS, peaks ≤ −1 dBTP"), ("being set now", "")
        if n == focus:
            c.put(r, 1, "►", "j")
        c.put(r, 2, f"┃{n}", "A")
        c.put(r, 6, "agent", "a")
        c.put(r, 61, "→", "q")
        for i in (0, 1):
            c.put(r + i, 13, what[i])
            c.put(r + i, 41, before[i])
            c.put(r + i, 63, after[i], "A" if n == now else "*")
        r += 2
    return r


def itself(c, row, first="Checked by tapehand itself.", then="  It never reads what the agent claims."):
    """The point of the screen: tapehand measures, so nobody has to take the agent's word for it."""
    c.parts(row, 2, (first, "*"), (then, "q"))


def checks(c, top, rows, result=("passed", "K")):
    c.box(top, 2, top + len(rows) + 1, 79)
    for col, s in ((4, "check"), (25, "measured"), (41, "must be"), (67, "result")):
        c.put(top, col - 1, f" {s} ", "q")
    for r, (name, _, measured, needed) in enumerate(rows, top + 1):
        c.put(r, 4, name)
        c.put(r, 25, measured, "*")
        c.put(r, 41, needed, "t")
        c.put(r, 67, *result)


def small(state=""):
    c = Canvas()
    if state == "working":
        # No undo key while the agent works: the newest change could be another one by the time the key is pressed. Stop it first.
        c.frame("Agent", (("↑↓", "change"), ("enter", "details"), ("a", "requests"), ("x", "stop the agent")), agent="Claude Code is working", agent_ink="A", waiting=0)
        legend(c, "not checked yet", "q", (1, 2))
        changes(c, 5, (1, 2, 3), 3, now=3)
        itself(c, 13, "Checked at the end by tapehand itself,", " not by the agent.")
        checks(c, 14, [(name, what, "", needed) for name, what, _, needed in CHECKS], ("not run yet", "q"))
        # The reels turn (| / - \) while the agent works: a sign of life that promises no time and no percentage.
        c.parts(22, 2, ("(/)────(\\)", "A"), "  Working on 3, the loudness of the mix.")
        c.put(23, 14, "1 and 2 are done, and stay if you stop it.", "q")
    elif state == "failed":
        c.frame("Agent", KEYS(2), waiting=0)
        legend(c, " 1 check failed ", "3", (1, 2))
        c.box(5, 2, 8, 79, ink="x")
        c.put(5, 4, " failed ", "X")
        c.put(6, 5, "Loudness −18.2 LUFS, target −16 ±0.5: too quiet by 2.2 LU.", "*")
        c.parts(7, 5, ("next", "q"), "  Tell Claude Code: bring the mix to −16 LUFS.")
        changes(c, 10, (1, 2), 1)
        itself(c, 16, "The other four checks.", "  tapehand never reads what the agent claims.")
        rows = [(name, what, "−10.1 dBTP" if name == "true peak" else measured, needed) for name, what, measured, needed in CHECKS[1:]]
        checks(c, 17, rows)
    else:
        c.frame("Agent", KEYS(3))
        legend(c, "5 of 5 checks passed", "K")
        changes(c, 5, (1, 2, 3), None if state == "waiting" else 1)
        if state == "waiting":
            c.box(13, 2, 23, 79, ink="w")
            c.put(13, 4, " ▙▟ 4 waits for you ", "W")
            c.put(14, 5, WAITS, "*")
            c.put(15, 5, "Held because it is a full render. Nothing is written until you approve.")
            for r, what, value, target in ((17, "loudness ", "−16.0 LUFS", "target −16 ±0.5"), (18, "true peak", " −7.9 dBTP", "limit −1 dBTP")):
                c.parts(r, 5, (what, "q"), "  ", (value, "*"), "  ", (target.ljust(15), "t"), "  ", ("fine", "G"))
            c.parts(20, 5, ("y", "H"), " approve   ", ("n", "H"), " reject   ", ("l", "H"), " listen first   ", ("esc", "H"), " decide later")
            c.put(21, 5, "Approve: the file is written, then the checks run once more.", "q")
            c.put(22, 5, "Reject: nothing is written; 1, 2 and 3 stay. Later: 4 keeps waiting.", "q")
        else:
            itself(c, 13)
            checks(c, 14, CHECKS)
            c.parts(23, 2, ("▙▟ 4 waits for you", "W"), "  ", (WAITS, "*"), "  ", ("a", "H"), (" to decide", "q"))
    return c.save("agent" + (f"-{state}" if state else ""))


def bracket(c, row, col, width, word=""):
    c.put(row, col, "└" + (f" {word} " if word else "").center(width - 2, "─") + "┘", "q")


def pause(c, top, x):
    """The pause before and after the cut: the voices on both sides of it, 12 columns a second, from second 4."""
    t0, scale = 4, 12
    at = lambda s: x + int((s - t0) * scale + 1e-9)
    voices = lambda t1, mix: [max(v) for v in zip(*(wave.peaks(t, t0, t1, (t1 - t0) * scale, mix_time=mix) for t in ("host", "guest")))]
    a, b = at(wave.CUT[0]), at(wave.CUT[1])
    start, end = at(wave.TALK["guest"][0][1]), at(wave.TALK["host"][1][0])       # the pause: the guest stops, the host goes on
    c.put(top, 5, "Side A", "*")
    c.put(top + 1, 5, "as recorded", "q")
    c.lane(top + 1, x, voices(11, False), "v", 2, .52)
    for row in (top, top + 1):
        c.put(row, a, "╱" * (b - a), "c")
    bracket(c, top + 2, start, end - start, "pause 2.5 s")
    c.put(top + 4, 5, "Side B", "*")
    c.put(top + 5, 5, "the mix", "q")
    c.lane(top + 5, x, voices(9, True), "v", 2, .52)
    for row in (top + 4, top + 5):
        c.put(row, a, "┃", "a")
    width = end - start - (b - a)
    bracket(c, top + 6, start, width)
    c.put(top + 6, start + width + 1, "pause 0.5 s", "q")
    return top + 7


def large():
    c = Canvas(120, 40)
    c.frame("Agent", KEYS(3))
    legend(c, "5 of 5 checks passed", "K")
    for col, s in ((6, "who"), (13, "what changed"), (56, "before"), (83, "now")):
        c.put(5, col, s, "q")
    for r, (n, what, before, after) in enumerate(((1, "Cut 6.55–8.55 s: 2.0 s of a long pause.", "pause 2.5 s, mix 16.0 s", "pause 0.5 s, mix 14.0 s"),
                                                  (2, "Music now ducks under host and guest.", "always at its level", "6.3 dB down while someone speaks"),
                                                  (3, "Set the loudness target and a peak limit.", "no loudness target", "−16 LUFS, peaks ≤ −1 dBTP")), 6):
        c.parts(r, 2, (f"┃{n}", "A"), "  ", ("agent", "a"))
        c.put(r, 13, what)
        c.put(r, 56, before)
        c.put(r, 81, "→", "q")
        c.put(r, 83, after, "*")
    c.put(6, 1, "►", "j")
    c.box(10, 2, 24, 119)
    c.parts(10, 4, " ", ("┃1", "A"), (" in detail ", "q"))
    x = 19
    c.put(11, 5, "what", "q")
    c.put(11, x, "2.0 s are out of every track at the same place, so the voices and the music stay together.")
    c.put(12, 5, "why", "q")
    c.put(12, x, "The checks allow no silence of 1.5 s or more in the voices. This pause was 2.5 s long.")
    r = pause(c, 14, x)
    c.put(r + 1, 5, "undo", "q")
    c.put(r + 1, x, "The 2.0 s come back and the mix is 16.0 s long again. The check for long silences would then fail.")
    c.put(r + 2, x, "Undo takes back the newest change first: 3, then 2, then this one.")
    itself(c, 26)
    c.box(27, 2, 33, 119)
    for col, s in ((4, "check"), (25, "what that is"), (62, "measured"), (78, "must be"), (105, "result")):
        c.put(27, col - 1, f" {s} ", "q")
    for r, (name, what, measured, needed) in enumerate(CHECKS, 28):
        c.put(r, 4, name)
        c.put(r, 25, what, "q")
        c.put(r, 62, measured, "*")
        c.put(r, 78, needed, "t")
        c.put(r, 105, "passed", "K")
    c.parts(35, 2, ("▙▟ 4 waits for you", "W"), "  ", (WAITS, "*"), " Held because it is a full render.  ", ("a", "H"), (" to decide", "q"))
    c.parts(37, 2, ("signs  ", "q"), ("┃ done by the agent", "a"), "   ", ("│ done by you", "y"), "   ", ("▙▟ waits for you", "w"), "   ", ("undone", "U"), ('  replaces "agent" once a change is taken back', "u"))
    return c.save("agent")


def no_project():
    c = Canvas()
    c.frame("Agent", (("n", "new project here"), ("o", "open another folder"), ("5", "setup")), project="no project in this folder", length="", agent="no agent connected", waiting=0)
    c.put(5, 4, "There is no project in this folder yet, so no agent has done anything.", "*")
    c.put(7, 4, "What you will see here", "H")
    for r, sign, ink, first, second in ((8, "┃1", "A", "Each change the agent makes, in plain words, with the value", "before and the value now. You can undo it."),
                                        (11, "▙▟", "W", "What waits for your approval, and why:", "the final render, or a long cut."),
                                        (14, "passed", "K", "What tapehand measures at the end. It never reads what the", "agent claims.")):
        c.put(r, 4, sign, ink)
        c.put(r, 13, first)
        c.put(r + 1, 13, second)
    c.put(18, 4, "Connect Claude Code, once: in another terminal, in this folder", "H")
    c.put(19, 6, "claude mcp add tapeh -- tapeh mcp show.tapeh.json --auto-mode", "*")
    c.put(20, 4, "Then tell it what you have and what you want to hear.")
    c.put(22, 4, "Its first change appears here as soon as it is made.", "q")
    return c.save("agent-no-project")


if __name__ == "__main__":
    for state in ("", "working", "waiting", "failed"):
        print(small(state))
    print(large(), no_project(), sep="\n")
