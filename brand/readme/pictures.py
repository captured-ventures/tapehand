"""Makes the pictures of the README: the main image on dark and on light, and the social image.

    python brand/readme/pictures.py

drawing-session-dark.png, drawing-session-light.png     brand/screens/session-80x24 in the plain edge of a window. The title says that
                                                        it is a drawing, because pictures get copied without their caption.
social.png                                              1280 x 640: mark, name, tagline, and side A above side B. A graphic, not a screenshot.

It uses brand/tools and needs what they need: see the top of draw.py and marks.py. Set TAPEHAND_SCRATCH for temporary files.
"""
import os
import pathlib
import sys

HERE = pathlib.Path(__file__).resolve().parent
os.environ.setdefault("TAPEHAND_SCRATCH", "D:/scratch/tapehand-design/readme")
sys.path[:0] = [str(HERE.parent / "tools"), str(HERE.parent / "tools" / "screens")]     # first, as Python has a wave module of its own

from PIL import Image

import draw
import outline
import wave                                                                     # brand/tools/screens/wave.py: the drawn sound

BAR = 30                                                                        # height of the window's title


def job(p, name, mode="dark"):
    return p["jobs"][name][mode]["hex"]


def window(p, mode):
    """The Session screen in a window's edge. It stays as wide as the screen, so that the letters keep their size on GitHub."""
    svg, w, h, _ = next(j for j in draw.screen("session-80x24", p) if j[3].stem.endswith(mode))
    line, quiet, ground = job(p, "ui.border", mode), job(p, "ui.quiet", mode), draw.SHOWN[mode]
    note = "drawing of the planned app"
    right = w - 26 - len(note) * draw.W
    body = (f'<rect width="{w}" height="{h + BAR}" fill="{ground}"/><g transform="translate(0 {BAR})">{svg}</g>'
            + draw.text(26, 20.5, "tapeh", quiet, step=draw.W) + draw.text(right, 20.5, note, quiet, step=draw.W)
            + f'<rect y="{BAR - 1}" width="{w}" height="1" fill="{line}"/>'
            f'<rect x=".5" y=".5" width="{w - 1}" height="{h + BAR - 1}" fill="none" stroke="{line}"/>')
    out = HERE / f"drawing-session-{mode}.png"
    draw.raster(f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h + BAR}">{body}</svg>', w, h + BAR, out)
    return out


def words(x, y, s, size, color, wght=650):
    """A line in Archivo with its baseline at y."""
    d, _, _ = outline.outline(draw.FONTS / "Archivo.ttf", s, tracking=-6, wght=wght, wdth=100)
    return f'<path transform="translate({x} {y}) scale({size / 1000})" fill="{color}" d="{d}"/>'


def social(p):
    """Everything is sized for a thumbnail 300 px wide, where 1 px is 4.3 px here."""
    W, H, M = 1280, 640, 72
    ground, cream, recorded, cut = draw.SHOWN["dark"], job(p, "change.waiting"), job(p, "track.other"), job(p, "timeline.cut")
    out = [f'<rect width="{W}" height="{H}" fill="{ground}"/>', draw.inline(draw.BRAND / "mark" / "lockup.svg", M, 46, 86, cream)[0]]
    out.append(words(M - 5, 238, "Hand your agent the tape.", 95, cream))
    out.append(words(M - 1, 316, "Agentic audio mixing and editing", 55, cream, 500))

    a, b, x0, step = 444, 544, 136, 67 / 4                                      # the lines the two sides stand on; four columns a second, 16 s to the margin
    rect = lambda x, y, w, h, c: f'<rect x="{x:.2f}" y="{y:.2f}" width="{w:.2f}" height="{h:.2f}" fill="{c}" shape-rendering="crispEdges"/>'
    sound = lambda track, n, **k: wave.peaks(track, 0, n, n * 4, **k)
    c0, c1 = (int(s * 4) for s in wave.CUT)                                     # whole columns, as in the app

    def lane(values, y, color, gap, down=False):
        """Columns that stand on y, or hang from it, except those in the gap."""
        for i, v in enumerate(values):
            if i not in gap:
                h = max(6, round(v * 140))
                out.append(rect(x0 + i * step, y if down else y - h, step + .5, h, color))

    lane([max(v) for v in zip(*(sound(t, 16, ducked=False, mix_time=False) for t in ("host", "guest", "music")))], a, recorded, range(c0, c1))
    x, w = x0 + c0 * step, (c1 - c0) * step                                     # what was cut, hatched as in the app
    out.append(f'<clipPath id="cut"><rect x="{x + 6}" y="{a - 72}" width="{w - 12}" height="72"/></clipPath><g clip-path="url(#cut)" stroke="{cut}" stroke-width="6">'
               + "".join(f'<path d="M{x - 60 + i * 24} {a + 4}l80 -80"/>' for i in range(10)) + "</g>")
    lane([max(v) for v in zip(sound("host", 14), sound("guest", 14))], b, job(p, "track.voice"), (c0,))
    lane(sound("music", 14), b + 6, job(p, "track.music"), (c0,), down=True)
    out.append(rect(x + step / 2 - 4, a + 8, 8, b - a + 30, cut))               # the join on side B, with the agent's mark
    out.append(words(x + step + 3, a + 42, "1", 46, cut, 700))
    out += [words(M - 2, y, s, 60, cream) for y, s in ((a, "A"), (b, "B"))]
    path = HERE / "social.png"
    draw.raster(f'<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}">{"".join(out)}</svg>', W, H, path, 1)
    return path


def main():
    p = draw.load_tokens()
    for path, size, most in ((window(p, "dark"), None, 300), (window(p, "light"), None, 300), (social(p), (1280, 640), 1000)):
        got, kb = Image.open(path).size, path.stat().st_size / 1024
        if size and got != size or kb > most:
            sys.exit(f"{path}: {got[0]} x {got[1]} px, {kb:.0f} KB; it has to be {size or 'any size'} and at most {most} KB")
        print(f"{path.name}: {got[0]} x {got[1]} px, {kb:.0f} KB")


if __name__ == "__main__":
    main()
