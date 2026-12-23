"""Makes the files in brand/mark: the mark, the name, both together, the favicons and the mark for a terminal.

    python brand/tools/marks.py

The shapes and their sizes are in this file. The name is set in Archivo (SIL Open Font License 1.1) and saved as outlines, so
nobody needs the font: only this script does, as Archivo.ttf in TAPEHAND_FONTS (github.com/google/fonts, ofl/archivo). For
the two PNGs it needs what draw.py needs.
"""
import math
import sys

from fontTools.pens.boundsPen import BoundsPen
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

import draw
import outline

OUT = draw.BRAND / "mark"
FONT, AXES, TRACKING = draw.FONTS / "Archivo.ttf", dict(wght=650, wdth=100), -6
ON = {"on-dark": "#f7ecd2", "on-light": "#2a2722"}      # the same as the playhead and "waits" in tokens.json
BOTH = "#00868f"                                        # for a favicon that can't know the background: a contrast of 4.4:1 on white, 3.8:1 on #1e1e1e
n = lambda v: f"{round(v, 2):g}"


def circle(x, y, r):
    return f"M{n(x - r)} {n(y)}a{n(r)} {n(r)} 0 1 0 {n(2 * r)} 0a{n(r)} {n(r)} 0 1 0 {n(-2 * r)} 0Z"


def corner(r, dx, dy):
    return f"a{n(r)} {n(r)} 0 0 1 {n(dx * r)} {n(dy * r)}"


def rounded(x, y, w, h, r):
    return (f"M{n(x + r)} {n(y)}h{n(w - 2 * r)}{corner(r, 1, 1)}v{n(h - 2 * r)}{corner(r, -1, 1)}h{n(2 * r - w)}{corner(r, -1, -1)}"
            f"v{n(2 * r - h)}{corner(r, 1, -1)}Z")


def packs(x1, r1, x2, r2, y, tape):
    """A full pack and an empty one, with the tape that runs along the bottom of both, as one outline: overlapping shapes would cut holes."""
    d = x2 - x1
    nx = (r1 - r2) / d                                  # the direction from each middle to where the tape touches the pack
    ny = math.sqrt(1 - nx * nx)

    def at(cx, r, along):
        """A point at height r towards the tape and along it."""
        return f"{n(cx + r * nx + along * ny)} {n(y + r * ny - along * nx)}"

    a, b = math.sqrt(r1 ** 2 - (r1 - tape) ** 2), math.sqrt(r2 ** 2 - (r2 - tape) ** 2)
    return (f"M{at(x1, r1, 0)}L{at(x2, r2, 0)}A{n(r2)} {n(r2)} 0 1 0 {at(x2, r2 - tape, -b)}"
            f"L{at(x1, r1 - tape, a)}A{n(r1)} {n(r1)} 0 1 0 {at(x1, r1, 0)}Z")


def mark(k, x=0, y=0):
    """The cassette on a square of 16 units, each k wide: shell with the tab broken out, window, a full pack and an empty one with the
    tape between them, and the opening for the tape head. Without the last two, people who don't know the name see a camera."""
    X, Y = (lambda v: x + v * k), (lambda v: y + v * k)
    shell = (f"M{n(X(1))} {n(Y(2.5))}H{n(X(2.5))}v{n(1.5 * k)}h{n(2 * k)}v{n(-1.5 * k)}H{n(X(15))}{corner(k, 1, 1)}V{n(Y(12.5))}{corner(k, -1, 1)}"
             f"H{n(X(1))}{corner(k, -1, -1)}V{n(Y(3.5))}{corner(k, 1, -1)}Z")
    opening = "M" + "L".join(f"{n(X(a))} {n(Y(b))}" for a, b in ((4.6, 12.7), (5.4, 11.3), (10.6, 11.3), (11.4, 12.7), (10.8, 12.7), (10.2, 11.8), (5.8, 11.8), (5.2, 12.7))) + "Z"
    return (shell + rounded(X(2), Y(4.8), 12 * k, 5.5 * k, .75 * k) + packs(X(5.1), 2.25 * k, X(11.6), 1.2 * k, Y(7.55), .5 * k)
            + circle(X(5.1), Y(7.55), .7 * k) + circle(X(11.6), Y(7.55), .45 * k) + opening)


# The same mark fitted to 16 x 16 pixels by hand.
PIXELS = """
................
................
.##..##########.
##............##
##.####.......##
##.#..#...###.##
##.#..#####.#.##
##.####...###.##
##............##
################
####........####
###.########.###
################
.##############.
................
................""".split()


def pixels():
    d = ""
    for y, row in enumerate(PIXELS):
        x = 0
        while x < 16:
            run = len(row[x:]) - len(row[x:].lstrip("#"))
            if run:
                d += f"M{x} {y}h{run}v1h{-run}z"
            x += run or 1
    return d


# In a terminal half a cell is nearly square, so this is nearly the drawing of PIXELS, a little wider, in half blocks.
TERMINAL = """
.##..##############.
##................##
##..#####....###..##
##..##.#######.#..##
##..#####....###..##
##................##
####################
#####..........#####
####.##########.####
.##################.""".split()
TERMINAL_ASCII = """\
 __    ________________
|  |__|                |
|  [ (##o##)___(#o#) ] |   tapehand
|     ____________     |
|____/____________\\____|
"""


def halves(rows):
    """Two rows of pixels make a line of text. The name stands after the third line."""
    blocks = {"..": " ", "#.": "▀", ".#": "▄", "##": "█"}
    lines = ["".join(blocks[a + b] for a, b in zip(top, bottom)) for top, bottom in zip(rows[::2], rows[1::2])]
    lines[2] += "   tapehand"
    return "\n".join(lines) + "\n"


def save(name, s):
    (OUT / name).write_bytes(s.encode())


def svg(box, note, body):
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{box}" role="img" aria-label="tapehand">\n<!-- {note} -->\n{body}\n</svg>\n'


def family(name, box, note, body):
    """One drawing three times: in the colour of the text around it, for a dark background, and for a light one."""
    save(f"{name}.svg", svg(box, note + " Takes the colour of the text around it; as an <img> it is black.", body.replace("COLOUR", "currentColor")))
    for on, colour in ON.items():
        save(f"{name}-{on}.svg", svg(box, note, body.replace("COLOUR", colour)))


def main():
    if not FONT.exists():
        sys.exit(f"No Archivo.ttf in {draw.FONTS}: set TAPEHAND_FONTS (see the top of this file)")
    OUT.mkdir(exist_ok=True)
    path = lambda d, more="": f'<path fill="COLOUR" fill-rule="evenodd"{more} d="{d}"/>'
    family("mark", "0 20 160 120", "A cassette: a full pack and an empty one in its window, the opening for the tape head, and the tab broken out.", path(mark(10)))
    family("mark-16", "0 0 16 16", "The mark for 16 pixels, fitted to them.", path(pixels(), ' shape-rendering="crispEdges"'))

    word, width, _ = outline.outline(FONT, "tapehand", tracking=TRACKING, **AXES)
    font = instancer.instantiateVariableFont(TTFont(FONT), AXES)
    glyphs, em = font.getGlyphSet(), 1000 / font["head"].unitsPerEm

    def bounds(letter):
        pen = BoundsPen(glyphs)
        glyphs[font.getBestCmap()[ord(letter)]].draw(pen)
        return [v * em for v in pen.bounds]

    high, low, left = bounds("h")[3], bounds("p")[1], bounds("t")[0]
    k = high / 11                                         # the shell is as high as the h, and stands on the same line
    start = 16 * k + 230 - left
    box = lambda w: f"0 {n(-high - 20)} {n(w)} {n(high - low + 40)}"
    letters = "The letters are Archivo (SIL Open Font License 1.1) as outlines."
    family("wordmark", box(width - left), letters, f'<path fill="COLOUR" transform="translate({n(-left)} 0)" d="{word}"/>')
    family("lockup", box(start + width - 10), "Mark and name. " + letters, path(mark(k, 0, -13.5 * k)) + f'\n<path fill="COLOUR" transform="translate({n(start)} 0)" d="{word}"/>')

    save("mark.txt", halves(TERMINAL))
    save("mark-ascii.txt", TERMINAL_ASCII)
    save("favicon.svg", svg("0 0 16 16", "Light on a dark browser, dark on a light one.", f"<style>path{{fill:{ON['on-light']}}}@media(prefers-color-scheme:dark){{path{{fill:{ON['on-dark']}}}}}</style>\n"
                            f'<path shape-rendering="crispEdges" d="{pixels()}"/>'))
    sheet = lambda size, body: f'<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 {size} {size}">{body}</svg>'
    draw.raster(sheet(32, f'<path transform="scale(2)" fill="{BOTH}" shape-rendering="crispEdges" d="{pixels()}"/>'), 32, 32, OUT / "favicon-32.png", 1)
    draw.raster(sheet(180, f'<rect width="180" height="180" fill="#1e1e1e"/><path fill="{ON["on-dark"]}" fill-rule="evenodd" d="{mark(8.5, 22, 22)}"/>'), 180, 180, OUT / "favicon-180.png", 1)
    print("\n".join(sorted(f.name for f in OUT.iterdir())))


if __name__ == "__main__":
    main()
