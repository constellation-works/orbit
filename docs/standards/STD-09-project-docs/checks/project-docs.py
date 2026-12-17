#!/usr/bin/env python3
"""Warn where a repository's docs depart from STD-09's readable-docs rules.

Run from the repository root with no arguments, as check.sh runs it, it prints
one line for each rule it has warnings on, and exits 0 whatever it found:

    warning: STD-09 §R39: guides with text over the word caps: 8

It covers R31 to R36 and R39. A person may pass one argument:

    --list            print each page that has a warning, and what it is

It writes nothing. The contents lists R36 asks of records are written by
scripts/write-contents.py, a separate command that no check runs.

It exits 2 when it cannot run.
"""

from pathlib import Path, PurePosixPath
import os
import posixpath
import re
import sys

START = "docs/README.md"
LONG = 1200  # R36, in words as `wc -w` counts them
LINKS = 3  # R33
LISTED = 3  # R32, the guides that make a folder need a list
CAPS = {"paragraph": 80, "list item": 60, "table cell": 40}  # R39

# What each rule's count is a count of.
COUNTED = {
    31: "start pages missing, or linking no page",
    32: "folder lists missing, or leaving out a guide",
    33: "guides over three links from the start page, or a root README that does not link it",
    34: "guides naming no reader or no question",
    35: "guides with no text before their first section",
    36: "long pages without a full contents list",
    39: "guides with text over the word caps",
}

# The pages STD-09's "Applies to" calls records, by folder or frontmatter type.
RECORD_FOLDERS = ("docs/design/", "docs/principles/")
RECORD_NAMES = re.compile(r"^(lessons?|incidents?|rcas?|decisions?)$")
RECORD_TYPES = {"design", "decision", "principle", "lesson", "incident", "rca", "record"}
# The pages it calls neither: vendored, read by agents, or generated.
SKIP_FOLDERS = ("docs/standards/", "docs/agents/")
SKIP_NAMES = {"AGENTS.md", "CLAUDE.md", "GEMINI.md", "CODEX.md"}
GENERATED = re.compile(r"^(<!--\s*)?generated (by|from)\b", re.I | re.M)

FENCE = re.compile(r"^ {0,3}(`{3,}|~{3,})")
HEADING = re.compile(r"^ {0,3}(#{1,6})\s+(.*?)\s*#*\s*$")
ITEM = re.compile(r"^\s*(?:[-*+]|\d+[.)])\s+")
TABLE_RULE = re.compile(r"^\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?$")
LINK = re.compile(r"\]\(\s*<?([^)\s>]+)")
CONTENTS = {"contents", "on this page", "table of contents"}


class Page:
    """One Markdown page: its frontmatter, and its body with code left out."""

    def __init__(self, path, text):
        self.path = path
        self.text = text
        lines = text.split("\n")
        self.keys = {}
        self.start = 0
        if lines and lines[0].rstrip() == "---":
            for at, line in enumerate(lines[1:], 1):
                if line.rstrip() == "---":
                    self.start = at + 1
                    break
                key = re.match(r"^([A-Za-z_][\w-]*):[ \t]*(.*)$", line)
                if key:
                    self.keys[key.group(1)] = key.group(2).strip().strip("\"'")
        # (line number, text) of the body, without fenced code and comments.
        self.body = []
        fence = None
        comment = False
        for number, line in enumerate(lines[self.start :], self.start + 1):
            mark = FENCE.match(line)
            if fence:
                if mark and mark.group(1).startswith(fence) and line.strip() == mark.group(1):
                    fence = None
                continue
            if comment:
                comment = "-->" not in line
                continue
            if mark:
                fence = mark.group(1)
                self.body.append((number, ""))
                continue
            line = re.sub(r"<!--.*?-->", "", line)
            if "<!--" in line:
                line = line[: line.index("<!--")]
                comment = True
            self.body.append((number, line))

    def words(self):
        return len(self.text.split())

    def sections(self):
        """The (line number, title) of each `##` heading."""
        found = []
        for number, line in self.body:
            heading = HEADING.match(line)
            if heading and len(heading.group(1)) == 2:
                found.append((number, heading.group(2)))
        return found

    def opening(self):
        """The body lines above the first section that is not a contents list."""
        for number, title in self.sections():
            if title.lower() not in CONTENTS:
                return [(at, line) for at, line in self.body if at < number]
        return self.body

    def anchors(self):
        """The anchor of each `##` section, as GitHub makes it, in order."""
        seen = {}
        found = {}
        for number, line in self.body:
            heading = HEADING.match(line)
            if not heading:
                continue
            slug = anchor(heading.group(2))
            count = seen.get(slug, 0)
            seen[slug] = count + 1
            found[number] = f"{slug}-{count}" if count else slug
        return [(found[at], title) for at, title in self.sections() if title.lower() not in CONTENTS]

    def links(self):
        """The repository paths this page links, without their anchors."""
        found = set()
        for _, line in self.body:
            for target in LINK.findall(line):
                target = target.split("#")[0]
                if target and "://" not in target and not target.startswith(("/", "mailto:")):
                    found.add(posixpath.normpath(posixpath.join(posixpath.dirname(self.path), target)))
        return found


def anchor(title):
    """The anchor GitHub gives a heading."""
    title = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", title)
    title = re.sub(r"[`*]|</?[a-z][^>]*>", "", title).strip().lower()
    return re.sub(r"[^\w\- ]", "", title).replace(" ", "-")


def seen_words(text):
    """How many words of `text` a reader sees: an address is not one."""
    text = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", text)
    text = re.sub(r"!?\[([^\]]*)\]\[[^\]]*\]", r"\1", text)
    text = re.sub(r"<(https?://[^>]*)>|</?[A-Za-z][^>]*>", " ", text)
    return sum(1 for word in text.split() if re.search(r"\w", word))


def blocks(page):
    """Each paragraph, list item and table cell, as (line, kind, words)."""
    found = []
    held = []
    kind = None
    first = 0

    def flush():
        nonlocal held, kind
        if held:
            found.append((first, kind, seen_words(" ".join(held))))
        held, kind = [], None

    body = page.body
    for at, (number, raw) in enumerate(body):
        line = re.sub(r"^\s*(>\s?)+", "", raw)
        text = line.strip()
        following = re.sub(r"^\s*(>\s?)+", "", body[at + 1][1]).strip() if at + 1 < len(body) else ""
        if not text or HEADING.match(line):
            flush()
        elif "|" in text and (text.startswith("|") or TABLE_RULE.match(following) and "|" in following):
            flush()
            if not TABLE_RULE.match(text):
                for cell in re.split(r"(?<!\\)\|", text.strip("|")):
                    found.append((number, "table cell", seen_words(cell)))
        elif ITEM.match(line):
            flush()
            held, kind, first = [ITEM.sub("", line)], "list item", number
        else:
            if not held:
                kind, first = "paragraph", number
            held.append(text)
    flush()
    return found


def kind_of(page):
    """`guide`, `record` or None, as STD-09's "Applies to" sorts pages."""
    path = PurePosixPath(page.path)
    if page.path.startswith(SKIP_FOLDERS) or path.name in SKIP_NAMES or path.name == "README.md":
        return None
    if any(part.startswith(("_", ".")) for part in path.parts):
        return None
    if page.keys.get("type", "").lower() == "index" or GENERATED.search("\n".join(page.text.split("\n")[: page.start + 12])):
        return None
    if page.path.startswith(RECORD_FOLDERS) or any(RECORD_NAMES.match(part) for part in path.parts):
        return "record"
    if page.keys.get("type", "").lower() in RECORD_TYPES:
        return "record"
    return "guide"


def read_pages():
    """Every Markdown page under docs/, and the root README, by path."""
    pages = {}
    paths = sorted(Path("docs").rglob("*.md"))
    if Path("README.md").is_file():
        paths.append(Path("README.md"))
    for path in paths:
        if path.is_symlink() or not path.is_file() or path.as_posix().startswith("docs/standards/"):
            continue
        pages[path.as_posix()] = Page(path.as_posix(), path.read_text(encoding="utf-8", errors="replace"))
    return pages


def resolve(pages, target):
    """The page a link's path leads to: itself, or a folder's README."""
    if target in pages:
        return target
    folder = posixpath.join(target, "README.md")
    return folder if folder in pages else None


def needs_contents(page):
    """The sections a long page's contents list leaves out, or None."""
    anchors = [slug for slug, _ in page.anchors()]
    if page.words() <= LONG or not anchors:
        return None
    linked = set()
    for _, line in page.opening():
        linked.update(target[1:] for target in LINK.findall(line) if target.startswith("#"))
    return [slug for slug in anchors if slug not in linked] or None


def check(pages):
    """Every warning, as (rule, path, line or None, what)."""
    kinds = {path: kind_of(page) for path, page in pages.items()}
    guides = [path for path, kind in kinds.items() if kind == "guide"]
    found = []

    links = {path: {resolve(pages, target) for target in page.links()} - {None} for path, page in pages.items()}
    if guides and START not in pages:
        found.append((31, START, None, "the start page is missing"))
    elif guides and not links[START]:
        found.append((31, START, None, "the start page links no page"))

    folders = {}
    for path in guides:
        folders.setdefault(posixpath.dirname(path), []).append(path)
    for folder, held in sorted(folders.items()):
        # docs/ itself is listed by the start page, which R31 covers.
        if len(held) < LISTED or folder == "docs":
            continue
        listing = posixpath.join(folder, "README.md")
        if listing not in pages:
            found.append((32, listing, None, f"the list of the folder's {len(held)} guides is missing"))
            continue
        left = [posixpath.basename(path) for path in held if path not in links[listing]]
        if left:
            found.append((32, listing, None, f"it leaves out {', '.join(left)}"))

    if START in pages:
        if "README.md" in pages and START not in links["README.md"]:
            found.append((33, "README.md", None, f"it does not link {START}"))
        depth = {START: 0}
        queue = [START]
        for path in queue:
            for target in sorted(links[path]):
                if target not in depth:
                    depth[target] = depth[path] + 1
                    queue.append(target)
        for path in guides:
            if path not in depth:
                found.append((33, path, None, f"no links lead here from {START}"))
            elif depth[path] > LINKS:
                found.append((33, path, None, f"it is {depth[path]} links from {START}"))

    for path, page in pages.items():
        if kinds[path] == "guide":
            lacking = [key for key in ("reader", "question") if not page.keys.get(key)]
            if lacking:
                found.append((34, path, None, f"the frontmatter has no {' or '.join(lacking)}"))
            prose = [line for _, line in page.opening() if line.strip() and not HEADING.match(line)]
            if not any(seen_words(line) and not ITEM.match(line) for line in prose):
                found.append((35, path, None, "nothing before the first section answers the question"))
            over = [block for block in blocks(page) if block[2] > CAPS[block[1]]]
            if over:
                line, kind, words = max(over, key=lambda block: block[2] / CAPS[block[1]])
                count = "1 block" if len(over) == 1 else f"{len(over)} blocks"
                what = f"{count} over the caps; the longest for its kind is a {kind} of {words} words"
                found.append((39, path, line, what))
        if kinds[path]:
            left = needs_contents(page)
            if left:
                total = len(page.anchors())
                what = f"{page.words()} words, and its contents list links {total - len(left)} of {total} sections"
                found.append((36, path, None, what))
    return sorted(found, key=lambda warning: (warning[1], warning[0]))


def main(arguments):
    if arguments not in ([], ["--list"]):
        print("usage: project-docs.py [--list]", file=sys.stderr)
        return 2
    if not Path("docs").is_dir():
        return 0
    pages = read_pages()
    found = check(pages)
    if arguments == ["--list"]:
        for rule, path, line, what in found:
            where = f"{path}:{line}" if line else path
            print(f"warning: STD-09 §R{rule} {where}: {what}")
        return 0
    for rule, counted in COUNTED.items():
        count = sum(1 for warning in found if warning[0] == rule)
        if count:
            print(f"warning: STD-09 §R{rule}: {counted}: {count}")
    if found:
        script = os.path.relpath(os.path.realpath(sys.argv[0]))
        print("warning: STD-09: none of these fails the check, and a page you did not edit can wait.")
        print(f"warning: STD-09: to see the pages, run: python3 {script} --list")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except OSError as error:
        print(f"project-docs.py: cannot run: {error}", file=sys.stderr)
        sys.exit(2)
