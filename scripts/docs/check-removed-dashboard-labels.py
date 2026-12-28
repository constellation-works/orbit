#!/usr/bin/env python3
"""Fail when a dashboard label removed in the diff is still named in docs.

From the delivery diff against the guardrails base (the merge-base of HEAD and
`CI_TEST_BASE`, so a base that moved on after the branch point adds nothing to
the diff, with the agent-main merge-base fallback `scripts/ci/ci-guardrails.sh`
uses), compare quoted multi-word labels in changed files under
`crates/orbit-web/assets/dashboard/**`, drop any label the changed files or
the dashboard still render, and
fail when the label is still present in current-state docs, the website or
shipped skills. Removed, added and remaining labels are read by one rule
(`labels_in`), so a label that survives only in a comment, a class list or a
property name is still a removal. A label used as the prefix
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
# Declaration clause that holds a quoted run in JS or HTML: a `class`, `className`
# or `*Class` property (its value, or a ternary branch of it), or a `class=`
# attribute or `className =` assignment. A class list is never copy.
CLASS_SINK = re.compile(
    r"\b\w*?(?:[Cc]lass(?:es|Name|List)?|cls)\b[\"']?\s*(?::(?!:)|[+]?=(?!=))")
CLASS_CALL = re.compile(r"\bclassList\.\w+\(\s*$")
# An HTML `class="…"` attribute: the run follows `class=` with no closing quote
# or tag boundary in between, so `class="a b" aria-label="c d"` leaves `c d` as copy.
HTML_CLASS_ATTR = re.compile(r"\bclass\s*=\s*[\"']?[^\"'<>]*$")
# CSS strings are visible copy only as `content:` values; grid-template-areas
# rows and font or attribute selectors name layout, not labels.
CSS_CONTENT = re.compile(r"\bcontent\s*:")
PROPERTY_BEFORE = re.compile(r"[{,]\s*$")
PROPERTY_AFTER = re.compile(r"\s*:(?!:)")
IDENTIFIER_WORD = re.compile(r"[a-z0-9_-]+")
# Keep checking exact code values, but ignore a label used as the prefix of a
# longer command inside Markdown code, such as `orbit host add`.
MARKDOWN_CODE_SPAN = re.compile(r"(?<!`)(?P<ticks>`+)(?!`)(?P<code>.*?)(?<!`)(?P=ticks)(?!`)")
MARKDOWN_FENCE_START = re.compile(r"^[ ]{0,3}(?P<marker>`{3,}|~{3,})")
MARKDOWN_FENCE_CLOSE = re.compile(r"^[ ]{0,3}(?P<marker>`{3,}|~{3,})[ ]*$")
CODE_PREFIX_SUFFIX = re.compile(r"\s+\S")
COMMENT_ONLY_BLOCKS = {
    ".js": ("/*", "*/"),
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


def is_class_or_property(line, match, words, suffix):
    # Decided by where the run sits, not by its capitalization: lowercase copy
    # such as `text: "not probed"` is a visible label.
    before = line[:match.start()]
    if suffix == ".css":
        return CSS_CONTENT.search(top_level_clause(before)) is None
    if HTML_CLASS_ATTR.search(before):
        return True
    if suffix == ".html":
        return False
    if CLASS_SINK.search(top_level_clause(before)) or CLASS_CALL.search(before):
        return True
    # A lowercase identifier run used as an object key is a property name.
    return (PROPERTY_BEFORE.search(before) is not None
            and PROPERTY_AFTER.match(line, match.end()) is not None
            and all(IDENTIFIER_WORD.fullmatch(word) for word in words))


def labels_in(line, path=""):
    suffix = os.path.splitext(path)[1]
    stripped = line.lstrip()
    if suffix == ".js" and stripped.startswith("//"):
        return []
    comment = COMMENT_ONLY_BLOCKS.get(suffix)
    if comment is not None and stripped.startswith(comment[0]):
        closing = stripped.find(comment[1], len(comment[0]))
        if closing < 0 or not stripped[closing + len(comment[1]):].strip():
            return []
    labels = []
    for match in QUOTED.finditer(line):
        value = next(group for group in match.groups() if group is not None)
        label = " ".join(value.split())
        words = label.split()
        if len(words) < 2 or not any(char.isalpha() for char in label):
            continue
        if CODE_CHARS.intersection(label) or "${" in label or "://" in label:
            continue
        if is_class_or_property(line, match, words, suffix):
            continue
        labels.append(label)
    return labels


def removed_and_added_labels(base):
    result = git("diff", "--no-renames", "--name-only", "-z", base, "--", DASHBOARD)
    if result.returncode != 0:
        raise ValueError(f"git diff against {base} failed: {result.stderr.strip()}")
    removed = {}
    added = set()
    for current_file in filter(None, result.stdout.split("\0")):
        entry = git("ls-tree", "--name-only", "-z", base, "--", current_file)
        if entry.returncode:
            raise ValueError(f"failed to inspect base path {current_file}: {entry.stderr.strip()}")
        if current_file in entry.stdout.split("\0"):
            old = base_text(base, current_file)
            if old is not None:
                for label in file_labels(old, current_file):
                    removed.setdefault(label, set()).add(current_file)
        try:
            current = text_or_none((ROOT / current_file).read_text(errors="replace"))
        except FileNotFoundError:
            continue
        if current is not None:
            added.update(file_labels(current, current_file))
    return {label: files for label, files in removed.items() if label not in added}


# A `)` that closes the parenthesized header of a control statement is
# followed by a statement, so a slash there opens a regex literal. A `)` that
# closes any other parenthesized expression is a value, so a slash there
# divides.
CONTROL_PAREN_KEYWORDS = frozenset({"if", "for", "while", "with", "switch", "catch"})
# Keywords after which a slash opens a regex literal.
REGEX_KEYWORDS = frozenset({
    "return", "throw", "case", "yield", "await", "typeof", "void", "delete",
    "instanceof", "in", "of", "else", "do",
})
# Identifier code points outside the Unicode ID_Continue tables: `$` and the
# zero-width joiners.
IDENTIFIER_JOINERS = frozenset("$\u200c\u200d")
# ID_Continue code points excluded by Python's XID_Continue-based test.
IDENTIFIER_ID_CONTINUE_ONLY = frozenset(
    "\u037a"
    "\u30fb\u309b\u309c"
    "\ufc5e\ufc5f\ufc60\ufc61\ufc62\ufc63"
    "\ufdfa\ufdfb"
    "\ufe70\ufe72\ufe74\ufe76\ufe78\ufe7a\ufe7c\ufe7e"
    "\uff65"
)
# A `\u{...}` escape in source spells one identifier code point, so a keyword
# right after it is the tail of that identifier.
BRACED_ESCAPE_END = re.compile(r"\\u\{[0-9A-Fa-f]+\}$")


def continues_identifier(char):
    """Whether one code point can continue an ECMAScript identifier.

    Accept Python's XID_Continue code points, the ID_Continue-only code points
    U+037A, U+30FB, U+309B, U+309C, U+FC5E–U+FC63, U+FDFA, U+FDFB, U+FE70,
    U+FE72, U+FE74, U+FE76, U+FE78, U+FE7A, U+FE7C, U+FE7E and U+FF65, plus
    `$`, U+200C and U+200D.
    """
    return (len(char) == 1 and (char in IDENTIFIER_JOINERS
                                or char in IDENTIFIER_ID_CONTINUE_ONLY
                                or ("x" + char).isidentifier()))


def trailing_keyword(text, keywords):
    """The word in `keywords` that ends `text`, or None.

    A word after `.` or `?.` is a property name (`controls.do`), and a word
    inside a longer identifier (`$do`, `\u2118in`, `\\u{03b1}in`) is an identifier;
    neither is a keyword.
    """
    match = re.search(r"([A-Za-z_$][\w$]*)\s*$", text)
    if match is None or match.group(1) not in keywords:
        return None
    before = text[:match.start()]
    # The identifier before the keyword may end in any identifier code point,
    # or in a braced escape that spells one (`\u{03b1}`).
    if before and (continues_identifier(before[-1]) or BRACED_ESCAPE_END.search(before)):
        return None
    if re.search(r"\.\s*$", before):
        return None
    return match.group(1)


def _closes_control_header(before, initial_quote=None, initial_escape=False):
    """Whether `before` (rstripped) ends with a control-header `)`."""
    if not before.endswith(")"):
        return False
    stack = []
    quote = initial_quote
    escaped = initial_escape
    match_open = None
    cursor = 0
    while cursor < len(before):
        char = before[cursor]
        if quote is not None:
            if escaped:
                escaped = False
            elif char == "\\":
                escaped = True
            elif char == quote:
                quote = None
        elif char in "\"'`":
            quote = char
        elif char == "(":
            stack.append(cursor)
        elif char == ")":
            # The bounded buffer can start inside an earlier expression, so a
            # `)` with no opener is a truncated leftover, not a verdict.
            opened = stack.pop() if stack else None
            if cursor == len(before) - 1:
                match_open = opened
        cursor += 1
    if match_open is None:
        return False
    return trailing_keyword(before[:match_open], CONTROL_PAREN_KEYWORDS) is not None


def _quote_state_after(text, quote=None, escaped=False):
    """Return the string state after scanning `text` from the given state."""
    for char in text:
        if quote is not None:
            if escaped:
                escaped = False
            elif char == "\\":
                escaped = True
            elif char == quote:
                quote = None
        elif char in "\"'`":
            quote = char
    return quote, escaped


def javascript_regex_end(line, index, prefix, initial_quote=None, initial_escape=False):
    """Find a regex literal in an expression-start position, if complete."""
    before = prefix.rstrip()
    if before.endswith("++") or before.endswith("--"):
        # Postfix increment/decrement binds tighter than division: the slash
        # that follows divides, it never opens a regex literal.
        return None
    # A `break` or `continue` (with an optional label) ends its statement
    # when a line break follows it, so a slash opening the next line starts
    # a new statement and opens a regex literal. The clause check keeps a
    # member value such as `obj.break` dividing.
    clause = top_level_clause(before)
    is_asi_break = re.fullmatch(
        r"\s*(?:break|continue)(?:\s+[A-Za-z_$][\w$]*)?\s*", clause) is not None
    if (not is_asi_break and before and before[-1] not in "=(:,[!&|?{};+-*%^~<>"
            and trailing_keyword(before, REGEX_KEYWORDS) is None
            and not _closes_control_header(before, initial_quote, initial_escape)):
        return None
    in_class = False
    cursor = index + 1
    while cursor < len(line):
        char = line[cursor]
        if char == "\\":
            cursor += 2
            continue
        if char == "[":
            in_class = True
        elif char == "]":
            in_class = False
        elif char == "/" and not in_class:
            return cursor + 1
        cursor += 1
    return None


def file_labels(text, path):
    """Read labels with comment state across the entire source file."""
    comment = COMMENT_ONLY_BLOCKS.get(os.path.splitext(path)[1])
    labels = set()
    inside = False
    previous_code = ""
    previous_code_quote = None
    previous_code_escape = False
    continued_quote = None
    for line in text.splitlines():
        clean = []
        index = 0
        # A single- or double-quoted JavaScript string continues onto the next
        # line when its last character is an escaping backslash, so the next
        # line starts inside that string and a leading `//` is string content.
        quote = continued_quote
        continued_quote = None
        # The tail of a continued string has no opening delimiter on this
        # line, so a fresh quote scan would pair quotes nested inside it.
        # Blank it out of the label text, but keep it in the code state above.
        in_tail = quote is not None
        tail_end = 0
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
                elif char == "\\":
                    if path.endswith(".js") and quote in "\"'":
                        continued_quote = quote
                elif char == quote:
                    quote = None
                if in_tail:
                    tail_end = len(clean)
                    in_tail = quote is not None
            elif comment and line.startswith(comment[0], index):
                inside = True
                index += len(comment[0])
                clean.append(" ")
            elif path.endswith('.js') and line.startswith('//', index):
                break
            elif path.endswith('.js') and line[index] == '/':
                # The expression before this slash may start on an earlier line:
                # a control header's `)` can close here while its `(` opened on a
                # previous one. A slash opening the line continues the previous
                # line's expression: without a terminator it divides and never
                # opens a regex (e.g. `count` newline `/ 2;`). Only a file-leading
                # slash starts an expression.
                effective = previous_code + "\n" + ''.join(clean)
                end = javascript_regex_end(
                    line, index, effective, previous_code_quote, previous_code_escape)
                if end is not None:
                    # Regex content is neither a comment nor a visible label.
                    clean.append(' ')
                    index = end
                else:
                    clean.append('/')
                    index += 1
            else:
                char = line[index]
                clean.append(char)
                index += 1
                if char in "\"'`":
                    quote = char
        line_code = ''.join(clean)
        if line_code.strip():
            combined = previous_code + "\n" + line_code
            overflow = max(0, len(combined) - 2000)
            if overflow:
                previous_code_quote, previous_code_escape = _quote_state_after(
                    combined[:overflow], previous_code_quote, previous_code_escape)
                previous_code = combined[overflow:]
            else:
                previous_code = combined
        labels.update(labels_in(" " * tail_end + line_code[tail_end:], path))
    return labels


def filter_still_present(removed):
    # A label removed from one dashboard file but still rendered elsewhere in
    # the worktree dashboard is not a removal: docs may name the remaining
    # instance.
    if not removed:
        return removed
    root = ROOT / DASHBOARD
    if not root.is_dir():
        return removed
    remaining = set()
    for path in sorted(root.rglob("*")):
        if not path.is_file():
            continue
        text = text_or_none(path.read_text(errors="replace"))
        if text is None:
            continue
        remaining |= file_labels(text, path.relative_to(ROOT).as_posix())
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


def doc_hits(labels):
    hits = {label: [] for label in labels}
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
            for label in labels:
                for occurrence in re.finditer(re.escape(label), line):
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
