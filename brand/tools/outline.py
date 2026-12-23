"""Prints a word as the outlines of a font, for the wordmark: an SVG path with the baseline at y = 0, 1000 units per em.

    python brand/tools/outline.py Font.ttf tapehand wght=700 tracking=-10
"""
import sys

from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer


def outline(path, word, tracking=0, **axes):
    """The path, its width, and the x where each letter starts."""
    f = TTFont(path)
    if "fvar" in f:
        f = instancer.instantiateVariableFont(f, {a.axisTag: axes.get(a.axisTag, a.defaultValue) for a in f["fvar"].axes})
    glyphs, cmap, k = f.getGlyphSet(), f.getBestCmap(), 1000 / f["head"].unitsPerEm
    pen, x, starts = SVGPathPen(glyphs, ntos=lambda v: f"{v:.1f}".rstrip("0").rstrip(".")), 0, []
    for c in word:
        g = glyphs[cmap[ord(c)]]
        starts.append(round(x, 1))
        g.draw(TransformPen(pen, (k, 0, 0, -k, x, 0)))
        x += g.width * k + tracking
    return pen.getCommands(), round(x - tracking, 1), starts


if __name__ == "__main__":
    opts = {k: float(v) for k, v in (a.split("=") for a in sys.argv[3:])}
    d, width, starts = outline(sys.argv[1], sys.argv[2], **opts)
    print(f"width {width}, letters start at {starts}", file=sys.stderr)
    print(d)
