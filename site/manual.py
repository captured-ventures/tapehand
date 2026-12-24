"""Makes the manual for tapehand.sh/docs/ out of docs/*.md:   python site/manual.py   (site/build.sh does)

docs/README.md is its first page and says which pages there are, in which order. Links between them stay on the site; links to other files
go to GitHub. A link that leads nowhere stops it. Fonts, colours and the logo come from brand/, so they are the same as on the first page.
Needs markdown-it-py: pip install --require-hashes -r site/requirements.txt
"""
import base64
import html
import pathlib
import posixpath
import re
import sys

from markdown_it import MarkdownIt

ROOT = pathlib.Path(__file__).resolve().parents[1]
OUT = ROOT / "site/public"
REPO = "https://github.com/captured-ventures/tapehand"
MD = MarkdownIt("commonmark").enable("table")


def read(path):
    return (ROOT / path).read_text(encoding="utf-8")


def find(pattern, text, what):
    """The only match, because a second one or none means that the file has changed and this script hasn't."""
    found = re.findall(pattern, text, re.S | re.M)
    if len(found) != 1:
        sys.exit(f"site/manual.py looked for {what} and found {len(found)}")
    return found[0]


def plain(inline):
    return "".join(t.content for t in inline.children if t.type in ("text", "code_inline"))


class Page:
    """One .md file: its headings with their ids, which are GitHub's, so that a link works here and there."""

    def __init__(self, path):
        self.path, self.tokens = path, MD.parse(read(path))
        self.ids, self.sections, self.title = set(re.findall(r'<a id="([^"]+)"', read(path))), [], None
        for heading, inline in zip(self.tokens, self.tokens[1:]):
            if heading.type != "heading_open":
                continue
            text = plain(inline)
            name = slug = re.sub(r"[^\w\- ]", "", text.strip().lower()).replace(" ", "-")
            n = 0
            while name in self.ids:
                name = f"{slug}-{(n := n + 1)}"
            self.ids.add(name)
            if heading.tag == "h1" and not self.title:
                self.title = text
            else:
                heading.attrSet("id", name)
            if heading.tag == "h2":
                self.sections.append((name, text))


def address(name):
    return "/docs/" if name == "README" else f"/docs/{name}"


def resolve(page, link, pages, others):
    """Where a link in docs/ goes on the site."""
    if re.match(r"[a-z]+:", link):
        return link
    path, _, part = link.partition("#")
    target = posixpath.normpath(posixpath.join("docs", path)) if path else page.path
    if not (ROOT / target).exists():
        sys.exit(f"{page.path}: the link {link} leads to a file that isn't there")
    if target.endswith(".md"):
        there = next((p for p in pages.values() if p.path == target), None) or others.setdefault(target, Page(target))
        if part and part not in there.ids:
            sys.exit(f"{page.path}: the link {link} leads to a heading that isn't there")
    name = target.removeprefix("docs/").removesuffix(".md")
    part = f"#{part}" if part else ""
    if name in pages:
        return part if part and target == page.path else address(name) + part
    return f"{REPO}/{'tree' if (ROOT / target).is_dir() else 'blob'}/main/{target}{part}"


def code(token):
    """A block of code. What comes after a # in a shell is quieter than what is typed. Only one line on its own is broken when it is too
    long: in the others things stand below each other, so they scroll."""
    text = html.escape(token.content.rstrip("\n"), quote=False)
    if token.info in ("sh", "powershell"):
        text = re.sub(r"(^|(?<=\s))# .*$", lambda m: f"<i>{m[0]}</i>", text, flags=re.M)
    return f'<pre{" tabindex=0" if chr(10) in text else " class=one"}><code>{text}</code></pre>\n'


def word(token):
    """Code in a line. A short piece stays in one: a browser would break --help after the two dashes."""
    return f'<code{" class=whole" if len(token.content) <= 30 else ""}>{html.escape(token.content, quote=False)}</code>'


def body(page, pages, others):
    for token in page.tokens:
        for t in token.children or []:
            if t.type == "link_open":
                t.attrSet("href", resolve(page, t.attrGet("href"), pages, others))
    rules = MD.renderer.rules
    rules["fence"] = lambda tokens, i, *_: code(tokens[i])
    rules["code_inline"] = lambda tokens, i, *_: word(tokens[i])
    # wide tables scroll by themselves on a phone, also with the keyboard
    rules["table_open"] = lambda *_: '<div class="table" tabindex="0"><table>\n'
    rules["table_close"] = lambda *_: "</table></div>\n"
    return MD.renderer.render(page.tokens, MD.options, {})


def contents(index):
    """The groups of pages that docs/README.md lists: [(heading, [(name, label), ...]), ...]"""
    groups, heading = [], False
    for token in index.tokens:
        if token.type == "heading_open":
            heading = token.tag == "h2"
        elif token.type == "inline" and heading:
            groups.append((plain(token), []))
            heading = False
        elif token.type == "inline" and token.level > 1:
            link, label = token.children[0:2]
            groups[-1][1].append((link.attrGet("href").removesuffix(".md"), label.content))
    return groups


def main():
    first = read("brand/install/index.html")
    index = Page("docs/README.md")
    groups = contents(index)
    order = [entry for _, entries in groups for entry in entries]
    pages = {"README": index} | {name: Page(f"docs/{name}.md") for name, _ in order}
    others = {}
    version = find(r'^version = "([^"]+)"', read("Cargo.toml"), "the version")

    # what the pages share
    (OUT / "docs").mkdir(parents=True, exist_ok=True)
    (OUT / "assets").mkdir(exist_ok=True)

    fonts, preload = "", []
    for family, name in ("Archivo", "archivo"), ('"Martian Mono"', "martian-mono"):
        face, data = find(rf"^(@font-face {{ font-family: {family};.*?)url\(data:font/woff2;base64,([^)]+)\)", first, f"the font {family}")
        (OUT / f"assets/{name}.woff2").write_bytes(base64.b64decode(data))
        fonts += f'{face}url(/assets/{name}.woff2) format("woff2"); }}\n'
        preload.append(f'<link rel="preload" href="/assets/{name}.woff2" as="font" type="font/woff2" crossorigin>\n')
    colours = find(r"^:root \{.*?^\}\n@media \(prefers-color-scheme: light\) \{\n.*?^\}\n", first, "the colours")
    (OUT / "assets/manual.css").write_text(fonts + colours + read("site/manual.css"), encoding="utf-8", newline="\n")
    icon = find(r'^<link rel="icon"[^\n]+', first, "the icon")
    start, drawing = find(r"^(<svg [^>]*>)\n(?:<!--.*?-->\n)?(.*?)</svg>", read("brand/mark/lockup.svg"), "the logo")
    logo, again = f'{start}<g id="logo">{drawing.strip()}</g></svg>', f'{start}<use href="#logo"/></svg>'

    def listed(current):
        out = ""
        for heading, entries in groups:
            out += f"<h2>{html.escape(heading)}</h2>\n<ul>\n"
            for name, label in entries:
                here = name == current
                out += f'<li><a href="{address(name)}"{" aria-current=page" if here else ""}>{html.escape(label)}</a>'
                if here and pages[name].sections:
                    parts = "".join(f'<li><a href="#{i}">{html.escape(t)}</a></li>' for i, t in pages[name].sections)
                    out += f"\n<ul>{parts}</ul>"
                out += "</li>\n"
            out += "</ul>\n"
        return out

    known = {chr(c) for a, b in re.findall(r"U\+(\w+)(?:-(\w+))?", find(r'^LETTERS = "(.*?)"', read("brand/tools/page.py"), "the letters"))
             for c in range(int(a, 16), int(b or a, 16) + 1)} | {"\n"}
    for i, (name, page) in enumerate(pages.items()):
        if strange := set(read(page.path).replace("\r", "")) - known:
            print(f"Note: {page.path} has {' '.join(sorted(strange))}, which the site's fonts don't: add it to LETTERS in brand/tools/page.py")
        text = body(page, pages, others)
        if name == "README":  # the names of the pages on the left, what is in them on the right
            text = re.sub(r"(<li><a [^>]+>[^<]+</a>): (.)(.*?</li>)", lambda m: f"{m[1]} <span>{m[2].upper()}{m[3][:-5]}</span></li>", text, flags=re.S)
        about = "How to install and use tapehand, the command-line audio mixer for AI agents."
        if name != "README":
            about = find(rf"^- \[[^\]]+\]\({name}\.md\): (.*?)$", read(index.path).replace("\r", ""), f"the line about {name}")
            about = f"{page.title}. {about[0].upper()}{about[1:]}"
        near = ""
        if name != "README":
            for rel, step, word in ("prev", i - 2, "Before"), ("next", i, "Next"):
                if 0 <= step < len(order):
                    near += f'<a rel="{rel}" href="{address(order[step][0])}"><span>{word}</span> {html.escape(order[step][1])}</a>\n'
            near = f'<nav class="near" aria-label="Nearby pages">\n{near}</nav>\n'
        side = "" if name == "README" else f'''<nav class="side" aria-label="The manual">
<p class="for"><a href="/docs/">The manual</a> for {version}</p>
{listed(name)}</nav>
<details class="fold"><summary>All pages</summary>
<nav aria-label="The manual">
{listed(name)}</nav>
</details>
'''
        title = "tapehand manual" if name == "README" else f"{html.escape(page.title)} · tapehand manual"
        # the only sizes and places are in manual.css, and there are no scripts at all
        (OUT / "docs" / ("index.html" if name == "README" else f"{name}.html")).write_text(f'''<!DOCTYPE html>
<!-- Made by site/manual.py from {page.path}. Change that file, not this one. -->
<html lang="en-GB">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; font-src 'self'; style-src 'self'; base-uri 'none'; form-action 'none'">
<title>{title}</title>
<meta name="description" content="{html.escape(about)}">
<meta name="color-scheme" content="dark light">
<meta name="theme-color" content="#3fcfcf">
<meta name="tapehand-version" content="{version}">
<meta property="og:title" content="{title}">
<meta property="og:description" content="{html.escape(about)}">
<meta property="og:url" content="https://tapehand.sh{address(name)}">
<meta property="og:image" content="https://raw.githubusercontent.com/captured-ventures/tapehand/main/brand/readme/social.png">
<meta name="twitter:card" content="summary_large_image">
<link rel="canonical" href="https://tapehand.sh{address(name)}">
{icon}
{"".join(preload[:2 if "<code>" in text else 1])}<link rel="stylesheet" href="/assets/manual.css">
</head>
<body class="{"first" if name == "README" else "page"}">
<a class="skip" href="#text">Skip to the text</a>
<header>
<div class="wide">
<a class="home" href="/">{logo}</a>
<nav aria-label="tapehand">
<a href="/docs/"{" aria-current=page" if name == "README" else ""}>Manual</a>
<a href="{REPO}">GitHub</a>
</nav>
</div>
</header>
<div class="wide columns">
{side}<main id="text">
{text}{near}<p class="from">{f"This is the manual for tapehand {version}. " if name == "README" else ""}Something wrong or missing? <a href="{REPO}/issues">Tell us</a>, or change <a href="{REPO}/blob/main/{page.path}">{page.path}</a>.</p>
</main>
</div>
<footer>
<div class="wide">
{again}
<ul>
<li><a href="/">Install</a></li>
<li><a href="{REPO}">Source</a></li>
<li><a href="{REPO}/releases">Releases</a></li>
<li><a href="{REPO}/issues">Report a problem</a></li>
</ul>
<p>tapehand is under the MIT licence. Copyright Captured Ventures, LLC.</p>
</div>
</footer>
</body>
</html>
''', encoding="utf-8", newline="\n")
    print(f"The manual for {version}: {len(pages)} pages")


if __name__ == "__main__":
    main()
