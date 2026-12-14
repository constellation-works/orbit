#!/usr/bin/env python3
"""STD-12's Rust layout checks that stable rustfmt cannot make.

The canon's one copy of the checker. It is taken from rust-cli-template's
scripts/check-source-style.py and its scripts/source_style/ package (a8a86c0),
flattened to one file that loads only the Python standard library, with R12
brought to STD-12@11 (the test module after the `mod` block) and two readings
taken from Orbit's copy (c0aef09): R21's `cfg` variants of one type, and R27's
`cfg` read as a predicate, so `not(feature = "test-support")` is no test gate.
`check.sh` runs it as `python3 -I -B source_style.py` from the repository root, with no
arguments (canon format.md section 5).

It reads every tracked or new `.rs` file outside `target/`, apart from a file
whose leading comment block says `@generated`, which STD-12 exempts. It prints
one line per finding on stdout, `STD-12 §Rn <path>:<line>: <what>`, and exits 0
when clean, 1 with findings and 2 when it cannot run (it was given an argument,
the working directory is not a git checkout, or a file cannot be read as
UTF-8).

- R12: a blank line separates the module documentation (`//!`, `/*! */` and
  inner attributes) from what follows, the `mod` block and the use block from
  the items around them, each top-level item from the next, and each method
  of an `impl` (file-scope or in an inline module) from the member before and
  after it. Consecutive `mod x;` declarations are one block with no blank line
  inside it (STD-12@10). R20's test module, a `#[cfg(test)]` `mod x;`, may
  follow the block after one blank line and is then not part of it
  (STD-12@11); a further `#[cfg(test)]` declaration may join it with no blank
  line, and any other `mod x;` after it fails. An inline `mod x { ... }` is an
  item and ends the block. Doc comments, comments and attributes belong to the
  item they precede, and a comment inside a use block does not split it.
- R13: no line is longer than 100 characters, the width R11 and R13 fix;
  `rustfmt.toml` must not set `max_width` to anything else. A line that lies
  within one string literal (plain, byte, C or raw, maybe followed by the
  punctuation that closes its statement) or is one URL (`scheme://...`, bare,
  in `<...>` or after a comment marker) is exempt.
- R16: a `use` imports from one module: its brace group holds no `::`. A `use`
  is found after an attribute on the same line or after a block comment.
- R19: a `#[rustfmt::skip]` has a comment (`//` or `/* */`, not a doc comment)
  on the line before it.
- R21: a `struct`, `enum` or `union` is followed at once by its impl blocks:
  inherent impls, then impls of standard-library traits, then impls of any
  other trait, with no other item between the type and any of them. Read per
  scope (the file, or an inline `mod`), for the impls of the type's bare name.
  A name defined more than once in a scope (`cfg` variants) has each
  definition's own run, and an impl needs to follow one of them. An impl
  whose self type this scope does not define (`u32`, or a path such as
  `other_crate::Error`) belongs to the types of the scope that its trait's
  generics name (`impl From<Title> for String` belongs to `Title`), and to
  none otherwise. A trait is the standard library's when its path starts with
  `std`, `core` or `alloc`, or is the bare or `module::`-qualified name of a
  trait in STD_TRAITS.
- R22: the members of an inherent impl run in groups: associated consts and
  types; functions with no receiver, those returning `Self` (or the impl's
  type) first; `with_*` functions, whatever their receiver; `&self` methods;
  `&mut self` methods; `self` by value. Inside a group of functions, those
  with a `pub` visibility of any kind come before the private ones. Only the
  members of an impl written over several lines are read.
- R26: no path contains `super::super` (also `super::{super::...}`), read from
  the code with comments and string contents blanked.
- R27: the `use` items of a module scope (the file, or an inline `mod`) form
  four groups, each one run (no blank line inside it), separated from the next
  by a blank line, in this order: (1) imports from outside the crate, (2)
  imports from inside the crate (a path starting at `crate`, `super`, `self`
  or a child `mod` declared in the same scope), (3) re-exports (`pub use`
  with any visibility), (4) re-exports whose `#[cfg(...)]` names
  `feature = "test-support"` outside a `not(...)`, as in `any(test, feature =
  "test-support")`. A group may be absent. A group that runs into the next
  without a blank line, a group out of order and a group split by a blank
  line each fail. A `use` inside a function body is not read.

Known limits, left to review:
- R16 also reads a `use` written inside a macro's tokens (`stringify!`) as an
  import.
- R27 reads a `use` by its written path: a first segment that is neither a
  crate root (`crate`, `super`, `self`) nor a `mod` of the same scope is an
  outside import, so a path through a type or a `use`d alias is read as
  outside. A cfg attribute other than the test-support feature does not move
  an import into another group.
- R19 checks that the comment is there, not that it gives a real reason.
- R19 finds `rustfmt::skip` as written; a spelling with a comment inside the
  path (`#[rustfmt /* ... */ :: skip]`) is not found.
- R21 and R22 read an item by its written head, so an item a macro expands
  into is not seen, and a type alias or trait stands between nothing. A
  trait named like a standard one (a project `Error` trait) counts as the
  standard library's. R22 reads a method's receiver from its first parameter
  and a constructor from `Self` or the impl's type in the return type; a
  `Self` that only appears inside a larger type (`Vec<Self>`) counts too.
  Where a group holds both constructors and other functions, R22 puts
  constructors first and, inside each, `pub` before private.
"""

import os
import re
import subprocess
import sys


STANDARD = "STD-12"
GENERATED = "@generated"
WIDTH = 100


class CannotRun(Exception):
    """The check cannot run on this tree; the script exits 2."""


# The lexer every check reads: lines with brace depth, code and comments.


class Line:
    """One source line as the lexer saw it."""

    def __init__(self, text, start):
        self.text = text
        self.start = start  # offset of the line's first character in the file
        self.start_depth = 0  # brace depth before the line's first character
        self.end_depth = 0
        self.code = []  # the line with comments and literal contents blanked
        self.closes = []  # depths a `;` or a closing `}` on the line returns to
        self.comments = []  # (kind, text) of each comment piece on the line
        self.starts_in_comment = False

    @property
    def has_code(self):
        return "".join(self.code).strip() != ""

    @property
    def code_text(self):
        return "".join(self.code)

    def is_blank(self):
        return self.text.strip() == "" and not self.starts_in_comment


def lex(text):
    """Lines with brace depth, code, comments, and the literal tokens' spans."""
    lines = []
    offset = 0
    for raw in text.split("\n"):
        lines.append(Line(raw, offset))
        offset += len(raw) + 1
    line_of = []
    for index, line in enumerate(lines):
        line_of.extend([index] * (len(line.text) + 1))
    literals = []  # (start, end) offsets of every string literal token
    depth = 0
    pos = 0
    length = len(text)
    current = 0

    def emit(char, at):
        lines[line_of[at]].code.append(char)

    def advance_to(new_pos):
        nonlocal current
        while current + 1 < len(lines) and lines[current + 1].start <= new_pos:
            current += 1
            lines[current].start_depth = depth
            lines[current].end_depth = depth

    while pos < length:
        advance_to(pos)
        char = text[pos]
        nxt = text[pos + 1] if pos + 1 < length else ""
        if char == "\n":
            pos += 1
            continue
        if char == "/" and nxt == "/":
            end = text.find("\n", pos)
            end = length if end == -1 else end
            body = text[pos:end]
            if body.startswith("//!"):
                kind = "inner_doc"
            elif body.startswith("///") and not body.startswith("////"):
                kind = "outer_doc"
            else:
                kind = "line"
            lines[line_of[pos]].comments.append((kind, body))
            for at in range(pos, end):
                emit(" ", at)
            pos = end
            continue
        if char == "/" and nxt == "*":
            if text.startswith("/*!", pos):
                kind = "inner_doc"
            elif text.startswith("/**", pos) and not text.startswith("/**/", pos):
                kind = "outer_doc"
            else:
                kind = "block"
            level = 0
            scan = pos
            while scan < length:
                if text.startswith("/*", scan):
                    level += 1
                    scan += 2
                elif text.startswith("*/", scan):
                    level -= 1
                    scan += 2
                    if level == 0:
                        break
                else:
                    scan += 1
            for at in range(pos, scan):
                if text[at] != "\n":
                    emit(" ", at)
            first, last = line_of[pos], line_of[min(scan, length) - 1]
            for row in range(first, last + 1):
                low = max(pos, lines[row].start)
                high = min(scan, lines[row].start + len(lines[row].text))
                lines[row].comments.append((kind, text[low:high]))
                if row > first:
                    lines[row].starts_in_comment = True
            pos = scan
            continue
        boundary = pos == 0 or not (text[pos - 1].isalnum() or text[pos - 1] == "_")
        raw = re.match(r'(?:b|c)?r(#*)"', text[pos:]) if boundary else None
        if raw:
            hashes = raw.group(1)
            close = text.find('"' + hashes, pos + len(raw.group(0)))
            end = length if close == -1 else close + 1 + len(hashes)
            literals.append((pos, end))
            for at in range(pos, end):
                if text[at] != "\n":
                    emit('"' if at in (pos, end - 1) else " ", at)
            pos = end
            continue
        plain = re.match(r'(?:b|c)?"', text[pos:]) if boundary or char == '"' else None
        if plain:
            scan = pos + len(plain.group(0))
            while scan < length and text[scan] != '"':
                scan += 2 if text[scan] == "\\" else 1
            end = min(scan + 1, length)
            literals.append((pos, end))
            for at in range(pos, end):
                if text[at] != "\n":
                    emit('"' if at in (pos, end - 1) else " ", at)
            pos = end
            continue
        if char == "'" or (char == "b" and nxt == "'" and boundary):
            start = pos + (1 if char == "b" else 0)
            char_lit = re.match(
                r"'(\\(x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}|.)|[^\\'\n])'", text[start:]
            )
            if char_lit:
                end = start + len(char_lit.group(0))
                for at in range(pos, end):
                    emit(" ", at)
                pos = end
                continue
        if char in "{([":
            depth += 1
        elif char in "})]":
            depth -= 1
            if char == "}":
                lines[line_of[pos]].closes.append(depth)
        elif char == ";":
            lines[line_of[pos]].closes.append(depth)
        emit(char, pos)
        lines[line_of[pos]].end_depth = depth
        pos += 1
    advance_to(length)
    return lines, literals


def leading_comments_say_generated(lines):
    """True when a comment in the file's leading comment block says @generated."""
    for line in lines:
        if line.has_code:
            return False
        if any(GENERATED in body for _, body in line.comments):
            return True
    return False


# R12: blank lines between the module documentation, the mod and use blocks, items and methods.


FN_HEAD = re.compile(
    r"^(pub(\([^)]*\))?\s+)?((const|async|unsafe|default)\s+|extern\s+(\"[^\"]*\"\s+)?)*fn\b"
)
IMPL_HEAD = re.compile(r"^((unsafe|default)\s+)*impl\b")
MOD_HEAD = re.compile(r"^(pub(\([^)]*\))?\s+)?mod\s+(r#)?([A-Za-z_][A-Za-z0-9_]*)\s*([;{])")
TEST_CFG = re.compile(r"#\[\s*cfg\s*\(\s*test\s*\)\s*\]")
USE_HEAD = re.compile(r"^(pub(\([^)]*\))?\s+)?use\b")


def strip_attributes(code):
    """The code after any outer attributes that open the line."""
    rest = code.lstrip()
    while rest.startswith("#[") or rest.startswith("#!["):
        level = 0
        for at, char in enumerate(rest):
            if char == "[":
                level += 1
            elif char == "]":
                level -= 1
                if level == 0:
                    rest = rest[at + 1 :].lstrip()
                    break
        else:
            return ""
    return rest


def is_comment_only(line):
    return not line.has_code and not line.is_blank()


def attribute_end(lines, row):
    """The last line of an attribute that opens at `row` and spans lines."""
    depth = lines[row].start_depth
    while row < len(lines) - 1 and lines[row].end_depth > depth:
        row += 1
    return row


def module_header_end(lines):
    """The index past the module documentation and inner attributes, or 0."""
    row = 0
    last = -1
    while row < len(lines):
        line = lines[row]
        code = line.code_text.strip()
        if line.is_blank() or is_comment_only(line):
            if any(kind == "inner_doc" for kind, _ in line.comments):
                last = row
            row += 1
            continue
        if code.startswith("#!["):
            row = attribute_end(lines, row)
            last = row
            row += 1
            continue
        break
    return last + 1


def check_blank_lines(path, lines, report):
    begin = module_header_end(lines)
    if begin and begin < len(lines) and not lines[begin].is_blank():
        report(path, begin + 1, "R12", "no blank line after the module documentation")
    scan_units(path, lines, begin, len(lines), 0, "module", report)


def units(lines, begin, end, depth):
    """The items at `depth` in lines[begin:end]: (start row, head row, end row, head code)."""
    row = begin
    while row < end:
        line = lines[row]
        if line.is_blank():
            row += 1
            continue
        if line.start_depth != depth:
            row += 1
            continue
        if line.has_code and line.code_text.strip().startswith("}") and line.end_depth < depth:
            break
        unit_start = row
        head_row = None
        cursor = row
        while cursor < end:
            current = lines[cursor]
            if current.is_blank() and head_row is None:
                break
            if is_comment_only(current):
                cursor += 1
                continue
            stripped = strip_attributes(current.code_text)
            if stripped == "" and current.code_text.strip().startswith("#"):
                cursor = attribute_end(lines, cursor) + 1
                continue
            head_row = cursor
            break
        if head_row is None:
            row = cursor if cursor > row else row + 1
            continue
        head = strip_attributes(lines[head_row].code_text)
        unit_end = head_row
        while unit_end < end:
            current = lines[unit_end]
            if current.end_depth < depth:
                break
            if current.end_depth == depth and depth in current.closes:
                break
            unit_end += 1
        unit_end = min(unit_end, end - 1)
        yield unit_start, head_row, unit_end, head
        row = unit_end + 1


def scan_units(path, lines, begin, end, depth, mode, report):
    """The items at `depth` in lines[begin:end], in `mode` module, impl or nested."""
    previous = None
    for unit_start, head_row, unit_end, head in units(lines, begin, end, depth):
        declaration = MOD_HEAD.match(head)
        attributes = " ".join(line.code_text for line in lines[unit_start : head_row + 1])
        is_test = bool(TEST_CFG.search(attributes))
        if USE_HEAD.match(head):
            kind = "use"
        elif declaration and declaration.group(5) == ";":
            kind = "mod"
        elif mode == "impl" and FN_HEAD.match(head):
            kind = "method"
        else:
            kind = "item"
        if previous is not None:
            gap = lines[previous[1] + 1 : unit_start]
            blanks = sum(1 for between in gap if between.is_blank())
            if kind == "mod" and previous[0] in ("mod", "test-mod"):
                kind = check_mod_run(path, unit_start, previous[0], blanks, is_test, report)
            elif mode != "nested" and not blanks:
                report_missing_blank(path, unit_start, mode, previous[0], kind, report)
        if mode != "impl":
            body = body_range(lines, head_row, unit_end, depth)
            if body is not None and IMPL_HEAD.match(head):
                scan_units(path, lines, body[0], body[1], depth + 1, "impl", report)
            elif body is not None and declaration:
                scan_units(path, lines, body[0], body[1], depth + 1, "nested", report)
        previous = (kind, unit_end)


def check_mod_run(path, unit_start, before, blanks, is_test, report):
    """R12 for a `mod x;` after another: its kind, `mod` or `test-mod` (R20's test tail)."""
    if before == "test-mod":
        if is_test and not blanks:
            return "test-mod"
        report(path, unit_start + 1, "R12",
               "a mod declaration follows R20's test module; the test module ends the mod block")
        return "mod"
    if not blanks:
        return "mod"
    if blanks == 1 and is_test:
        return "test-mod"
    report(path, unit_start + 1, "R12", "blank line inside a run of mod declarations")
    return "mod"


def report_missing_blank(path, unit_start, mode, before, kind, report):
    """R12 for an item that follows the previous one with no blank line."""
    if kind == "use" and before == "use":
        return
    if mode == "impl" and "method" not in (before, kind):
        return
    if mode == "impl":
        where = "member of an impl"
    elif kind == "mod":
        where = "mod block"
    elif "use" in (kind, before):
        where = "use block"
    else:
        where = "top-level item"
    report(path, unit_start + 1, "R12", f"no blank line before this {where}")


def body_range(lines, head_row, unit_end, depth):
    """The rows inside the item's braces, when its body spans lines."""
    for row in range(head_row, unit_end + 1):
        if lines[row].end_depth == depth + 1 and "{" in lines[row].code_text:
            return (row + 1, unit_end + 1) if row < unit_end else None
    return None


# R13: no line is longer than the width STD-12 fixes.


URL = re.compile(r"^(//[/!]?|/\*[*!]?|\*)?\s*<?[A-Za-z][A-Za-z0-9+.-]*://\S+?>?[.,;:)]*(\s*\*/)?$")


def within_one_literal(line, literals):
    """True when the line's text lies inside one string literal token."""
    text = line.text
    first = len(text) - len(text.lstrip())
    last = len(text.rstrip())
    tail = text[:last].rstrip(",;)")
    low, high = line.start + first, line.start + len(tail)
    if high <= low:
        return False
    return any(start <= low and high <= end for start, end in literals)


def check_width(path, lines, literals, report):
    for row, line in enumerate(lines, 1):
        if len(line.text) <= WIDTH:
            continue
        if within_one_literal(line, literals):
            continue
        if URL.match(line.text.strip()):
            continue
        report(path, row, "R13", f"{len(line.text)} characters, over {WIDTH}")


def check_configured_width(report):
    """R13 on `rustfmt.toml`: a `max_width` other than the width R11 fixes."""
    if not os.path.exists("rustfmt.toml"):
        return
    with open("rustfmt.toml", encoding="utf-8") as handle:
        for row, raw in enumerate(handle, 1):
            found = re.match(r"\s*max_width\s*=\s*(\S+)", raw)
            if found and found.group(1) != str(WIDTH):
                report("rustfmt.toml", row, "R13",
                       f"max_width is {found.group(1)}; STD-12 R11 fixes it at {WIDTH}")


# R16: a `use` imports from one module. R27: `use` items form four groups, in order.


USE_START = re.compile(r"(?:^|(?<=[;{}\]]))\s*(?:pub(?:\([^)]*\))?\s+)?use\s")
PUB_USE = re.compile(r"^pub\b")
CFG_TOKEN = re.compile(
    r"(?P<string>\"(?:\\.|[^\"\\])*\")|(?P<comment>//[^\n]*|/\*.*?\*/)"
    r"|(?P<word>[A-Za-z_][A-Za-z0-9_]*)|(?P<punct>[#\[\]()=,])",
    re.DOTALL,
)
TEST_FEATURE = ("=", "feature", '"test-support"')
INSIDE_ROOTS = ("crate", "super", "self")

# The four groups of R27, in the order they must appear.
USE_GROUPS = ("outside-crate", "inside-crate", "re-export", "test-support re-export")
USE_ORDER = "outside the crate, inside the crate, re-exports, test-support re-exports"


def check_use_modules(path, lines, report):
    for row, line in enumerate(lines):
        code = line.code_text
        for found in USE_START.finditer(code):
            statement = code[found.end() :]
            cursor = row
            while ";" not in statement and cursor + 1 < len(lines):
                cursor += 1
                statement += " " + lines[cursor].code_text
            statement = statement.split(";", 1)[0]
            brace = statement.find("{")
            if brace != -1 and "::" in statement[brace:]:
                report(path, row + 1, "R16", "a use brace group holds a path; one use per module")


def check_use_order(path, lines, begin, end, depth, report):
    """R27 over the `use` items of one module scope, then of each inline module in it."""
    found = list(units(lines, begin, end, depth))
    children = set()
    for _, _, _, head in found:
        declaration = MOD_HEAD.match(head)
        if declaration:
            children.add(declaration.group(4))
    previous = None  # (group, last row)
    for unit_start, head_row, unit_end, head in found:
        declaration = MOD_HEAD.match(head)
        if declaration and declaration.group(5) == "{":
            for row in range(head_row, unit_end + 1):
                if lines[row].end_depth == depth + 1 and "{" in lines[row].code_text:
                    check_use_order(path, lines, row + 1, unit_end + 1, depth + 1, report)
                    break
            continue
        if not USE_HEAD.match(head):
            continue
        group = use_group(lines, unit_start, head_row, head, children)
        if previous is not None:
            check_use_pair(path, lines, previous, (group, unit_start), report)
        previous = (group, unit_end)


def check_use_pair(path, lines, previous, current, report):
    before, last = previous
    group, row = current
    separated = any(between.is_blank() for between in lines[last + 1 : row])
    if group < before:
        message = (
            f"{USE_GROUPS[group]} import follows {USE_GROUPS[before]} imports; "
            f"the groups run {USE_ORDER}"
        )
    elif group > before and not separated:
        message = (
            f"{USE_GROUPS[before]} and {USE_GROUPS[group]} imports share a run; "
            "separate each group with a blank line"
        )
    elif group == before and separated:
        message = f"{USE_GROUPS[group]} imports are split by a blank line; one group is one run"
    else:
        return
    report(path, row + 1, "R27", message)


def use_group(lines, unit_start, head_row, head, children):
    """The R27 group index of the `use` item whose head sits on `head_row`."""
    attributes = "\n".join(line.text for line in lines[unit_start : head_row + 1])
    if PUB_USE.match(head):
        return 3 if requires_test_support(attributes) else 2
    path = USE_HEAD.sub("", head, count=1).strip().lstrip(":")
    first = re.match(r"[A-Za-z_][A-Za-z0-9_]*|r#[A-Za-z_][A-Za-z0-9_]*", path)
    root = first.group(0) if first else ""
    inside = root in INSIDE_ROOTS or root in children
    return 1 if inside and not head.lstrip().startswith("use ::") else 0


def requires_test_support(text):
    """True when an outer `#[cfg(...)]` in `text` gates on `feature = "test-support"`."""
    tokens = [
        found.group(0) for found in CFG_TOKEN.finditer(text) if found.lastgroup != "comment"
    ]
    for at in range(len(tokens) - 3):
        if tokens[at : at + 4] == ["#", "[", "cfg", "("]:
            predicate, _ = parse_cfg(tokens, at + 4)
            if predicate is not None and names_test_support(predicate, True):
                return True
    return False


def parse_cfg(tokens, at):
    """One cfg predicate starting at tokens[at], and the index past it; (None, at) if malformed."""
    if at >= len(tokens) or not re.match(r"[A-Za-z_]", tokens[at]):
        return None, at
    name = tokens[at]
    after = tokens[at + 1] if at + 1 < len(tokens) else ""
    if after == "=" and at + 2 < len(tokens):
        return ("=", name, tokens[at + 2]), at + 3
    if after != "(":
        return (name,), at + 1
    children = []
    at += 2
    while at < len(tokens) and tokens[at] != ")":
        child, at = parse_cfg(tokens, at)
        if child is None:
            return None, at
        children.append(child)
        if at < len(tokens) and tokens[at] == ",":
            at += 1
    return (name, children), at + 1


def names_test_support(predicate, positive):
    """True when `predicate` names `feature = "test-support"` outside a `not(...)`."""
    if predicate == TEST_FEATURE:
        return positive
    if len(predicate) != 2 or not isinstance(predicate[1], list):
        return False
    name, children = predicate
    if name == "not":
        positive = not positive
    return any(names_test_support(child, positive) for child in children)


# R19: a `#[rustfmt::skip]` has a comment before it.


def check_skips(path, lines, report):
    for row, line in enumerate(lines):
        if "rustfmt::skip" not in line.code_text:
            continue
        before = lines[row - 1] if row > 0 else None
        reason = before is not None and not before.has_code and any(
            kind in ("line", "block") for kind, _ in before.comments
        )
        if not reason:
            report(path, row + 1, "R19",
                   "rustfmt::skip needs a comment on the line before saying why")


# R21 and R22: a type's impls follow it in order, and an inherent impl's members run in groups.


STD_TRAITS = {
    "AsMut", "AsRef", "Borrow", "BorrowMut", "Clone", "Copy", "Debug", "Default",
    "Deref", "DerefMut", "Display", "Drop", "Eq", "Error", "Extend", "From",
    "FromIterator", "FromStr", "Hash", "Index", "IndexMut", "Into", "IntoIterator",
    "Iterator", "Ord", "PartialEq", "PartialOrd", "Send", "Sync", "ToOwned",
    "ToString", "TryFrom", "TryInto", "Unpin", "Add", "Sub", "Mul", "Div", "Neg",
    "Not", "Rem", "AddAssign", "SubAssign", "MulAssign", "DivAssign", "BitAnd",
    "BitOr", "BitXor", "Shl", "Shr", "Read", "Write", "Seek", "BufRead", "Future",
    "Termination", "Pointer", "LowerHex", "UpperHex", "Binary", "Octal",
}
VIS = r"(?:pub(?:\s*\([^)]*\))?\s+)?"
TYPE_HEAD = re.compile(r"^" + VIS + r"(struct|enum|union)\s+(?:r#)?([A-Za-z_][A-Za-z0-9_]*)")
CONST_HEAD = re.compile(r"^" + VIS + r"(const|static)\b")
ASSOC_TYPE_HEAD = re.compile(r"^" + VIS + r"(?:default\s+)?type\b")
FN_NAME = re.compile(r"\bfn\s+(?:r#)?([A-Za-z_][A-Za-z0-9_]*)")
VISIBLE = re.compile(r"^pub\b(?!\s*\(\s*(?:self|in\s+self)\s*\))")


class Item:
    """One item at a scope: its kind, name, header text and rows."""

    def __init__(self, kind, name, head, header, start, head_row, end):
        self.kind = kind
        self.name = name
        self.head = head  # the item's head with its attributes stripped
        self.header = header  # the head up to the first `{` or `;`
        self.start = start  # first row, doc comment and attributes included
        self.head_row = head_row
        self.end = end  # last row


def item_kind(head):
    """The item's kind and name, from the head with attributes stripped."""
    declared = MOD_HEAD.match(head)
    if declared:
        return "mod", declared.group(4)
    if USE_HEAD.match(head):
        return "use", None
    if FN_HEAD.match(head):
        found = FN_NAME.search(head)
        return "fn", found.group(1) if found else None
    if IMPL_HEAD.match(head):
        return "impl", None
    type_def = TYPE_HEAD.match(head)
    if type_def:
        return type_def.group(1), type_def.group(2)
    if CONST_HEAD.match(head):
        return "const", None
    if ASSOC_TYPE_HEAD.match(head):
        return "type", None
    return "other", None


def parse_items(lines, begin, end, depth):
    """The items at `depth` in lines[begin:end], in source order."""
    items = []
    row = begin
    while row < end:
        line = lines[row]
        if line.is_blank() or line.start_depth != depth:
            row += 1
            continue
        if line.has_code and line.code_text.strip().startswith("}") and line.end_depth < depth:
            break
        head_row = None
        cursor = row
        while cursor < end:
            current = lines[cursor]
            if current.is_blank():
                cursor += 1
                continue
            if is_comment_only(current):
                cursor += 1
                continue
            stripped = strip_attributes(current.code_text)
            if stripped == "" and current.code_text.strip().startswith("#"):
                cursor = attribute_end(lines, cursor) + 1
                continue
            head_row = cursor
            break
        if head_row is None:
            break
        head = strip_attributes(lines[head_row].code_text)
        unit_end = head_row
        while unit_end < end:
            current = lines[unit_end]
            if current.end_depth < depth:
                break
            if current.end_depth == depth and depth in current.closes:
                break
            unit_end += 1
        unit_end = min(unit_end, end - 1)
        header = head
        cursor = head_row
        while not re.search(r"[{;]", header) and cursor < unit_end:
            cursor += 1
            header += " " + lines[cursor].code_text.strip()
        header = re.split(r"[{;]", header, maxsplit=1)[0].strip()
        kind, name = item_kind(head)
        items.append(Item(kind, name, head, header, row, head_row, unit_end))
        row = unit_end + 1
    return items


def body_rows(lines, item, depth):
    """The rows (begin, end) inside the item's braces, when they span lines."""
    found = body_range(lines, item.head_row, item.end, depth)
    if found is None:
        return None
    return found[0], item.end


def angle_end(text, start):
    """The index just past the `>` that closes the `<` at text[start]."""
    level = 0
    flat = text.replace("->", "--")
    for at in range(start, len(flat)):
        if flat[at] == "<":
            level += 1
        elif flat[at] == ">":
            level -= 1
            if level == 0:
                return at + 1
    return len(text)


def impl_target(header):
    """(trait path or None, self-type name or None) of an impl's header."""
    text = re.sub(r"^(?:(?:unsafe|default)\s+)*impl\b\s*", "", header)
    if text.startswith("<"):
        text = text[angle_end(text, 0) :].lstrip()
    text = re.split(r"\bwhere\b", text, maxsplit=1)[0].strip()
    level = 0
    split = None
    flat = text.replace("->", "--")
    for found in re.finditer(r"[<>()\[\]]|\bfor\b(?!\s*<)", flat):
        token = found.group(0)
        if token in "<([":
            level += 1
        elif token in ">)]":
            level -= 1
        elif level == 0:
            split = found
            break
    if split is None:
        trait, self_type = None, text
    else:
        trait, self_type = text[: split.start()].strip(), text[split.end() :].strip()
    path = re.sub(r"^(?:&\s*(?:'[A-Za-z_]+\s+)?(?:mut\s+)?|dyn\s+)+", "", self_type)
    named = re.match(
        r"((?:[A-Za-z_][A-Za-z0-9_]*\s*::\s*)*)(?:r#)?([A-Za-z_][A-Za-z0-9_]*)", path
    )
    if not named:
        return trait, None
    prefix = re.sub(r"\s+", "", named.group(1))
    if prefix and prefix.split("::")[0] not in ("crate", "self", "super", "Self"):
        return trait, None  # another crate's type
    return trait, named.group(2)


def is_std_trait(trait):
    path = re.sub(r"\s+", "", re.sub(r"<.*", "", trait)).lstrip("!")
    parts = path.split("::")
    if parts[0] in ("std", "core", "alloc"):
        return True
    if parts[0] in ("crate", "self", "super"):
        return False
    return parts[-1] in STD_TRAITS


def owners(item, defined):
    """The type names in `defined` an impl belongs to.

    An impl belongs to its own type when this scope defines it. An impl for
    another type (`impl From<Title> for String`) belongs to the types of this
    scope that its trait's generics name.
    """
    trait, name = impl_target(item.header)
    if name in defined:
        return {name}
    if trait is None:
        return set()
    return {word for word in re.findall(r"[A-Za-z_][A-Za-z0-9_]*", trait) if word in defined}


def check_adjacency(path, items, report):
    """R21 over one scope's items."""
    defined = {item.name for item in items if item.kind in ("struct", "enum", "union")}
    covered = {}  # a type's name -> the impls that directly follow one of its definitions
    for position, item in enumerate(items):
        if item.kind not in ("struct", "enum", "union") or item.name is None:
            continue
        run = []
        for follower in items[position + 1 :]:
            if follower.kind != "impl" or item.name not in owners(follower, defined):
                break
            run.append(follower)
        covered.setdefault(item.name, []).extend(run)
        previous = 0
        for follower in run:
            trait, _ = impl_target(follower.header)
            rank = 0 if trait is None else 1 if is_std_trait(trait) else 2
            if rank < previous:
                report(path, follower.head_row + 1, "R21",
                       f"impls of `{item.name}`: inherent, then standard-library traits, "
                       "then the project's")
            previous = max(previous, rank)
    for name, run in covered.items():
        for other in items:
            if other.kind == "impl" and other not in run and name in owners(other, defined):
                report(path, other.head_row + 1, "R21",
                       f"this impl of `{name}` does not directly follow the type "
                       "and its other impls")


def receiver_group(params):
    """3, 4 or 5 for a `&self`, `&mut self` or `self` first parameter; else None."""
    first = params.split(",", 1)[0] if params else ""
    first = re.sub(r"\s+", " ", first.strip())
    flat = re.sub(r"^&\s*(?:'[A-Za-z_]+\s+)?", "&", first)
    if re.match(r"&mut self$", flat.replace("& mut", "&mut")):
        return 4
    if flat == "&self":
        return 3
    if re.match(r"(mut )?self$", flat):
        return 5
    typed = re.match(r"(?:mut )?self\s*:\s*(.*)$", first)
    if typed:
        kind = typed.group(1)
        if "&mut" in kind.replace("& mut", "&mut"):
            return 4
        if "&" in kind:
            return 3
        return 5
    return None


def parameters(header):
    """The text between the parentheses of a fn header, and what follows it."""
    start = header.find("(", header.find("fn "))
    if start == -1:
        return None, ""
    level = 0
    for at in range(start, len(header)):
        if header[at] == "(":
            level += 1
        elif header[at] == ")":
            level -= 1
            if level == 0:
                return header[start + 1 : at], header[at + 1 :]
    return header[start + 1 :], ""


GROUP_NAMES = {
    0: "an associated const or type",
    1: "an associated function",
    2: "a `with_*` method",
    3: "a `&self` method",
    4: "a `&mut self` method",
    5: "a method taking `self` by value",
}


def member_key(member, owner):
    """(sort key, description) of one impl member, or None when not ranked."""
    if member.kind in ("const", "type"):
        return (0, 0, 0), GROUP_NAMES[0]
    if member.kind != "fn" or member.name is None:
        return None
    params, tail = parameters(member.header)
    receiver = receiver_group(params) if params is not None else None
    private = 0 if VISIBLE.match(member.head) else 1
    prefix = "private " if private else ""
    if member.name.startswith("with_"):
        return (2, 0, private), prefix + GROUP_NAMES[2]
    if receiver is not None:
        return (receiver, 0, private), prefix + GROUP_NAMES[receiver]
    returns_self = re.search(r"\bSelf\b", tail) or (
        owner is not None
        and re.search(r"\b" + re.escape(owner) + r"\b", tail.split("where")[0])
    )
    description = "a constructor" if returns_self else GROUP_NAMES[1]
    return (1, 0 if returns_self else 1, private), prefix + description


def check_member_order(path, lines, item, depth, report):
    """R22 over one inherent impl."""
    rows = body_rows(lines, item, depth)
    if rows is None:
        return
    owner = impl_target(item.header)[1]
    previous = None
    for member in parse_items(lines, rows[0], rows[1], depth + 1):
        ranked = member_key(member, owner)
        if ranked is None:
            continue
        key, description = ranked
        if previous is not None and key < previous[0]:
            report(path, member.head_row + 1, "R22",
                   f"{description} comes after {previous[1]}; the order is "
                   "associated consts and types, constructors, other associated functions, "
                   "`with_*` methods, `&self`, `&mut self`, then `self` by value, "
                   "`pub` before private in each group")
        else:
            previous = (key, description)


def check_item_order(path, lines, begin, end, depth, report):
    items = parse_items(lines, begin, end, depth)
    check_adjacency(path, items, report)
    for item in items:
        if item.kind == "impl" and impl_target(item.header)[0] is None:
            check_member_order(path, lines, item, depth, report)
        elif item.kind == "mod":
            rows = body_rows(lines, item, depth)
            if rows is not None:
                check_item_order(path, lines, rows[0], rows[1], depth + 1, report)


# R26: no path contains `super::super`.


DEEP_SUPER = re.compile(r"\bsuper\s*::\s*(?:\{[^{}]*?\bsuper\b|super\b)")


def check_deep_super(path, lines, report):
    pieces = []
    owner = []  # the line each character of the joined code came from
    for row, line in enumerate(lines):
        code = line.code_text + " "
        pieces.append(code)
        owner.extend([row] * len(code))
    for found in DEEP_SUPER.finditer("".join(pieces)):
        report(path, owner[found.start()] + 1, "R26",
               "`super::super`: name the item from `crate::`")


# The run: list the sources, check each, print the findings.


def tracked_sources():
    """Every tracked or new `.rs` file outside `target/` that exists in the working tree."""
    try:
        listing = subprocess.run(
            ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard",
             "--", "*.rs"],
            check=True,
            capture_output=True,
        ).stdout.decode("utf-8")
    except (OSError, subprocess.CalledProcessError, UnicodeDecodeError) as error:
        raise CannotRun(f"cannot list the repository's .rs files with git: {error}") from error
    return sorted(
        path for path in set(listing.split("\0"))
        if path and not path.startswith("target/") and os.path.isfile(path)
    )


def read_source(path):
    try:
        with open(path, encoding="utf-8") as handle:
            return handle.read()
    except (OSError, UnicodeDecodeError) as error:
        raise CannotRun(f"cannot read {path} as UTF-8: {error}") from error


def rule_number(rule):
    return int(rule.lstrip("R"))


def run():
    """Every finding, sorted by path, line and rule."""
    findings = []

    def report(path, row, rule, message):
        findings.append((path, row, rule_number(rule), rule, message))

    check_configured_width(report)
    for path in tracked_sources():
        text = read_source(path)
        lines, literals = lex(text[:-1] if text.endswith("\n") else text)
        if leading_comments_say_generated(lines):
            continue
        check_blank_lines(path, lines, report)
        check_width(path, lines, literals, report)
        check_use_modules(path, lines, report)
        check_use_order(path, lines, 0, len(lines), 0, report)
        check_skips(path, lines, report)
        check_item_order(path, lines, 0, len(lines), 0, report)
        check_deep_super(path, lines, report)
    return sorted(findings)


def main():
    if len(sys.argv) > 1:
        print("source_style.py takes no arguments", file=sys.stderr)
        return 2
    try:
        findings = run()
    except CannotRun as error:
        print(f"source_style.py: {error}", file=sys.stderr)
        return 2
    for path, row, _, rule, message in findings:
        where = f"{path}:{row}" if row else path
        print(f"{STANDARD} §{rule} {where}: {message}")
    return 1 if findings else 0


if __name__ == "__main__":
    sys.exit(main())
