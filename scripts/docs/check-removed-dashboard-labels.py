#!/usr/bin/env python3
"""Fail when a dashboard label removed in the diff is still named in docs.

From the delivery diff against the guardrails base (the merge-base of HEAD and
`CI_TEST_BASE`, so a base that moved on after the branch point adds nothing to
the diff, with the agent-main merge-base fallback `scripts/ci/ci-guardrails.sh`
uses), compare quoted multi-word labels in changed files under
`crates/orbit-web/assets/dashboard/**`, drop any label the changed files or
the dashboard still render, and
fail when the label is still present in current-state docs, the website or
shipped skills. A label counts only as a complete phrase at a word
boundary, so a longer word that merely contains it is not a mention while
punctuation next to a standalone label is. Removed, added and remaining
labels are read by one rule (`labels_in`), so a label that survives only in
a comment, a class list or a
property name is still a removal. JavaScript strings come from the parser Node
ships (`dashboard-js-strings.cjs`), never from a scan of the source text, so a
source the parser refuses fails the guard. A label used as the prefix
of a longer command inside inline or fenced code is not a label mention; an
exact code value and visible prose still count. Legitimate keeps are recorded
in `scripts/docs/removed-dashboard-labels-allowlist.json`; a `doc` of `*`
keeps an ordinary phrase everywhere. An entry is
judged only when this diff removes that same label: it is stale when the
named document no longer contains it. An earlier delivery's entry is left
alone, and a diff that removes no dashboard label does not judge the
allowlist.

A checkout that holds no merge-base with `CI_TEST_BASE` (a shallow clone without
the common ancestor) fails with an insufficient-history report before any removal
is scanned, rather than comparing from the base tip.
"""

import json
import os
from pathlib import Path
import re
import subprocess
import sys

from removal_diff_base import comparison_base


ROOT = Path(__file__).resolve().parents[2]
# An allowlist `doc` of `*` keeps a generic phrase in every document.
ANY_DOC = "*"
ALLOWLIST = ROOT / "scripts/docs/removed-dashboard-labels-allowlist.json"
DASHBOARD = "crates/orbit-web/assets/dashboard"
DOC_ROOTS = (
    "docs/design/user-interface",
    "website/src/content",
    "crates/orbit-core/assets/skills",
    "plugin/skills",
)
DOC_FILES = ("docs/agents/dashboard-map.md",)
QUOTED = re.compile(r'"([^"\n]+)"|\'([^\'\n]+)\'|`([^`\n]+)`')
# Characters that mark a quoted string as code, markup or a path rather than
# user-visible label text. `/`, `-`, `&`, `:`, `.` and `,` stay allowed so
# labels such as "Open / Recently closed" still match.
CODE_CHARS = set("{}<>()[]=;\\|@#$^*_+~")
# An HTML `class="…"` attribute: the run follows `class=` with no closing quote
# or tag boundary in between, so `class="a b" aria-label="c d"` leaves `c d` as copy.
HTML_CLASS_ATTR = re.compile(r"\bclass\s*=\s*[\"']?[^\"'<>]*$")
# CSS strings are visible copy only as `content:` values; grid-template-areas
# rows and font or attribute selectors name layout, not labels.
CSS_CONTENT = re.compile(r"\bcontent\s*:")
IDENTIFIER_WORD = re.compile(r"[a-z0-9_-]+")
# Keep checking exact code values, but ignore a label used as the prefix of a
# longer command inside Markdown code, such as `orbit host add`.
MARKDOWN_CODE_SPAN = re.compile(r"(?<!`)(?P<ticks>`+)(?!`)(?P<code>.*?)(?<!`)(?P=ticks)(?!`)")
MARKDOWN_FENCE_START = re.compile(r"^[ ]{0,3}(?P<marker>`{3,}|~{3,})")
MARKDOWN_FENCE_CLOSE = re.compile(r"^[ ]{0,3}(?P<marker>`{3,}|~{3,})[ ]*$")
CODE_PREFIX_SUFFIX = re.compile(r"\s+\S")
JS_STRINGS = Path(__file__).with_name("dashboard-js-strings.cjs")
COMMENT_BLOCKS = {
    ".css": ("/*", "*/"),
    ".html": ("<!--", "-->"),
}


def git(*arguments):
    return subprocess.run(
        ["git", "-C", str(ROOT), *arguments],
        env=dict(os.environ, GIT_OPTIONAL_LOCKS="0"),
        capture_output=True, text=True)


def text_or_none(text):
    """`text`, or None for a binary dashboard asset (a font, an image).

    Binary assets hold no labels. A NUL character marks one, as in Git's own
    check; the lenient decode keeps a stray invalid sequence from aborting a run.
    """
    return None if "\0" in text else text


def base_text(base, path):
    """The text of `path` at `base`, or None for a binary file."""
    result = subprocess.run(
        ["git", "-C", str(ROOT), "show", f"{base}:{path}"],
        env=dict(os.environ, GIT_OPTIONAL_LOCKS="0"), capture_output=True)
    if result.returncode:
        message = result.stderr.decode("utf-8", errors="replace").strip()
        raise ValueError(f"failed to read base path {path}: {message}")
    return text_or_none(result.stdout.decode("utf-8", errors="replace"))


def top_level_clause(text):
    # Text since the nearest `,` `;` or opening bracket outside any nested brackets.
    depth = 0
    for index in range(len(text) - 1, -1, -1):
        char = text[index]
        if char in ")]}":
            depth += 1
        elif char in "([{":
            if depth == 0:
                return text[index + 1:]
            depth -= 1
        elif char in ",;" and depth == 0:
            return text[index + 1:]
    return text


def label_or_none(value):
    """`value` as a label, or None when it is not user-visible label text."""
    label = " ".join(value.split())
    if len(label.split()) < 2 or not any(char.isalpha() for char in label):
        return None
    if CODE_CHARS.intersection(label) or "://" in label:
        return None
    return label


def labels_in(line, suffix):
    """The labels one comment-free line of a CSS, HTML or other text file quotes."""
    labels = set()
    for match in QUOTED.finditer(line):
        before = line[:match.start()]
        if suffix == ".css":
            if CSS_CONTENT.search(top_level_clause(before)) is None:
                continue
        elif HTML_CLASS_ATTR.search(before):
            continue
        labels.add(label_or_none(next(group for group in match.groups() if group is not None)))
    return labels - {None}


def removed_and_added_labels(base):
    result = git("diff", "--no-renames", "--name-only", "-z", base, "--", DASHBOARD)
    if result.returncode != 0:
        raise ValueError(f"git diff against {base} failed: {result.stderr.strip()}")
    old_sources = []
    new_sources = []
    for current_file in filter(None, result.stdout.split("\0")):
        entry = git("ls-tree", "--name-only", "-z", base, "--", current_file)
        if entry.returncode:
            raise ValueError(f"failed to inspect base path {current_file}: {entry.stderr.strip()}")
        if current_file in entry.stdout.split("\0"):
            old = base_text(base, current_file)
            if old is not None:
                old_sources.append((current_file, old))
        try:
            current = text_or_none((ROOT / current_file).read_text(errors="replace"))
        except FileNotFoundError:
            continue
        if current is not None:
            new_sources.append((current_file, current))
    labels = source_labels(old_sources + new_sources)
    removed = {}
    for (path, _), found in zip(old_sources, labels):
        for label in found:
            removed.setdefault(label, set()).add(path)
    added = set().union(*labels[len(old_sources):])
    return {label: files for label, files in removed.items() if label not in added}


def text_labels(text, suffix):
    """Read labels with comment state across an entire CSS, HTML or other text file."""
    comment = COMMENT_BLOCKS.get(suffix)
    labels = set()
    inside = False
    for line in text.splitlines():
        clean = []
        index = 0
        quote = None
        while index < len(line):
            if inside:
                closing = line.find(comment[1], index)
                if closing < 0:
                    break
                inside = False
                index = closing + len(comment[1])
            elif quote:
                char = line[index]
                clean.append(char)
                index += 1
                if char == "\\" and index < len(line):
                    clean.append(line[index])
                    index += 1
                elif char == quote:
                    quote = None
            elif comment and line.startswith(comment[0], index):
                inside = True
                index += len(comment[0])
                clean.append(" ")
            else:
                char = line[index]
                clean.append(char)
                index += 1
                if char in "\"'`":
                    quote = char
        labels |= labels_in("".join(clean), suffix)
    return labels


def javascript_labels(sources):
    """The label set of each `(path, text)` JavaScript source, parsed by one Node run."""
    if not sources:
        return []
    result = subprocess.run(
        ["node", "--expose-internals", str(JS_STRINGS)],
        input=json.dumps([{"path": path, "text": text} for path, text in sources]),
        capture_output=True, text=True, encoding="utf-8")
    if result.returncode:
        raise ValueError(f"cannot read dashboard JavaScript: {result.stderr.strip()}")
    found = []
    for strings in json.loads(result.stdout):
        labels = set()
        for value, role in strings:
            # A lowercase identifier run used as an object key is a property name.
            if role == "class" or (role == "key" and all(
                    IDENTIFIER_WORD.fullmatch(word) for word in value.split())):
                continue
            labels.add(label_or_none(value))
        found.append(labels - {None})
    return found


def source_labels(sources):
    """The label set of each `(path, text)` dashboard source, in order."""
    javascript = iter(javascript_labels(
        [source for source in sources if source[0].endswith(".js")]))
    return [next(javascript) if path.endswith(".js")
            else text_labels(text, os.path.splitext(path)[1])
            for path, text in sources]


def filter_still_present(removed):
    # A label removed from one dashboard file but still rendered elsewhere in
    # the worktree dashboard is not a removal: docs may name the remaining
    # instance.
    if not removed:
        return removed
    root = ROOT / DASHBOARD
    if not root.is_dir():
        return removed
    sources = []
    for path in sorted(root.rglob("*")):
        # A local `npm install` leaves packages the dashboard never serves.
        if not path.is_file() or "node_modules" in path.relative_to(root).parts:
            continue
        text = text_or_none(path.read_text(errors="replace"))
        if text is None:
            continue
        sources.append((path.relative_to(ROOT).as_posix(), text))
    remaining = set().union(*source_labels(sources))
    return {label: files for label, files in removed.items() if label not in remaining}


def doc_paths():
    paths = []
    for relative in DOC_ROOTS:
        root = ROOT / relative
        if root.is_dir():
            paths.extend(path for path in sorted(root.rglob("*")) if path.is_file())
    for relative in DOC_FILES:
        path = ROOT / relative
        if path.is_file():
            paths.append(path)
    return paths


def label_pattern(label):
    """A whole-label match at word boundaries on both sides.

    Neither neighbour may be a word character, so a longer word that
    merely contains the label does not count; whitespace, punctuation
    and the line edges are boundaries.
    """
    return re.compile(r"(?<!\w)" + re.escape(label) + r"(?!\w)")


def doc_hits(labels):
    hits = {label: [] for label in labels}
    patterns = {label: label_pattern(label) for label in labels}
    for path in doc_paths():
        relative = path.relative_to(ROOT).as_posix()
        lines = path.read_text(errors="replace").splitlines()
        fence = None
        for number, line in enumerate(lines, 1):
            closing = MARKDOWN_FENCE_CLOSE.match(line)
            if fence is not None:
                if (closing is not None
                        and closing.group("marker")[0] == fence[0]
                        and len(closing.group("marker")) >= fence[1]):
                    fence = None
                    continue
                fenced_code = True
            else:
                opening = MARKDOWN_FENCE_START.match(line)
                if opening is not None:
                    marker = opening.group("marker")
                    fence = (marker[0], len(marker))
                    continue
                fenced_code = False
            inline_spans = [(match.start(), match.end())
                            for match in MARKDOWN_CODE_SPAN.finditer(line)]
            for label, pattern in patterns.items():
                for occurrence in pattern.finditer(line):
                    code_suffix = None
                    if fenced_code:
                        code_suffix = line[occurrence.end():]
                    else:
                        for start, end in inline_spans:
                            if start <= occurrence.start() and occurrence.end() <= end:
                                code_suffix = line[occurrence.end():end]
                                break
                    if HTML_CLASS_ATTR.search(line[:occurrence.start()]) is not None:
                        continue
                    if (code_suffix is not None
                            and CODE_PREFIX_SUFFIX.match(code_suffix) is not None):
                        continue
                    hits[label].append((relative, number))
                    break
    return hits


def normalize_label(value):
    label = " ".join(str(value).split())
    if len(label) >= 2 and label[0] == label[-1] and label[0] in "\"'`":
        label = " ".join(label[1:-1].split())
    return label


def load_allowlist():
    entries = json.loads(ALLOWLIST.read_text())
    if not isinstance(entries, list):
        raise ValueError("allowlist must be a JSON list")
    allowlist = {}
    for entry in entries:
        if not isinstance(entry, dict):
            raise ValueError("each allowlist entry must be an object")
        label = normalize_label(entry["label"])
        doc = str(entry["doc"])
        if not str(entry["reason"]).strip():
            raise ValueError(f"allowlist entry for {label!r} in {doc} needs a reason")
        if (label, doc) in allowlist:
            raise ValueError(f"duplicate allowlist entry for {label!r} in {doc}")
        allowlist[(label, doc)] = entry["reason"]
    return allowlist


def main():
    try:
        allowlist = load_allowlist()
        base = comparison_base(git)
        removed = removed_and_added_labels(base)
        removed = filter_still_present(removed)
        if not removed:
            print("removed dashboard labels: no removed dashboard labels in the diff")
            return 0
        hits = doc_hits(removed)
        errors = []
        for label in sorted(removed):
            files = ", ".join(sorted(removed[label]))
            for doc, number in hits[label]:
                if (label, doc) not in allowlist and (label, ANY_DOC) not in allowlist:
                    errors.append(
                        f'removed dashboard label "{label}" (removed in {files}) '
                        f"still present in {doc}:{number}")
        # An earlier delivery's entry stays until this diff removes that same
        # label. It is stale only when this diff removes the label and the
        # named document no longer contains it. A diff that removes no
        # dashboard label returns above and does not judge the allowlist.
        hit_pairs = {(label, doc) for label, found in hits.items() for doc, _ in found}
        for label, doc in sorted(allowlist):
            if label not in removed:
                continue
            matched = (any(found == label for found, _ in hit_pairs) if doc == ANY_DOC
                       else (label, doc) in hit_pairs)
            if not matched:
                errors.append(
                    f'stale allowlist entry: "{label}" in {doc} no longer matches '
                    "a removed label and a doc line")
        if errors:
            print("\n".join(errors), file=sys.stderr)
            return 1
        print(f"removed dashboard labels: no stale references to {len(removed)} removed label(s)")
        return 0
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"removed dashboard labels: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
