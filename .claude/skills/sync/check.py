"""Compares what tapehand says about itself with the newest release. Changes only target/sync/, and fetches main and the release's tag.

    python .claude/skills/sync/check.py            every check
    python .claude/skills/sync/check.py docs page  only these

One line for each check: ok, DRIFT with what differs, or "couldn't", which proves nothing. "Look" is for a person to read. The exit code is
0 if all are ok, 1 if something differs, and 2 if nothing does but a check couldn't be made.
Needs gh (signed in) and, for "page", numpy; for "site", site/requirements.txt.
"""
import concurrent.futures
import hashlib
import html
import io
import json
import os
import pathlib
import platform
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import urllib.request
import zipfile

ROOT = pathlib.Path(__file__).resolve().parents[3]
WORK = ROOT / "target/sync"
REPO = "captured-ventures/tapehand"
SITE = "https://tapehand.sh"
# development.md is for people who change tapehand: it isn't on the site, and other tools' commands are in it
MANUAL = sorted(p for p in (ROOT / "docs").glob("*.md") if p.name not in ("README.md", "development.md"))


class Couldnt(Exception):
    pass


def run(*command, **more):
    done = subprocess.run([str(c) for c in command], cwd=more.pop("cwd", ROOT), capture_output=True, encoding="utf-8", errors="replace", **more)
    if done.returncode:
        raise Couldnt(f"{' '.join(map(str, command[:4]))}: {(done.stderr or done.stdout).strip()[-600:]}")
    return done.stdout


def text(path):
    return (ROOT / path).read_text(encoding="utf-8")


def look(what):
    print(f"Look   {what}")


def released():
    """The newest release: its tag and its notes."""
    return json.loads(run("gh", "release", "view", "-R", REPO, "--json", "tagName,body"))


def tags():
    """Every release, the newest first."""
    return [r["tagName"] for r in json.loads(run("gh", "release", "list", "-R", REPO, "--exclude-drafts", "--json", "tagName", "-L", "100"))]


def program(tag):
    """The released program for this computer, checked and unpacked in target/sync."""
    system = {"Windows": "windows-x64.zip", "Linux": "linux-x64.tar.gz", "Darwin": "macos-arm64.tar.gz"}[platform.system()]
    folder, name = WORK / tag, f"tapeh-{tag[1:]}-{system}"
    exe = folder / f"tapeh-{tag[1:]}-{system.split('.')[0]}" / ("tapeh.exe" if os.name == "nt" else "tapeh")
    if not exe.exists():
        shutil.rmtree(folder, ignore_errors=True)
        folder.mkdir(parents=True)
        run("gh", "release", "download", tag, "-R", REPO, "-p", name, "-p", "SHA256SUMS", "-D", folder)
        data = (folder / name).read_bytes()
        if f"{hashlib.sha256(data).hexdigest()}  {name}" not in (folder / "SHA256SUMS").read_text().splitlines():
            raise Couldnt(f"{name} doesn't have the checksum in SHA256SUMS")
        if name.endswith(".zip"):
            zipfile.ZipFile(io.BytesIO(data)).extractall(folder)
        else:
            tarfile.open(fileobj=io.BytesIO(data)).extractall(folder, filter="data")
    return exe


def helps(exe):
    """What --help says about every command: {("insert", "add"): text, ...}, and {(): text} for the program."""
    def below(said):
        listed = re.search(r"^Commands:\n(.*?)\n\n", said, re.S | re.M)
        return [c for c in re.findall(r"^  ([a-z][\w-]*)", listed[1], re.M) if c != "help"] if listed else []

    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        first = run(exe, "--help")
        top = below(first)
        said = {(): first} | {(c,): h for c, h in zip(top, pool.map(lambda c: run(exe, c, "--help"), top))}
        subs = [(*c, s) for c, h in said.items() if c for s in below(h)]
        return said | dict(zip(subs, pool.map(lambda c: run(exe, c[0], "x", c[1], "--help"), subs)))


# ---- The checks: each returns what differs ----

def version(tag):
    """Cargo.toml and main against the release."""
    if (own := re.search(r'^version = "(.+)"', text("Cargo.toml"), re.M)[1]) != tag[1:]:
        yield f"Cargo.toml says {own}, the newest release is {tag}: not released yet, or this checkout is old"
    run("git", "fetch", "-q", "origin", "main", "tag", tag)
    if ahead := run("git", "log", "--oneline", f"{tag}..origin/main", "--", "crates", "Cargo.lock").strip():
        yield "main has changes to the program that aren't released, so its docs may be ahead of the release:\n" + ahead


def changes(tag):
    """What the release before said differently in its help and its schemas."""
    every = tags()
    if tag == every[-1]:
        return
    before = every[every.index(tag) + 1]
    old, new = ({" ".join(("tapeh", *c)): h for c, h in helps(program(t)).items()} | {"tapeh schema": run(program(t), "schema")} for t in (before, tag))
    differ = sorted(c for c in old.keys() | new.keys() if old.get(c) != new.get(c))
    look(f"since {before}, help or schemas changed for: {', '.join(differ)}" if differ else f"no command, flag, default or report field has changed since {before}")
    if run("git", "diff", "--stat", before, tag, "--", "corpus/expected").strip():
        look(f"the reference mixes have changed since {before}: measure the levels in the README again")
    yield from ()


def docs(tag):
    """Every tapeh command and flag in the README and the manual exists, every command is in the manual, and so are the effects' parameters."""
    exe = program(tag)
    said = helps(exe)
    known = {c: ({s[1] for s in said if len(s) == 2 and s[:1] == c}, set(re.findall(r"(?<![\w-])--[a-z][\w-]*", h))) for c, h in said.items() if c}
    top, subs = {c[0] for c in known}, [c for c in known if len(c) == 2]
    flags = set().union(*(f for _, f in known.values()))
    theirs, wrong, manual, typed = set(), [], [], []

    def names(where, words, sure):
        """One command, without the word tapeh in front."""
        if not words or words[0] not in top:
            return [f"{where}: there is no `tapeh {words[0]}`"] if sure and words and re.fullmatch(r"[a-z][\w-]*", words[0]) else []
        command = (words[0], next((w for w in words[1:4] if w in known[words[0],][0]), None))
        command = command if command[1] else command[:1]
        have = known[command][1] if len(command) == 2 else known[command][1].union(*(known[c][1] for c in subs if c[0] == words[0]))
        return [f"{where}: `tapeh {' '.join(command)}` has no {f}" for w in words[1:] if (f := w.split("=")[0]).startswith("--") and len(f) > 2 and f not in have]

    for path in [ROOT / "README.md", *MANUAL]:
        name, md = path.relative_to(ROOT).as_posix(), path.read_text(encoding="utf-8")
        blocks = re.findall(r"^```(?:sh|powershell)\n(.*?)^```", md, re.S | re.M)
        lines = [re.sub(r"\s# .*", "", l) for b in blocks for l in b.replace("\\\n", " ").splitlines()]
        inline = [" ".join(c.split()) for c in re.findall(r"`([^`]+)`", re.sub(r"^```.*?^```", "", md, flags=re.S | re.M))]
        for line in lines:
            if part := re.search(r'(?:^|[|;] ?|"?--"? )tapeh ((?!--).*)', line):
                try:
                    words = shlex.split(re.split(r" [>|] |; ", part[1])[0])
                    wrong += names(name, words, True)
                    typed.append((name, words))
                except ValueError:
                    wrong.append(f"{name}: can't be typed like this: {line}")
            else:
                theirs |= set(re.findall(r"(?<![\w-])--[A-Za-z][\w-]*", line))
        for c in inline:
            words = c.removeprefix("tapeh ").split()
            if words[0] in top or (c.startswith("tapeh ") and words[0][0] not in "-<"):
                wrong += names(name, words, c.startswith("tapeh "))
            elif words[0].startswith("--"):
                if (f := words[0].split("=")[0]) not in flags | theirs | {"--", "--effort", "--version", "--help"}:
                    wrong.append(f"{name}: nothing has the flag {f}")
        if path in MANUAL:
            manual += lines + inline
        for flag, number in re.findall(r"`(?:tapeh \w+ )?(--[a-z-]+)`[^`.]{0,20}\(default (-?[\d.]+)", md):
            if real := set(re.findall(rf"{flag} <[^>]*>(?:(?!\n +(?:-\w, )?--).)*?\[default: ([^\]]+)\]", "\n".join(said.values()), re.S)):
                if float(number) not in {float(r) for r in real}:
                    wrong.append(f"{name}: the default of {flag} is {' or '.join(sorted(real))}, not {number}")
    code = "\n".join(manual)
    wrong += [f"the manual doesn't mention `tapeh {c}`" for c in sorted(top) if not re.search(rf"(?<![\w-]){c}(?![\w-])", code)]

    # The program is the best judge of an example. In an empty folder it gets as far as looking for the project, which is exit code 4. Code 2
    # says that it doesn't understand the line. Left out is what would start Claude, a server or a search for plugins, or waits for a pipe.
    empty = WORK / "empty"
    shutil.rmtree(empty, ignore_errors=True)
    empty.mkdir(parents=True)

    def understood(example):
        name, words = example
        if words[0] in ("auto", "eval", "mcp", "plugins", "init") or words[0] not in top or "-" in words:
            return []
        done = subprocess.run([str(exe), *words], cwd=empty, stdin=subprocess.DEVNULL, capture_output=True, encoding="utf-8", timeout=30)
        return [f"{name}: `tapeh {' '.join(words)}`: {' '.join((done.stderr or done.stdout).split())[:200]}"] if done.returncode == 2 else []

    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        wrong += [w for found in pool.map(understood, typed) for w in found]

    show = WORK / "sync.tapeh.json"
    show.unlink(missing_ok=True)
    run(exe, "init", show)
    run(exe, "bus", show, "add", "b")
    for kind, row in re.findall(r"^\| `(eq|compressor|reverb|delay)` \|[^|]*\|(.*)\|", text("docs/effects.md"), re.M):
        made = json.loads(run(exe, "insert", show, "add", "b", kind, "--bus", "--json", "--dry-run"))
        has, says = {p["id"] for p in made["report"]["params"]}, set(re.findall(r"`(\w+)`", row))
        # "bell1_q (also bell2, bell3)" stands for all three
        says = {p for s in says for p in ([s] if "bell" not in s else [re.sub(r"\d", n, s) for n in "123"] if "_" in s else [])}
        wrong += [f"docs/effects.md: {kind} has {p}, which isn't listed" for p in sorted(has - says)]
        wrong += [f"docs/effects.md: {kind} has no {p}" for p in sorted(says - has)]
    yield from dict.fromkeys(wrong)


def settings(_):
    """The environment variables that the docs and the code name."""
    files = [p for d in ("crates", "install") for p in (ROOT / d).rglob("*") if p.suffix in (".rs", ".sh", ".ps1") and not {"tests", "examples"} & set(p.parts)]
    code = "".join(p.read_text(encoding="utf-8", errors="replace") for p in files if not p.name.startswith("test."))
    told = set(re.findall(r"\bTAPEH_[A-Z_]+", "".join(p.read_text(encoding="utf-8") for p in [ROOT / "README.md", *MANUAL])))
    for name in sorted(told - set(re.findall(r"\bTAPEH_[A-Z_]+", code))):
        yield f"the docs name {name}, the code doesn't"
    for name in sorted(set(re.findall(r'"(TAPEH_[A-Z_]+)"', code)) - told):
        yield f"the code reads {name}, the docs don't say so"


def lists(_):
    """The README and the manual's first page list the same pages, and all there are."""
    first = dict(re.findall(r"^- \[([^\]]+)\]\(([\w-]+)\.md\)", text("docs/README.md"), re.M))
    readme = dict(re.findall(r"\[([^\]]+)\]\(docs/([\w-]+)\.md\)", text("README.md").split("The manual", 1)[-1].split("\n\n", 1)[0]))
    there = {p.stem for p in MANUAL}
    for name in sorted(there ^ set(first.values())):
        yield f"docs/{name}.md is {'missing from' if name in there else 'only in'} docs/README.md, so {'not on the site' if name in there else 'the site cannot be built'}"
    if first != readme:
        yield f"README.md and docs/README.md list other pages or call them something else: {sorted(set(first.items()) ^ set(readme.items()))}"


def page(tag):
    """The numbers, waveforms and installer texts on the first page of the site."""
    done = subprocess.run([sys.executable, "brand/tools/page.py", "--check", program(tag)], cwd=ROOT, capture_output=True, encoding="utf-8", env=os.environ | {"PYTHONIOENCODING": "utf-8"})
    if done.returncode:
        said = done.stderr.strip().splitlines()[-1]
        if not said.startswith("The page"):
            raise Couldnt(said)
        yield said
    shown = [html.unescape(re.sub(r"<[^>]+>", "", p)) for p in re.findall(r'<pre class="(?:unix|windows)"><code>(.*?)</code></pre>', text("brand/install/index.html"), re.S)]
    prints = re.split(r"^== .*==\n", text("brand/install/installer-output.txt"), flags=re.M)[1:3]
    for system, a, b in zip(("macOS and Linux", "Windows"), shown, prints, strict=True):
        if a.strip() != re.sub(r"tapeh-\d+\.\d+\.\d+-", "tapeh-<version>-", b).strip():
            yield f"what the installer prints on {system} isn't what brand/install/installer-output.txt says"


def numbers(tag):
    """Versions of tapehand in files where they get old. These hold history, drawings and test data, and may name any."""
    may = re.compile(r"docs/(specs|design)/|brand/(screens|tools/screens)/|brand/SOURCES\.md|brand/install/installer-output\.txt|install/test\.|Cargo\.|crates/|corpus/|\.github/|\.claude/")
    found = re.compile(rf"(?<![\d.])v?({'|'.join(re.escape(t[1:]) for t in tags())})(?![\d.]*\d)")
    for name in run("git", "ls-files").splitlines():
        if not may.match(name) and (ROOT / name).suffix not in (".png", ".svg", ".ink"):
            for i, line in enumerate((ROOT / name).read_text(encoding="utf-8", errors="replace").splitlines(), 1):
                if len(line) < 2000 and found.search(line):
                    yield f"{name}:{i}: {line.strip()[:120]}"


def site(tag):
    """tapehand.sh serves the page and the scripts on main, and the manual of the release (or of main, if somebody chose that)."""
    ask = urllib.request.Request(f"{SITE}/docs/", headers={"User-Agent": "tapehand-sync", "Accept": "text/html"})
    try:
        shown = re.search(r'name="tapehand-version" content="([^"]+)"', urllib.request.urlopen(ask, timeout=20).read().decode())[1]
    except Exception as e:
        raise Couldnt(f"{SITE}/docs/: {e}")
    if shown != tag[1:]:
        yield f"the manual on the site is for {shown}, the newest release is {tag}"
    git = shutil.which("git")
    sh = shutil.which("sh") or str(pathlib.Path(git).parents[1] / "bin/sh.exe")
    run("git", "fetch", "-q", "origin", "main", "tag", tag)
    said = ""
    for manual in (tag, "origin/main"):
        copy = WORK / "site"
        shutil.rmtree(copy, ignore_errors=True)
        for what in (["origin/main"], [tag, "Cargo.toml"], [manual, "docs"]):
            # as stored, without the line ends of Windows
            made = subprocess.run([git, "-c", "core.autocrlf=false", "-c", "core.eol=lf", "archive", *what], cwd=ROOT, capture_output=True, check=True).stdout
            tarfile.open(fileobj=io.BytesIO(made)).extractall(copy, filter="data")
        env = os.environ | {"PATH": os.pathsep.join([str(pathlib.Path(sys.executable).parent), os.environ["PATH"]]), "TRIES": "1", "PYTHONIOENCODING": "utf-8"}
        run(sh, "site/build.sh", cwd=copy, env=env)
        done = subprocess.run([sh, "site/check.sh", SITE], cwd=copy, env=env, capture_output=True, encoding="utf-8", errors="replace")
        if done.returncode == 0:
            newer = [f for f in run("git", "diff", "--name-only", tag, "origin/main", "--", "docs/*.md").split() if f.count("/") == 1 and "development" not in f]
            look(f"the site has the manual of {manual}" + (f", and main has changed {', '.join(newer)} since" if newer and manual == tag else ""))
            return
        said = said or done.stdout.strip().splitlines()[-1]
    yield f"it doesn't serve what main and the release have: {said}"


def about(_):
    """The About box on GitHub. Whether the description is still true is for a person to say."""
    box = json.loads(run("gh", "repo", "view", REPO, "--json", "description,homepageUrl,repositoryTopics"))
    if box["homepageUrl"].rstrip("/") != SITE:
        yield f"the About box links to {box['homepageUrl'] or 'nothing'}"
    if not box["description"]:
        yield "the About box has no description"
    look(f"the About box says {box['description']!r}, with the topics {' '.join(t['name'] for t in box['repositoryTopics'] or [])}")


def notes(tag, body):
    """The release notes were written for people, not only collected from the pull requests."""
    if re.match(r"\s*(## What's Changed|\*\*Full Changelog)", body):
        yield f"the notes of {tag} are only GitHub's list of pull requests"


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    checks = {f.__name__: f for f in (version, changes, docs, settings, lists, page, numbers, site, about, notes)}
    chosen = sys.argv[1:] or list(checks)
    if strange := set(chosen) - set(checks):
        sys.exit(f"There is no check {', '.join(strange)}. There are: {' '.join(checks)}")
    release = released()
    print(f"Against {release['tagName']}, the newest release\n")
    drift = missing = False
    for name in chosen:
        try:
            wrong = list(checks[name](release["tagName"], *([release["body"]] if name == "notes" else [])))
            print(f"{'DRIFT ' if wrong else 'ok    '} {name}", *(w.replace("\n", "\n         ") for w in wrong), sep="\n       - ")
            drift |= bool(wrong)
        except (Couldnt, subprocess.CalledProcessError, OSError) as e:
            missing = True
            print(f"couldn't {name}\n       - {e}")
    sys.exit(1 if drift else 2 if missing else 0)


if __name__ == "__main__":
    main()
