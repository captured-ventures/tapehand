"""Makes what the page for tapehand.sh carries inside itself, and writes it into brand/install/index.html: the two fonts, cut down to the
letters the site may use, and the waveforms of a real mix. It prints what tapehand measured, for the numbers in the page's text.

    python brand/tools/page.py path/to/tapeh Archivo.ttf MartianMono.ttf
    python brand/tools/page.py --check path/to/tapeh       writes nothing: does this tapeh still make what the page shows?

The fonts are the variable ones from github.com/google/fonts (ofl/archivo, ofl/martianmono). The manual's pages use them too:
site/manual.py takes them from here. Needs numpy, and for the fonts fonttools and brotli.
"""
import base64
import io
import json
import pathlib
import re
import subprocess
import sys
import tempfile
import wave

import numpy as np

ROOT = pathlib.Path(__file__).resolve().parents[2]
PAGE = ROOT / "brand/install/index.html"
LETTERS = "U+0020-007E,U+00A0,U+00A7,U+00B1,U+00B7,U+00D7,U+00E9,U+2013,U+2014,U+2018,U+2019,U+201C,U+201D,U+2026,U+2192,U+2212,U+2264,U+2265"
STEP = 1920  # samples in one point of a waveform: 40 ms


def font(path, axes, features):
    """The font with only LETTERS and these ranges of its axes, as WOFF2 in base64. It keeps its copyright and licence, as the OFL asks."""
    from fontTools import subset
    from fontTools.ttLib import TTFont
    from fontTools.varLib import instancer

    f, options = TTFont(path, recalcTimestamp=False), subset.Options()
    options.layout_features, options.hinting, options.name_IDs = features, False, [0, 1, 2, 13, 14]
    cut = subset.Subsetter(options)
    cut.populate(unicodes=subset.parse_unicodes(LETTERS))
    cut.subset(f)
    f.save(whole := io.BytesIO())
    whole.seek(0)
    f = instancer.instantiateVariableFont(TTFont(whole, recalcTimestamp=False), axes)
    f.flavor = "woff2"
    f.save(small := io.BytesIO())
    return base64.b64encode(small.getvalue()).decode()


def half(values):
    """The upper half of a waveform as an SVG path in whole numbers, one unit of x for each value."""
    out, last, flat = ["M0 0"], 0, 0
    for i, v in enumerate(values):
        d, last = v - last, v
        if i == 0:
            out.append(f"v{d}")
        elif d == 0:
            flat += 1
        else:
            out.append((f"h{flat}" if flat else "") + (f"l1 {d}" if d > 0 else f"l1{d}"))
            flat = 0
    return "".join(out) + f"h{flat + 1}V0z"


def mix(tapeh):
    """Runs the four steps on the podcast of the task podcast_music_bed. Returns the tracks as recorded and the music as it ends up, and what
    the page says about the mix."""
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as work:
        run = lambda *a: subprocess.run([tapeh, *map(str, a)], cwd=ROOT, check=True, capture_output=True, encoding="utf-8").stdout
        run("eval", "--dry-run", "--only", "podcast_music_bed", "--keep", "--work-dir", work)
        folder = pathlib.Path(work) / "podcast_music_bed"
        show = folder / "podcast_music_bed.tapeh.json"

        def measured(when):
            said = run("analyze", show, "--ducking").splitlines()
            said = [s for s in said if s.startswith(("master", "music under"))]
            print(when, *said, sep="\n  ")
            return "\n".join(said).replace("-", "\N{MINUS SIGN}")

        def rendered(*heard):
            """The project as it is now, with only these tracks."""
            project = json.loads(show.read_text(encoding="utf-8"))
            for track in project["tracks"]:
                track["mute"] = track["id"] not in heard
            (folder / "part.tapeh.json").write_text(json.dumps(project), encoding="utf-8")
            run("render", folder / "part.tapeh.json", "-o", "part.wav", "--format", "pcm16")
            with wave.open(str(folder / "part.wav")) as w:
                return np.frombuffer(w.readframes(w.getnframes()), "<i2").reshape(-1, w.getnchannels())[:, 0] / 32768

        measured("as recorded")
        tracks = {n: rendered(n) for n in ("host", "guest", "music")}
        run("edit", show, "cut", "6.55s", "8.55s")
        measured("1: the cut")
        run("duck", show, "music", "--by", "host,guest")
        down = re.search(r"down (\S+ dB)", measured("2: ducked"))[1]
        # What is left of the mix without the voices is the ducked music: muted voices would duck nothing.
        tracks["ducked"] = rendered("host", "guest", "music") - rendered("host", "guest")
        run("master", show, "--target-lufs", "-16", "--true-peak-dbtp", "-1")
        loud, peak = re.search(r"I (\S+ LUFS).*?TP +(\S+ dBTP)", measured("3: at -16 LUFS")).groups()
        return tracks, [f"Music {down} down", f"Mix at {loud}", f"True peak {peak}"]


def waves(tracks):
    parts = {n: x[:len(x) // STEP * STEP].reshape(-1, STEP) for n, x in tracks.items()}
    loudest = max(abs(parts[n]).max() for n in ("host", "guest"))
    out = []
    for n, p in parts.items():
        peak, mean = (half([round(100 * v / loudest) for v in x]) for x in (abs(p).max(1), np.sqrt((p ** 2).mean(1))))
        out.append(f'<g id="{n}" fill="currentColor"><path id="{n}-p" d="{peak}"/><path id="{n}-r" fill="#fff" fill-opacity=".38" d="{mean}"/>'
                   f'<use href="#{n}-p" transform="scale(1 -1)"/><use href="#{n}-r" transform="scale(1 -1)"/></g>')
    return "\n".join(out)


if __name__ == "__main__":
    if sys.argv[1] == "--check":
        tracks, says = mix(str(pathlib.Path(sys.argv[2]).resolve()))
        page = PAGE.read_text(encoding="utf-8")
        wrong = [s for s in says if s not in page] + ["the waveforms"] * (waves(tracks) not in page)
        sys.exit(f"The page doesn't have what this tapeh makes: {', '.join(wrong)}" if wrong else print("The page has what this tapeh makes."))
    tapeh, archivo, martian = sys.argv[1:]
    tapeh = str(pathlib.Path(tapeh).resolve())
    face = "@font-face {{ font-family: {}; {} src: url(data:font/woff2;base64,{}) format(\"woff2\"); }}".format
    tracks, says = mix(tapeh)
    made = {
        "fonts": face("Archivo", "font-weight: 400 700; font-stretch: 100% 125%;",
                      font(archivo, {"wght": (400, 700), "wdth": (100, 125)}, ["kern", "liga", "tnum", "ccmp", "locl", "mark", "mkmk"])) + "\n"
        + face('"Martian Mono"', "font-weight: 400 600;", font(martian, {"wght": (400, 600), "wdth": 87.5}, ["ccmp", "locl"])),
        "waveforms": waves(tracks),
    }
    page = PAGE.read_text(encoding="utf-8")
    for name, text in made.items():
        page, n = re.subn(rf"(made by brand/tools/page\.py: {name}.*\n)[\s\S]*?(?=^.*\bend\b.*$)", lambda m: m[1] + text + "\n", page, flags=re.M)
        assert n == 1, name
    PAGE.write_text(page, encoding="utf-8", newline="\n")
    print("Not on the page:", [s for s in says if s not in page] or "nothing")
    print(f"{PAGE}: {len(page) / 1000:.0f} kB, of it {sum(map(len, made.values())) / 1000:.0f} made here")
