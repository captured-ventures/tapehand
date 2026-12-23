"""The Plugins screens: what is installed, one plugin being tried on the host, and a file that couldn't be loaded. Run it to write both.

Names, settings and their values are those of README.md, "Plugins", and docs/specs/tapehand.md, stages 5e to 5g: nothing here is a
plugin we haven't tried, except OldReverb.vst3, which is made up. Its reason is what crates/plugin-host says of a 32-bit file.
The program lists the maker that each plugin gives. The documents don't say them, so the drawing groups by the family's name.
"""
import wave
from base import Canvas
from listen import PART

FAMILIES = (("CHOWTapeModel", 1, (("CHOWTapeModel", "tape"),)),
            ("Dragonfly", 4, (("Hall Reverb", "reverb"), ("Room", "reverb"), ("Plate", "reverb"), ("Early Reflections", "reverb"))),
            ("LSP", 199, (("Compressor Stereo", "compressor"),)),
            ("Surge XT", 1, (("Surge XT Effects", "effects"),)))
COUNT = sum(n for _, n, _ in FAMILIES)
SETTINGS = (("Decay", "2.5 s"), ("Low Cut", "120 Hz"), ("Dry Level", "0 %"))
FILE = "OldReverb.vst3"
KEYS = (("↑↓", "setting"), ("←→", "change"), ("space", "hear"), ("enter", "keep"), ("a", "approvals"))


def installed(c, r, x, end, more=None):
    """The list: a line for each family, its plugins below it. more(row, kind) adds to a plugin's line. Returns the row below."""
    for family, n, plugins in FAMILIES:
        c.put(r, x, family, "*")
        c.right(r, str(n), "q", end=end)
        for name, kind in plugins:
            if name != family:                                  # one plugin that is called like its family needs no second line
                r += 1
                c.put(r, x + 2, name, "*" if name == "Hall Reverb" else " ")
                if name == "Hall Reverb":
                    c.put(r, x + 1, "►", "j")
            if more:
                more(r, kind)
        if n > len(plugins):
            r += 1
            c.put(r, x + 2, f"and {n - len(plugins)} more", "q")
        r += 1
    return r


def trying(c, top, left, bottom, right, about):
    """The plugin that is open: what it is used on, its settings, and how to hear them. It sits on a return, as README.md advises
    for a reverb: with no dry sound, because the track is in the mix already."""
    c.box(top, left, bottom, right)
    c.put(top, left + 2, " Dragonfly Hall Reverb ", "J")
    c.right(top, " VST3 ", "q", end=right - 2)
    x = left + 3
    c.parts(top + 1, x, ("used on    ", "q"), "no track")
    c.parts(top + 2, x, ("trying on  ", "q"), "host, added to its own sound")
    for r, ((name, value), what) in enumerate(zip(SETTINGS, about), top + 4):
        c.put(r, x, name, "J" if name == "Decay" else " ")
        c.put(r, x + 13, value, "*")
        c.put(r, x + 23, what, "q")
    c.put(top + 4, x - 1, "►", "j")
    c.put(top + 4, x + 11, "←", "J")
    c.put(top + 4, x + 20, "→", "J")
    for r, (key, does) in enumerate((("space", "hear 6.0–9.0 s with it"), ("b", "hear the same without it"), ("enter", "keep it, on a return for host"), ("esc", "back to the list")), top + 8):
        c.parts(r, x, (key.ljust(11), "H"), does)
    c.put(top + 12, x, "Nothing is changed until you keep it.", "q")


def small():
    c = Canvas()
    c.frame("Plugins", KEYS)
    c.parts(3, 2, (f"{COUNT} plugins installed", "*"), ", 1 couldn't be loaded")
    c.right(3, "this project uses none", "q")
    r = installed(c, 5, 2, 29)
    c.put(r + 1, 2, "Couldn't be loaded", "*")
    c.right(r + 1, "1", "q", end=29)
    c.put(r + 2, 4, FILE, "i")
    trying(c, 5, 32, r + 2, 79, ("how long it rings", "nothing lower rings", "only the reverb"))
    c.parts(20, 2, ("warning", "I"), f"  {FILE} is for another kind of processor: it is 32-bit (x86),")
    c.put(21, 11, "tapehand is 64-bit (x86_64). Look for a 64-bit version of it.")
    c.parts(23, 2, ("agents", "A"), "   can't run plugins, other people's code. ", ("5", "H"), (" Setup says how to allow it", "q"))
    return c.save("plugins")


def large():
    c = Canvas(120, 40)
    c.frame("Plugins", (*KEYS[:3], ("b", "without it"), ("enter", "keep"), ("esc", "list"), ("a", "approvals"), ("u", "undo 3")))
    c.parts(3, 2, (f"{COUNT} plugins installed", "*"), ", 1 couldn't be loaded")
    c.right(3, "this project uses none", "q")
    c.box(5, 2, 18, 57)
    for x, s in ((4, "plugin"), (25, "effect"), (36, "kind"), (48, "used on")):
        c.put(5, x - 1, f" {s} ", "q")

    def more(r, kind):
        c.put(r, 25, kind)
        c.put(r, 36, "VST3, CLAP")
        c.put(r, 48, "no track", "q")
    installed(c, 6, 4, 22, more)
    trying(c, 5, 60, 18, 119, ("how long the hall rings", "nothing lower than this rings", "only the reverb, added to host"))
    # what is heard while trying it: the part that repeats on the Listen screen
    x = 16
    at = lambda t: x + int(t * 6 + 1e-9)
    c.put(20, 2, "host", "V")
    c.put(21, 2, "in the mix", "q")
    c.put(20, x, "0 s", "q")
    for t in range(1, 15):
        c.put(20, at(t) - (1 if t == 14 else 0), str(t), "q")
    c.lane(23, x, wave.peaks("host", 0, 14, 84), "v", 3, .52)
    start, end = map(at, PART)
    c.parts(24, start, ("[" + "─" * (end - start - 2) + "]", "s"), " ", ("this is what you hear, over and over", "s"))
    c.box(26, 2, 28, 119)
    for x, s in ((4, "couldn't be loaded"), (31, "why"), (89, "what to do")):
        c.put(26, x - 1, f" {s} ", "q")
    c.parts(27, 4, ("warning", "I"), f"  {FILE}")
    c.put(27, 31, "for another kind of processor: 32-bit (x86), not x86_64")
    c.put(27, 89, "look for a 64-bit version")
    for r, (what, ink, text) in enumerate((
            ("agents", "A", "may not use plugins unless you allow it (see 5 Setup). They are other people's code, with your rights."),
            ("crashes", "*", "Each runs in its own process. If one crashes or hangs, the render stops, names it and writes no file."),
            ("same file", "*", "A plugin may not give exactly the same sound every time. A render that used one says so."),
            ("elsewhere", "*", "The plugin has to be installed on every computer the project is opened on. Where it isn't, bypass it."),
            ("won't work", "*", "Instruments, 32-bit plugins, and the plugin's own window."),
            ("folders", "*", "The system's VST3 and CLAP folders, and those in TAPEH_PLUGIN_PATH and CLAP_PATH.")), 30):
        c.parts(r, 2, (what.ljust(14), ink), text)
    return c.save("plugins")


if __name__ == "__main__":
    print(small(), large(), sep="\n")
