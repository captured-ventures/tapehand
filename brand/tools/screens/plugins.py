"""The Plugins screens: what is installed, one plugin being tried on the host, and a file that couldn't be loaded. Run it to write both.

Names, settings and their values are those of docs/plugins.md and docs/specs/tapehand.md, stages 5e to 5g: nothing here is a
plugin we haven't tried, except OldReverb.vst3, which is made up. Its reason is what crates/plugin-host says of a 32-bit file.
The list goes by maker, as each plugin names it: brand/SOURCES.md says where that is written.
"""
import wave
from base import Canvas
from listen import PART

OPEN = "Dragonfly Hall Reverb"
MAKER = "Michael Willis and Rob vd Berg"
MAKERS = (("chowdsp", 1, ("CHOWTapeModel",)),
          ("LSP", 199, ("Compressor Stereo",)),
          ("Michael Willis", 3, ("Dragonfly Early Reflections", "Dragonfly Plate Reverb", "Dragonfly Room Reverb")),
          (MAKER, 1, (OPEN,)),
          ("Surge Synth Team", 1, ("Surge XT Effects",)))
COUNT = sum(n for _, n, _ in MAKERS)
SETTINGS = (("Decay", "2.5 s"), ("Low Cut", "120 Hz"), ("Dry Level", "0 %"))
FILE = "OldReverb.vst3"
KEYS = (("↑↓", "setting"), ("←→", "change"), ("space", "hear"), ("enter", "keep"), ("a", "requests"))


def installed(c, r, x, end, more=None):
    """The list: a line for each maker, its plugins below it. more(row) adds to a plugin's line. Returns the row below."""
    for maker, n, plugins in MAKERS:
        room = end - x - len(str(n))
        c.put(r, x, maker if len(maker) <= room else maker[:room - 1].rstrip() + "…", "*")
        c.right(r, str(n), "q", end=end)
        for name in plugins:
            r += 1
            if name == OPEN:
                c.put(r, x + 1, f"[{name}]", "S")
            else:
                c.put(r, x + 2, name if x + 1 + len(name) <= end else name[:end - x - 2] + "…")
            if more:
                more(r)
        if n > len(plugins):
            r += 1
            c.put(r, x + 2, f"and {n - len(plugins)} more", "q")
        r += 1
    return r


def trying(c, top, left, bottom, right, about):
    """The plugin that is open: what it is used on, its settings, and how to hear them. It sits on a return, as docs/plugins.md advises
    for a reverb: with no dry sound, because the track is in the mix already."""
    c.box(top, left, bottom, right)
    c.put(top, left + 2, f" {OPEN} ", "J")
    c.right(top, " VST3 ", "q", end=right - 2)
    x = left + 3
    c.parts(top + 1, x, ("by         ", "q"), MAKER)
    c.parts(top + 2, x, ("used on    ", "q"), "no track")
    c.parts(top + 3, x, ("trying on  ", "q"), "host, added to its own sound")
    top += 1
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
    c.parts(3, 2, (f"{COUNT} plugins ready", "*"), ", 1 couldn't be loaded")
    c.right(3, "this project uses none", "q")
    r = installed(c, 5, 2, 29)
    c.put(r, 2, "Couldn't be loaded", "*")
    c.right(r, "1", "q", end=29)
    c.put(r + 1, 4, FILE, "i")
    trying(c, 5, 32, r + 1, 79, ("how long it rings", "nothing lower rings", "only the reverb"))
    c.parts(21, 2, ("warning", "I"), f"  {FILE} is for another kind of processor: it is 32-bit (x86),")
    c.put(22, 11, "tapehand is 64-bit (x86_64). Look for a 64-bit version of it.")
    c.parts(23, 2, ("agents", "A"), "   can't use plugins through tapehand. ", ("5", "H"), (" Setup says how to allow it", "q"))
    return c.save("plugins")


def large():
    c = Canvas(120, 40)
    c.frame("Plugins", (*KEYS[:3], ("b", "without it"), ("enter", "keep"), ("esc", "list"), ("a", "requests"), ("u", "undo ┃3")))
    c.parts(3, 2, (f"{COUNT} plugins ready", "*"), ", 1 couldn't be loaded")
    c.right(3, "this project uses none", "q")
    c.box(5, 2, 19, 57)
    for x, s in ((4, "plugins, by maker"), (37, "kind"), (48, "used on")):
        c.put(5, x - 1, f" {s} ", "q")

    def more(r):
        c.put(r, 37, "VST3, CLAP")
        c.put(r, 48, "no track", "q")
    installed(c, 6, 4, 35, more)
    trying(c, 5, 60, 19, 119, ("how long the hall rings", "nothing lower than this rings", "only the reverb, added to host"))
    # what is heard while trying it: the part that repeats on the Listen screen
    x = 16
    at = lambda t: x + int(t * 6 + 1e-9)
    c.put(21, 2, "host", "V")
    c.put(22, 2, "in the mix", "q")
    c.put(21, x, "0 s", "q")
    for t in range(1, 15):
        c.put(21, at(t) - (1 if t == 14 else 0), str(t), "q")
    c.lane(24, x, wave.peaks("host", 0, 14, 84), "v", 3, .52)
    start, end = map(at, PART)
    c.parts(25, start, ("[" + "─" * (end - start - 2) + "]", "s"), " ", ("this is what you hear, over and over", "s"))
    c.box(27, 2, 29, 119)
    for x, s in ((4, "couldn't be loaded"), (31, "why"), (89, "what to do")):
        c.put(27, x - 1, f" {s} ", "q")
    c.parts(28, 4, ("warning", "I"), f"  {FILE}")
    c.put(28, 31, "for another kind of processor: 32-bit (x86), not x86_64")
    c.put(28, 89, "look for a 64-bit version")
    for r, (what, ink, text) in enumerate((
            ("agents", "A", "can't use plugins through tapehand unless you allow it (5 Setup): they are other people's code."),
            ("crashes", "*", "Each runs in its own process. If one crashes or hangs, the render stops, names it and writes no file."),
            ("same file", "*", "A plugin may not give exactly the same sound every time. A render that used one says so."),
            ("elsewhere", "*", "The plugin has to be installed on every computer the project is opened on. Where it isn't, bypass it."),
            ("won't work", "*", "Among others: instruments, side-chains, 32-bit plugins, and the plugin's own window."),
            ("folders", "*", "The system's VST3 and CLAP folders, and those in TAPEH_PLUGIN_PATH and CLAP_PATH.")), 31):
        c.parts(r, 2, (what.ljust(14), ink), text)
    return c.save("plugins")


if __name__ == "__main__":
    print(small(), large(), sep="\n")
