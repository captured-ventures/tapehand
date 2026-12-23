"""Checks and draws tapehand's brand files. Needs Python 3.11+, fontTools, Pillow and Chrome or Edge.

    python brand/tools/draw.py                         check everything, then draw everything
    python brand/tools/draw.py --check                 only check, in about a second
    python brand/tools/draw.py session-80x24 palette   only these: names of screens, "palette" or "mark"
    python brand/tools/draw.py --nocolor ...           also draw the screens without colour, into the scratch folder
    python brand/tools/draw.py --256 ...               also draw them in 256 colours, into the scratch folder

It reads
    brand/tokens.json                  every job's colour: true colour and 256 colours, on dark and on light, and its sign
    brand/screens/ink.json             one letter for each job, and for bold and reversed text
    brand/screens/NAME-80x24.txt       the exact characters of a screen; the size is in the name, and "ascii" if it is ASCII only
    brand/screens/NAME-80x24.ink       the same grid, one letter per cell, saying which colour the cell has
    brand/mark/                        the mark; see marks.py

and writes drawing-NAME-80x24-dark.png and -light.png next to the screens, brand/palette.png and brand/mark/sheet.png. It
stops with a message if a colour has too little contrast, or if a screen has the wrong size, a character that terminal fonts
lack, or no project, agent, requests or keys on it.

Text is drawn as outlines of Cascadia Mono (SIL Open Font License 1.1), which isn't in the repository. Put
CascadiaMono.ttf (github.com/google/fonts, ofl/cascadiamono) in target/brand/fonts, or set TAPEHAND_FONTS to its folder.
Temporary files go to target/brand, or to TAPEHAND_SCRATCH. Lines, blocks and braille are drawn as shapes, the way terminals do it.
"""
import base64
import json
import os
import pathlib
import re
import subprocess
import sys
import unicodedata
from concurrent.futures import ThreadPoolExecutor
from functools import lru_cache

from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer
from PIL import Image

BRAND = pathlib.Path(__file__).resolve().parents[1]
SCRATCH = pathlib.Path(os.environ.get("TAPEHAND_SCRATCH", BRAND.parent / "target/brand")).resolve()
FONTS = pathlib.Path(os.environ.get("TAPEHAND_FONTS", SCRATCH / "fonts")).resolve()
BROWSERS = ["C:/Program Files/Google/Chrome/Application/chrome.exe", "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
            "/usr/bin/google-chrome", "/usr/bin/chromium", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"]
GROUNDS = {"dark": ["#000000", "#1e1e1e"], "light": ["#ffffff", "#fdf6e3"]}   # the four backgrounds of the brief
SHOWN = {"dark": "#1e1e1e", "light": "#fdf6e3"}                              # the harder one of each pair
TEXT = {"dark": "#d4d4d4", "light": "#3b3a36"}                               # stands in for the terminal's own text colour
MIN = 4.5
W, H = 10, 22                                                                # one cell


class Bad(Exception):
    pass


# ---- contrast -------------------------------------------------------------------------------------------------------

def luminance(hex_):
    c = [int(hex_[i:i + 2], 16) / 255 for i in (1, 3, 5)]
    r, g, b = [v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4 for v in c]
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def contrast(a, b):
    hi, lo = sorted((luminance(a), luminance(b)), reverse=True)
    return (hi + 0.05) / (lo + 0.05)


def worst(hex_, mode):
    return min(contrast(hex_, g) for g in GROUNDS[mode])


# People who can't see red (protanopia) or green (deuteranopia): Machado, Oliveira and Fernandes 2009, full strength.
BLIND = {"protanopia": ((.152286, 1.052583, -.204868), (.114503, .786281, .099216), (-.003882, -.048116, 1.051998)),
         "deuteranopia": ((.367322, .860646, -.227968), (.280085, .672501, .047413), (-.011820, .042940, .968881))}


def lab(hex_, blind=None):
    c = [int(hex_[i:i + 2], 16) / 255 for i in (1, 3, 5)]
    c = [v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4 for v in c]
    if blind:
        c = [min(1, max(0, sum(m * v for m, v in zip(row, c)))) for row in BLIND[blind]]
    xyz = [sum(m * v for m, v in zip(row, c)) for row in ((.4124, .3576, .1805), (.2126, .7152, .0722), (.0193, .1192, .9505))]
    f = [t ** (1 / 3) if t > (6 / 29) ** 3 else t / (3 * (6 / 29) ** 2) + 4 / 29 for t in (v / n for v, n in zip(xyz, (.9505, 1, 1.089)))]
    return 116 * f[1] - 16, 500 * (f[0] - f[1]), 200 * (f[1] - f[2])


def ansi(n):
    """The colour of an index from 16 to 255, the same in every terminal."""
    if n >= 232:
        return "#" + f"{8 + 10 * (n - 232):02x}" * 3
    return "#" + "".join(f"{(0, 95, 135, 175, 215, 255)[(n - 16) // k % 6]:02x}" for k in (36, 6, 1))


def closest(p, jobs, colour=lambda v: v["hex"]):
    """The two most alike of these jobs to a person who can't see red or green: (CIE Lab distance, pair, background)."""
    return min((sum((a - b) ** 2 for a, b in zip(lab(colour(p["jobs"][x][m]), k), lab(colour(p["jobs"][y][m]), k))) ** .5, f"{x.split('.')[1]} and {y.split('.')[1]}", m)
               for i, x in enumerate(jobs) for y in jobs[i + 1:] for m in GROUNDS for k in BLIND)


# ---- glyphs ---------------------------------------------------------------------------------------------------------

@lru_cache
def font(bold=False):
    out = SCRATCH / f"cascadia-{700 if bold else 400}.ttf"
    if not out.exists():
        f = instancer.instantiateVariableFont(TTFont(FONTS / "CascadiaMono.ttf"), {"wght": 700 if bold else 400})
        f.save(out)
    return TTFont(out)


@lru_cache
def outline(ch, bold=False):
    f = font(bold)
    name = f.getBestCmap().get(ord(ch))
    if name is None:
        raise Bad(f"Cascadia Mono has no {ch!r} U+{ord(ch):04X}")
    pen = SVGPathPen(f.getGlyphSet(), ntos=lambda v: f"{v:.0f}")
    f.getGlyphSet()[name].draw(pen)
    return pen.getCommands()


def text(x, y, s, color, size=17.07, bold=False, step=None):
    """A line of text with its baseline at y. The advance of Cascadia Mono is 1200/2048 em."""
    k, step = size / 2048, step or size * 1200 / 2048
    return "".join(f'<path transform="translate({x + i * step:.2f} {y:.2f}) scale({k:.5f} {-k:.5f})" fill="{color}" d="{outline(c, bold)}"/>'
                   for i, c in enumerate(s) if c != " ")


def box_arms(ch):
    """The arms of a box-drawing character with their weight, from its Unicode name; None when it isn't a plain one."""
    name = unicodedata.name(ch, "")
    if not name.startswith("BOX DRAWINGS ") or any(w in name for w in ("DOUBLE", "DASH", "DIAGONAL", "ARC")):
        return None
    arms, weight = {}, None
    for part in name.removeprefix("BOX DRAWINGS ").split(" AND "):
        words = part.split()
        weight = next((w for w in words if w in ("LIGHT", "HEAVY")), weight)
        for w in words:
            for arm in {"HORIZONTAL": ("LEFT", "RIGHT"), "VERTICAL": ("UP", "DOWN")}.get(w, (w,)):
                if arm in ("LEFT", "RIGHT", "UP", "DOWN"):
                    arms[arm] = 4 if weight == "HEAVY" else 2
    return arms


QUADS = {"▖": "c", "▗": "d", "▘": "a", "▙": "acd", "▚": "ad", "▛": "abc", "▜": "abd", "▝": "b", "▞": "bc", "▟": "bcd"}


def cell(x, y, ch, color, bold):
    r = lambda a, b, w, h, o=1: f'<rect x="{x + a:g}" y="{y + b:g}" width="{w:g}" height="{h:g}" fill="{color}" shape-rendering="crispEdges"' + (f' fill-opacity="{o}"' if o < 1 else "") + "/>"
    n = ord(ch)
    if 0x2581 <= n <= 0x2588:
        h = round(H * (n - 0x2580) / 8)
        return r(0, H - h, W, h)
    if 0x2589 <= n <= 0x258F:
        return r(0, 0, W * (0x2590 - n) / 8, H)
    if ch in "▀▐▔▕░▒▓":
        return {"▀": lambda: r(0, 0, W, H / 2), "▐": lambda: r(W / 2, 0, W / 2, H), "▔": lambda: r(0, 0, W, 3), "▕": lambda: r(W - 1.25, 0, 1.25, H),
                "░": lambda: r(0, 0, W, H, .25), "▒": lambda: r(0, 0, W, H, .5), "▓": lambda: r(0, 0, W, H, .75)}[ch]()
    if ch in QUADS:
        return "".join(r(*{"a": (0, 0), "b": (W / 2, 0), "c": (0, H / 2), "d": (W / 2, H / 2)}[q], W / 2, H / 2) for q in QUADS[ch])
    if 0x2800 <= n <= 0x28FF:
        spots = [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (0, 3), (1, 3)]
        return "".join(f'<circle cx="{x + 2.7 + 4.6 * c:g}" cy="{y + 2.9 + 5.4 * l:g}" r="1.55" fill="{color}"/>'
                       for bit, (c, l) in enumerate(spots) if (n - 0x2800) >> bit & 1)
    cx, cy = W / 2, H / 2
    if arms := box_arms(ch):
        out = []
        for arm, t in arms.items():
            across = max([v for k, v in arms.items() if (k in ("UP", "DOWN")) != (arm in ("UP", "DOWN"))] or [0]) / 2
            out.append({"LEFT": lambda: r(0, cy - t / 2, cx + across, t), "RIGHT": lambda: r(cx - across, cy - t / 2, W - cx + across, t),
                        "UP": lambda: r(cx - t / 2, 0, t, cy + across), "DOWN": lambda: r(cx - t / 2, cy - across, t, H - cy + across)}[arm]())
        return "".join(out)
    line = lambda d, t=2: f'<path d="{d}" fill="none" stroke="{color}" stroke-width="{t}"/>'
    if ch in "╱╲╳":
        up, down = f"M{x} {y + H}L{x + W} {y}", f"M{x} {y}L{x + W} {y + H}"
        return line({"╱": up, "╲": down, "╳": up + down}[ch])
    if ch in "╭╮╯╰":
        sx, sy = {"╭": (1, 1), "╮": (-1, 1), "╯": (-1, -1), "╰": (1, -1)}[ch]
        return line(f"M{x + cx} {y + cy + sy * H / 2}V{y + cy + sy * 5}Q{x + cx} {y + cy} {x + cx + sx * 5} {y + cy}")
    name = unicodedata.name(ch, "")
    if name.startswith("BOX DRAWINGS") and "DASH" in name:
        t, k = (4 if "HEAVY" in name else 2), {"DOUBLE": 2, "TRIPLE": 3, "QUADRUPLE": 4}[name.split()[3]]
        if "HORIZONTAL" in name:
            return "".join(r(i * W / k + .7, cy - t / 2, W / k - 1.4, t) for i in range(k))
        return "".join(r(cx - t / 2, i * H / k + 1, t, H / k - 2) for i in range(k))
    return text(x, y + 16.4, ch, color, bold=bold)


# ---- files ----------------------------------------------------------------------------------------------------------

def grid(path, cols, rows, exact=True):
    lines = path.read_text(encoding="utf-8").removesuffix("\n").split("\n")
    if exact and len(lines) != rows or len(lines) > rows:
        raise Bad(f"{path}: {len(lines)} lines, not {rows}")
    for i, l in enumerate(lines, 1):
        if exact and len(l) != cols or len(l) > cols:
            raise Bad(f"{path}:{i}: {len(l)} cells, not {cols}: {l!r}")
    return lines


def check_chars(path, lines, ascii_only=False):
    """Every character is one cell wide, isn't drawn as an emoji, and is in fonts that terminals use."""
    used = {c for l in lines for c in l}
    fonts = {n: TTFont(p).getBestCmap() for n, p in {"Cascadia Mono": FONTS / "CascadiaMono.ttf", "DejaVu Sans Mono": FONTS / "dejavu/DejaVuSansMono.ttf",
                                                     "Consolas": pathlib.Path("C:/Windows/Fonts/consola.ttf")}.items() if p.exists()}
    for c in sorted(used):
        if ascii_only and not " " <= c <= "~":
            raise Bad(f"{path}: {c!r} isn't ASCII")
        if unicodedata.east_asian_width(c) in "WF" or unicodedata.combining(c) or c in "▶◀⏸⏹⏺⏯⏭⏮⚠✔✖☑♪♫":
            raise Bad(f"{path}: {c!r} U+{ord(c):04X} can be two cells wide or an emoji")
        missing = [n for n, m in fonts.items() if ord(c) not in m]
        if missing and not (0x2500 <= ord(c) <= 0x259F or 0x2800 <= ord(c) <= 0x28FF):   # lines, blocks, braille: the brief allows them
            raise Bad(f"{path}: {c!r} U+{ord(c):04X} isn't in {', '.join(missing)}")
    return used


JOBS = """track.voice track.music track.effects track.other
    timeline.playhead timeline.selection timeline.cut timeline.fade timeline.ducked
    meter.fine meter.close meter.over meter.target change.agent change.you change.waiting change.undone
    result.passed result.warning result.failed ui.quiet ui.border ui.focus ui.accent""".split()
NAMES = ["default"] + [b + n for b in ("", "bright ") for n in ("red", "green", "yellow", "blue", "magenta", "cyan")]    # no black, white or grey: a theme may give its background the same colour


def load_tokens():
    p = json.loads((BRAND / "tokens.json").read_text(encoding="utf-8"))
    if list(p["jobs"]) != JOBS:
        raise Bad(f"tokens.json: the jobs aren't the 24 of the brief: {set(p['jobs']) ^ set(JOBS) or 'another order'}")
    for job, v in p["jobs"].items():
        for mode in GROUNDS:
            t = v[mode]
            if not 16 <= t["ansi256"] <= 255:
                raise Bad(f"tokens.json: {job} {mode}: index {t['ansi256']} isn't from 16 to 255")
            if t["ansi16"] not in NAMES:
                raise Bad(f"tokens.json: {job} {mode}: {t['ansi16']!r} isn't one of {', '.join(NAMES)}")
            for what, c in (("hex", t["hex"]), ("ansi256", ansi(t["ansi256"]))):
                if (k := worst(c, mode)) < MIN:
                    raise Bad(f"tokens.json: {job} {what} {c} on {mode} has a contrast of {k:.2f}, less than {MIN}")
        if not v.get("sign") or not v.get("ascii") or not v["ascii"].isascii():
            raise Bad(f"tokens.json: {job} needs a sign and an ascii sign, or it says nothing without colour")
    p["ink"] = json.loads((BRAND / "screens/ink.json").read_text(encoding="utf-8"))
    for letter, a in p["ink"].items():
        if len(letter) != 1 or a.get("job", JOBS[0]) not in JOBS:
            raise Bad(f"ink.json: {letter!r}: {a}")
    return p


def raster(svg, w, h, out, scale=2, ground="transparent"):
    """A picture of an SVG, scale times its size. With at most 256 colours, which these drawings don't exceed by an amount anyone sees."""
    page = SCRATCH / f"{out.parent.name}-{out.stem}.html"
    page.write_text(f'<!doctype html><meta charset="utf-8"><style>html,body{{margin:0;background:{ground}}}svg{{display:block}}</style>{svg}', encoding="utf-8")
    exe = next(b for b in BROWSERS if pathlib.Path(b).exists())
    subprocess.run([exe, "--headless=new", "--disable-gpu", "--hide-scrollbars", "--no-first-run", f"--user-data-dir={SCRATCH / 'chrome' / (out.parent.name + '-' + out.stem)}",
                    f"--window-size={w},{h}", f"--force-device-scale-factor={scale}", "--default-background-color=00000000",
                    f"--screenshot={out}", page.as_uri()], check=True, capture_output=True, timeout=60)
    if ground == "transparent" and w > 200:
        Image.open(out).convert("RGB").quantize(256, dither=Image.Dither.NONE).save(out, optimize=True)


# ---- pictures -------------------------------------------------------------------------------------------------------

def check_frame(path, lines):
    """Every screen shows the project, whether an agent works, whether something waits, and the keys."""
    top, tabs, keys = lines[0], lines[1], lines[-1]
    for ok, what in ((top.startswith(" tapehand   ") and (".tapeh.json" in top or "no project" in top), "the project on line 1"),
                     (re.search(r"(connected, idle|working|not connected|no agent)", top), "on line 1 whether an agent is working"),
                     (all(f"{i} {n}" in tabs for i, n in enumerate(("Session", "Listen", "Agent", "Plugins", "Setup"), 1)), "the five screens on line 2"),
                     (re.search(r"(\d+ waiting for approval|nothing waits)", tabs), "on line 2 whether something waits for approval"),
                     ("? keys" in keys and "q quit" in keys, "the keys on the last line")):
        if not ok:
            raise Bad(f"{path}: doesn't show {what}")


def screen_names():
    return sorted(f.stem for f in (BRAND / "screens").glob("*.txt"))


def check_screen(name, p):
    size = re.search(r"-(\d+)x(\d+)$", name)
    if not size:
        raise Bad(f"screens/{name}.txt: the size isn't in the name")
    cols, rows = map(int, size.groups())
    path = BRAND / "screens" / f"{name}.txt"
    lines = grid(path, cols, rows)
    check_chars(path, lines, ascii_only="-ascii-" in name)
    check_frame(path, lines)
    inks = [l.ljust(cols) for l in grid(path.with_suffix(".ink"), cols, rows, exact=False)]
    inks += [" " * cols] * (rows - len(inks))
    for r, l in enumerate(inks):
        for c, i in enumerate(l):
            if i != " " and i not in p["ink"]:
                raise Bad(f"screens/{name}.ink:{r + 1}: {i!r} at column {c + 1} isn't in ink.json")
    return lines, inks


def screen(name, p, extra=()):
    lines, inks = check_screen(name, p)
    cols, rows = len(lines[0]), len(lines)
    known = {" ": {}, **p["ink"]}
    pad, w, h = 16, cols * W + 32, rows * H + 32
    jobs = []
    colourless = "-ascii-" in name                                   # how it looks in the plainest terminal: no colour, ASCII only
    for mode in ("dark", "light", *extra):
        m = "light" if mode.startswith("light") else "dark"
        ground, plain, out = SHOWN[m], TEXT[m], []
        for r, (l, k) in enumerate(zip(lines, inks)):
            for c, (ch, i) in enumerate(zip(l, k)):
                a, color = known[i], plain
                if a.get("job") and mode != "nocolor" and not colourless:
                    t = p["jobs"][a["job"]][m]
                    color = ansi(t["ansi256"]) if mode.endswith("256") else t["hex"]
                x, y = pad + c * W, pad + r * H
                if a.get("reverse"):
                    out.append(f'<rect x="{x}" y="{y}" width="{W}" height="{H}" fill="{color}"/>')
                    color = ground
                if ch != " ":
                    out.append(cell(x, y, ch, color, a.get("bold", False)))
        svg = f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" shape-rendering="auto"><rect width="{w}" height="{h}" fill="{ground}"/>{"".join(out)}</svg>'
        jobs.append((svg, w, h, (BRAND / "screens" if mode in GROUNDS else SCRATCH) / f"drawing-{name}-{mode}.png"))
    return jobs


def palette_sheet(p):
    """For each job on dark and on light: the sign in its colour, true colour, its contrast, 256 colours, and the name of the 16."""
    groups = {}
    for job, v in p["jobs"].items():
        groups.setdefault(job.split(".")[0], []).append((job.split(".", 1)[1], v))
    pw, row = 760, 25
    h = 74 + row * (len(p["jobs"]) + len(groups)) + 12 * len(groups)
    out = []
    for i, m in enumerate(GROUNDS):
        x, y, plain = i * pw + 24, 24, TEXT[m]
        out.append(f'<rect x="{i * pw}" width="{pw}" height="{h}" fill="{SHOWN[m]}"/>')
        for dx, label in ((0, f"on {m}"), (150, "sign"), (290, "true colour"), (430, "contrast"), (520, "256"), (610, "16")):
            out.append(text(x + dx, y + 17, label, plain, 13, True))
        y += row + 8
        for g, jobs in groups.items():
            out.append(text(x, y + 17, g, plain, 14, True))
            y += row
            for name, v in jobs:
                t, c256 = v[m], ansi(v[m]["ansi256"])
                sign = v["sign"] if len(v["sign"]) <= 12 else ""
                out.append(text(x + 14, y + 17, name, t["hex"], 14) + text(x + 150, y + 17, sign, t["hex"], 14, True))
                out.append(f'<rect x="{x + 290}" y="{y + 3}" width="34" height="18" fill="{t["hex"]}"/>' + text(x + 334, y + 17, t["hex"], plain, 13))
                out.append(text(x + 440, y + 17, f"{worst(t['hex'], m):4.1f}", plain, 13))
                out.append(f'<rect x="{x + 520}" y="{y + 3}" width="34" height="18" fill="{c256}"/>' + text(x + 562, y + 17, str(t["ansi256"]), plain, 13))
                out.append(text(x + 610, y + 17, t["ansi16"], plain, 13))
                y += row
            y += 12
    return [(f'<svg xmlns="http://www.w3.org/2000/svg" width="{2 * pw}" height="{h}">{"".join(out)}</svg>', 2 * pw, h, BRAND / "palette.png", 1.5)]


def inline(path, x, y, h, color):
    """An SVG file placed at a height; everything in it that says currentColor gets the colour."""
    s = path.read_text(encoding="utf-8")
    if "<text" in s or "font-family" in s:
        raise Bad(f"{path}: has text that isn't outlined")
    vb = [float(v) for v in re.search(r'viewBox="([^"]+)"', s)[1].split()]
    body = re.search(r"<svg[^>]*>(.*)</svg>", s, re.S)[1]
    k = h / vb[3]
    return f'<g color="{color}" fill="{color}" transform="translate({x} {y}) scale({k}) translate({-vb[0]} {-vb[1]})">{body}</g>', vb[2] * k


def mark_sheet():
    d = BRAND / "mark"
    uni, asc = (grid(d / n, 40, 5, exact=False) for n in ("mark.txt", "mark-ascii.txt"))
    check_chars(d / "mark.txt", uni)
    check_chars(d / "mark-ascii.txt", asc, ascii_only=True)
    pw, h, out, name_ink = 800, 580, [], {"dark": "#f7ecd2", "light": "#2a2722"}     # as in marks.py
    tiny = {m: SCRATCH / f"mark-16-{m}.png" for m in name_ink}      # real 16 x 16 pictures, enlarged 8 times below
    with ThreadPoolExecutor(2) as pool:
        list(pool.map(lambda m: raster(f'<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">{inline(d / "mark-16.svg", 0, 0, 16, name_ink[m])[0]}</svg>',
                                       16, 16, tiny[m], 1, SHOWN[m]), tiny))
    for i, m in enumerate(("dark", "light")):
        x0, ink = i * pw, name_ink[m]
        out.append(f'<rect x="{x0}" width="{pw}" height="{h}" fill="{SHOWN[m]}"/>')
        out.append(inline(d / "mark.svg", x0 + 48, 40, 200, ink)[0])
        g, w = inline(d / "lockup.svg", x0 + 340, 100, 72, ink)
        if w > 430:
            g, w = inline(d / "lockup.svg", x0 + 340, 100, 72 * 430 / w, ink)
        out.append(g)
        src = "data:image/png;base64," + base64.b64encode(tiny[m].read_bytes()).decode()
        out.append(f'<image href="{src}" x="{x0 + 48}" y="350" width="128" height="128" style="image-rendering:pixelated"/>')
        out.append(f'<image href="{src}" x="{x0 + 196}" y="462" width="16" height="16" style="image-rendering:pixelated"/>')
        out.append(text(x0 + 48, 512, "16 px, enlarged and real size", TEXT[m], 12))
        for lines, y, label in ((uni, 276, "terminal"), (asc, 432, "terminal, ASCII")):
            for r, l in enumerate(lines):
                out += [cell(x0 + 340 + c * W, y + r * H, ch, ink, False) for c, ch in enumerate(l) if ch != " "]
            out.append(text(x0 + 340, y - 8, label, TEXT[m], 12))
    return [(f'<svg xmlns="http://www.w3.org/2000/svg" width="{2 * pw}" height="{h}">{"".join(out)}</svg>', 2 * pw, h, d / "sheet.png", 1.5)]


def main(args):
    only = [a for a in args if not a.startswith("--")]
    if unknown := {a for a in args if a.startswith("--")} - {"--check", "--nocolor", "--256"}:
        sys.exit(f"{', '.join(unknown)}?\n\n{__doc__}")
    if not (FONTS / "CascadiaMono.ttf").exists():
        sys.exit(f"No CascadiaMono.ttf in {FONTS}: put it there, or set TAPEHAND_FONTS (see the top of this file)")
    SCRATCH.mkdir(parents=True, exist_ok=True)
    extra = ["nocolor"] * ("--nocolor" in args) + ["dark-256", "light-256"] * ("--256" in args)
    try:
        p = load_tokens()
        names = screen_names()
        if missing := set(only) - set(names) - {"palette", "mark"}:
            raise Bad(f"no screen {', '.join(missing)}; there are {', '.join(names)}, palette and mark")
        chosen = [n for n in names if not only or n in only]
        for n in chosen:
            check_screen(n, p)
        for what, of in (("hex", lambda t: t["hex"]), ("ansi256", lambda t: ansi(t["ansi256"]))):
            low = min((worst(of(v[m]), m), job, m) for job, v in p["jobs"].items() for m in GROUNDS)
            print(f"{what}: {len(p['jobs'])} jobs, lowest contrast {low[0]:.2f} ({low[1]}, {low[2]}); closest to someone who can't see red or green:")
            for g in ("track", "meter", "change", "result"):
                n, pair, m = closest(p, [j for j in p["jobs"] if j.startswith(g + ".")], of)
                print(f"  {g}: {pair} on {m}, distance {n:.0f}")
        print(f"{len(chosen)} screens: size, characters and frame are right")
        if "--check" in args:
            return
        jobs = [j for n in chosen for j in screen(n, p, extra)]
        jobs += palette_sheet(p) if not only or "palette" in only else []
        jobs += mark_sheet() if not only or "mark" in only else []
        with ThreadPoolExecutor(6) as pool:
            list(pool.map(lambda j: raster(*j), jobs))
        print("\n".join(str(j[3]) for j in jobs))
    except Bad as e:
        sys.exit(f"{e}")


if __name__ == "__main__":
    main(sys.argv[1:])
