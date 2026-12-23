"""The Setup screens: the agent, what it may do, an update, and the checks. Run it to write both.

What an agent may do, the commands and the remedies are those of README.md: "MCP server", "Plugins" and "tapeh auto". The one
warning is the plugin that couldn't be loaded on the Plugins screen: it doesn't stop this project, which uses none.
"""
from base import Canvas
from plugins import FILE
from session import WAITS

SERVES = "tapeh mcp interview.tapeh.json --auto-mode"
KEYS = (("↑↓", "check"), ("enter", "details"), ("c", "check again"), ("a", "requests"), ("u", "undo ┃3"))
# what is checked, what was found, what to do if it fails (short, long)
CHECKS = (("project file can be read", "interview.tapeh.json", "mend what the error names", "mend what the error names"),
          ("audio files are there", "3, for host, guest and music", "put the missing one back", "put the missing one back where it was"),
          ("renders folder can be written", "renders/", "render to another folder", "render to another folder"),
          ("sound can be played", "a sound output", "connect a sound output", "connect one, then check again"),
          ("Claude Code is found", "new enough for Opus 5.6", "install 2.1.354 or later", "install it; Opus 5.6 needs 2.1.354"),
          ("plugin helper is next to tapeh", "tapeh-plugin-host", "put tapeh-plugin-host there", "put it there, or set TAPEH_PLUGIN_HOST"),
          ("every plugin can be loaded", f"1 can't: {FILE}", "4 Plugins says why", "4 Plugins says why, and what to do"))


def checks(c, top, right, result_at, remedy_at, long=False, found_at=None):
    """One line a check, with what to do if it fails. Returns the row below."""
    c.box(top, 2, top + len(CHECKS) + 1, right)
    for x, s in ((4, "check"), (result_at, "result"), (found_at, "what was found"), (remedy_at, "if it fails")):
        if x:
            c.put(top, x - 1, f" {s} ", "q")
    for r, (what, found, short, full) in enumerate(CHECKS, top + 1):
        last = r == top + len(CHECKS)
        c.put(r, 4, what, "J" if last else " ")
        c.put(r, result_at, *(("warning", "I") if last else ("passed", "k")))
        if found_at:
            c.put(r, found_at, found)
        c.put(r, remedy_at, full if long else short, " " if last else "q")
    c.put(top + len(CHECKS), 3, "►", "j")
    return top + len(CHECKS) + 2


def signs(c, row, width):
    """The characters that some fonts lack, to be judged by eye, and the way out: a program can't see what its terminal draws."""
    c.parts(row, 2, ("signs".ljust(width), "*"), "▙▟ ┃ ╱╱╱ ▁▃▅█  if one of these is missing, ", ("s", "H"), (" shows plain ASCII", "q"))


def small():
    c = Canvas()
    c.frame("Setup", KEYS)
    c.parts(3, 2, ("6 of 7 setup checks passed", "*"), ", ", ("1 warning", "I"))
    c.right(3, "tapeh 0.1.0", "q")
    c.box(5, 2, 9, 79)
    for x, s in ((4, "agent"), (20, "state"), (33, "how")):
        c.put(5, x - 1, f" {s} ", "q")
    for r, (who, state, ink, how) in enumerate((("Claude Code", "connected", "G", SERVES), ("another agent", "none", " ", "not tried yet; should take the same command"),
                                                ("use of plugins", "not allowed", " ", "to allow it, add --plugins to the command")), 6):
        c.put(r, 4, who)
        c.put(r, 20, state, ink)
        c.put(r, 33, how, "*" if how == SERVES else " ")
    r = checks(c, 11, 79, 37, 47)
    c.parts(r + 1, 2, ("update   ", "*"), "none, as of today. This is 0.1.0.  ", ("v", "H"), (" looks again, over the network", "q"))
    signs(c, r + 2, 9)
    c.parts(r + 3, 2, ("warning", "I"), f"  {FILE} couldn't be loaded. No track needs it.  ", ("4", "H"), (" to see why", "q"))
    return c.save("setup")


def large():
    c = Canvas(120, 40)
    c.frame("Setup", KEYS)
    c.parts(3, 2, ("6 of 7 setup checks passed", "*"), ", ", ("1 warning", "I"))
    c.right(3, "tapeh 0.1.0", "q")
    c.box(5, 2, 8, 119)
    for x, s in ((4, "agent"), (34, "state"), (49, "how to connect it")):
        c.put(5, x - 1, f" {s} ", "q")
    c.put(6, 4, "Claude Code")
    c.put(6, 34, "connected", "G")
    c.put(6, 49, f"claude mcp add tapeh -- {SERVES}", "*")
    c.put(7, 4, "another agent")
    c.put(7, 34, "none")
    c.parts(7, 49, "not tried; should take  ", (SERVES, "*"))
    c.box(10, 2, 17, 119)
    for x, s in ((4, "tapehand lets an agent"), (34, "allowed"), (49, "details")):
        c.put(10, x - 1, f" {s} ", "q")
    c.put(17, 3, " an agent that may also use your shell isn't held by this ", "q")
    for r, (what, may, *details) in enumerate((
            ("change the project", "yes", "every change is recorded, and u undoes the newest one"),
            ("render a part, to check it", "yes", "up to 120 s, and less than 90 % of the mix"),
            ("render the whole mix", "asks you", ("▙▟ 4", "W"), " waits for you now"),
            ("cut a long piece", "asks you", "more than 30 s at once, or 120 s in one session"),
            ("use plugins", "no", "other people's code. To allow it, add  ", ("--plugins", "*"), "  to the command"),
            ("reach outside this folder", "no", "to allow a folder, add  ", ("--allow-paths", "*"), "  and its path")), 11):
        c.put(r, 4, what)
        c.put(r, 34, may, "W" if may == "asks you" else " ")
        c.parts(r, 49, *details)
    r = checks(c, 19, 119, 37, 78, True, 47)
    c.parts(r + 1, 2, ("update".ljust(20), "*"), "none, as of today. This is 0.1.0. A newer one is named here, with how to get it.  ", ("v", "H"), (" looks again", "q"))
    c.put(r + 2, 22, "tapehand works without a network. It looks for an update only when you ask it to.", "q")
    signs(c, r + 4, 20)
    r += 2
    c.parts(r + 4, 2, ("warning".ljust(20), "I"), f"{FILE} couldn't be loaded. No track needs it, so nothing stops you.")
    c.put(r + 5, 22, "It is for another kind of processor: it is 32-bit (x86), tapehand is 64-bit (x86_64).")
    c.put(r + 6, 22, "Look for a 64-bit version of it, or take it out of the plugin folder.")
    c.parts(r + 8, 2, ("▙▟ 4 waits for you  ", "W"), (WAITS, "*"), " Held because it is a full render.  ", ("a", "H"), (" to decide", "q"))
    return c.save("setup")


if __name__ == "__main__":
    print(small(), large(), sep="\n")
