"""Build the GitHub Pages site into a folder (default `_site`).

    pip install "markdown-it-py>=3,<5"
    python site/build.py [_site]

The landing page (site/index.html) and assets are copied as they are. The docs pages are
rendered from the repository's own markdown, so the site never drifts from the repo:
links between rendered files stay on the site, and links to anything else in the repo
point to GitHub.
"""

from __future__ import annotations

import html
import posixpath
import re
import shutil
import sys
from pathlib import Path

from markdown_it import MarkdownIt

ROOT = Path(__file__).resolve().parent.parent
SITE = ROOT / "site"
REPO = "https://github.com/vutran1710/agenz"

# (slug, nav title, source path, nav group). `index` is docs/index.html.
DOCS = [
    ("index", "Overview", "README.md", "Start"),
    ("agent-file", "Agent file reference", "docs/spec/agenz-v1.md", "Start"),
    ("test-format", "Test file format", "docs/design/06-test-format.md", "Start"),
    ("rust", "Rust", "docs/rust.md", "Use it"),
    ("python", "Python", "bindings/python/README.md", "Use it"),
    ("node", "Node.js", "bindings/node/README.md", "Use it"),
    ("web-fastapi", "FastAPI app", "examples/web/fastapi/README.md", "Use it"),
    ("web-axum", "axum app", "examples/web/axum/README.md", "Use it"),
    ("web-chat", "Chat demo", "examples/web/chat/README.md", "Use it"),
    ("protocols", "Server and protocols", "docs/design/04-protocols.md", "Use it"),
    ("architecture", "Architecture", "docs/design/01-architecture.md", "Project"),
    ("decisions", "Design decisions", "docs/design/05-decisions.md", "Project"),
    ("contributing", "Contributing", "CONTRIBUTING.md", "Project"),
    ("releasing", "Releasing", "docs/releasing.md", "Project"),
    ("changelog", "Changelog", "CHANGELOG.md", "Project"),
]
BY_SOURCE = {src: slug for slug, _, src, _ in DOCS}
TITLES = {slug: title for slug, title, _, _ in DOCS}

TABLE_SEP = re.compile(r"^\s*\|?\s*:?-{3,}:?\s*(\|\s*:?-{3,}:?\s*)*\|?\s*$")
HEADING = re.compile(r"<(h[2-4])>(.*?)</\1>", re.DOTALL)
HREF = re.compile(r'(href|src)="([^"]+)"')


def fix_tables(md: str) -> str:
    """Give pipe tables that lack one a header separator row (the spec was converted
    from a document whose tables had none), and a blank line before each table."""
    out: list[str] = []
    lines = md.split("\n")
    fence = False
    i = 0
    while i < len(lines):
        line = lines[i]
        if line.lstrip().startswith("```"):
            fence = not fence
        if not fence and line.lstrip().startswith("|") and (i == 0 or not lines[i - 1].lstrip().startswith("|")):
            if out and out[-1].strip():
                out.append("")
            out.append(line)
            nxt = lines[i + 1] if i + 1 < len(lines) else ""
            if not TABLE_SEP.match(nxt):
                cols = max(1, len(line.strip().strip("|").split("|")))
                out.append("|" + "---|" * cols)
            i += 1
            continue
        out.append(line)
        i += 1
    return "\n".join(out)


def slugify(text: str) -> str:
    text = re.sub(r"<[^>]+>", "", html.unescape(text)).lower()
    text = re.sub(r"[^\w\s-]", "", text)
    return re.sub(r"[\s_]+", "-", text).strip("-")


def anchor_headings(body: str) -> str:
    seen: dict[str, int] = {}

    def add(m: re.Match[str]) -> str:
        tag, inner = m.group(1), m.group(2)
        base = slugify(inner) or "section"
        n = seen.get(base, 0)
        seen[base] = n + 1
        hid = base if n == 0 else f"{base}-{n}"
        return f'<{tag} id="{hid}">{inner}<a class="headerlink" href="#{hid}" aria-label="Link to this section">#</a></{tag}>'

    return HEADING.sub(add, body)


def rewrite_links(body: str, source: str) -> str:
    base = posixpath.dirname(source)

    def fix(m: re.Match[str]) -> str:
        attr, url = m.group(1), html.unescape(m.group(2))
        if re.match(r"^[a-z][a-z0-9+.-]*:", url) or url.startswith(("#", "/")):
            return m.group(0)
        path, _, frag = url.partition("#")
        target = posixpath.normpath(posixpath.join(base, path)) if path else source
        frag = f"#{frag}" if frag else ""
        if target in BY_SOURCE:
            return f'{attr}="{BY_SOURCE[target]}.html{frag}"'
        on_disk = ROOT / target
        if not on_disk.exists():
            print(f"warning: {source}: link to missing {url}", file=sys.stderr)
        kind = "tree" if on_disk.is_dir() else "blob"
        return f'{attr}="{REPO}/{kind}/main/{target}{frag}"'

    return HREF.sub(fix, body)


TABLE = re.compile(r"<table>.*?</table>", re.S)
CODE = re.compile(r"<code>(.*?)</code>", re.S)
# Code in a table cell may break after punctuation, so narrow screens wrap
# `limits.step_timeout` at the dot instead of scrolling the table.
BREAK_AFTER = re.compile(r"([._/,(=|]|::|&lt;|&gt;)(?=\w|&lt;|\$|\{)|([a-z])(?=[A-Z][a-z])")


def wrap_tables(body: str) -> str:
    def soften(t: re.Match) -> str:
        def mark(m: re.Match) -> str:
            return (m.group(1) or m.group(2)) + "<wbr>"

        return CODE.sub(lambda c: "<code>" + BREAK_AFTER.sub(mark, c.group(1)) + "</code>", t.group(0))

    body = TABLE.sub(soften, body)
    return body.replace("<table>", '<div class="table-wrap"><table>').replace("</table>", "</table></div>")


def nav(current: str) -> str:
    groups: dict[str, list[str]] = {}
    for slug, title, _, group in DOCS:
        cur = ' aria-current="page"' if slug == current else ""
        groups.setdefault(group, []).append(f'<li><a href="{slug}.html"{cur}>{html.escape(title)}</a></li>')
    return "\n".join(f"<h2>{g}</h2>\n<ul>\n" + "\n".join(items) + "\n</ul>" for g, items in groups.items())


SITE_URL = "https://vutran1710.github.io/agenz/"

PAGE = """<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>{title} | Agenz</title>
  <meta name="description" content="Probably the easiest agent framework there is. Write a customer-facing agent as one YAML file; Agenz runs it exactly as written, inside your Rust, Python or Node app, or on its own as an HTTP server.">
  <meta property="og:type" content="website">
  <meta property="og:site_name" content="Agenz">
  <meta property="og:title" content="{title} | Agenz">
  <meta property="og:description" content="Probably the easiest agent framework there is. Write a customer-facing agent as one YAML file; Agenz runs it exactly as written, inside your Rust, Python or Node app, or on its own as an HTTP server.">
  <meta property="og:url" content="{url}">
  <meta property="og:image" content="https://vutran1710.github.io/agenz/assets/social.png">
  <meta property="og:image:width" content="2400">
  <meta property="og:image:height" content="1260">
  <meta property="og:image:alt" content="Agenz: a customer message, the agent's YAML steps and its graph, side by side">
  <meta name="twitter:card" content="summary_large_image">
  <link rel="icon" href="../assets/favicon.svg" type="image/svg+xml">
  <link rel="preconnect" href="https://fonts.googleapis.com">
  <link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
  <link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=Overpass:wght@400;600;800&family=Overpass+Mono:wght@400;600&display=swap">
  <link rel="stylesheet" href="../assets/style.css">
</head>
<body>
  <a class="skip" href="#main">Skip to content</a>
  <header class="bar">
    <a class="wordmark" href="../" aria-label="Agenz home">
      <img src="../assets/logo/agenz-logo.svg" alt="Agenz" width="90" height="30">
    </a>
    <nav aria-label="Site">
      <a href="index.html" aria-current="page">Docs</a>
      <a href="agent-file.html">Agent file</a>
      <a href="{repo}">GitHub</a>
    </nav>
  </header>
  <div class="docs">
    <nav class="docs-nav" aria-label="Documentation">
{nav}
    </nav>
    <main id="main" class="prose">
{body}
      <p class="source">This page is <a href="{repo}/blob/main/{source}">{source}</a> in the repository.</p>
    </main>
  </div>
  <footer class="foot">
    <p>Agenz is open source under the Apache License 2.0. <a href="{repo}">Source on GitHub</a>.</p>
  </footer>
</body>
</html>
"""


# The logo, badges and demo GIF at the top of a README are for GitHub and the package
# registries; a docs page has the site's own header instead.
REGISTRY_HEADER = re.compile(r"<!-- registry-header\b.*?<!-- /registry-header -->\n*", re.S)


def render(md: MarkdownIt, slug: str, source: str) -> str:
    text = fix_tables(REGISTRY_HEADER.sub("", (ROOT / source).read_text(encoding="utf-8")))
    body = md.render(text)
    if "<h1>" not in body:
        body = f"<h1>{html.escape(TITLES[slug])}</h1>\n{body}"
    body = wrap_tables(rewrite_links(anchor_headings(body), source))
    m = re.search(r"<h1>(.*?)</h1>", body, re.DOTALL)
    title = re.sub(r"<[^>]+>", "", m.group(1)) if m else slug
    return PAGE.format(title=html.escape(html.unescape(title)), url=SITE_URL + "docs/" + ("" if slug == "index" else f"{slug}.html"), nav=nav(slug), body=body, source=source, repo=REPO)


def main(out: Path) -> None:
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    shutil.copy(SITE / "index.html", out / "index.html")
    shutil.copytree(SITE / "assets", out / "assets")
    (out / "schema").mkdir()
    shutil.copy(ROOT / "schema" / "agenz-v1.schema.json", out / "schema" / "agenz-v1.schema.json")
    (out / ".nojekyll").write_text("")

    md = MarkdownIt("commonmark", {"html": False, "linkify": False, "typographer": False}).enable(["table", "strikethrough"])
    (out / "docs").mkdir()
    for slug, _, source, _ in DOCS:
        (out / "docs" / f"{slug}.html").write_text(render(md, slug, source), encoding="utf-8")
    print(f"built {len(DOCS)} docs pages into {out}")


if __name__ == "__main__":
    main(Path(sys.argv[1] if len(sys.argv) > 1 else ROOT / "_site").resolve())
