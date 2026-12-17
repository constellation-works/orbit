#!/usr/bin/env python3
"""The STD-12 source-style checks that stable rustfmt cannot make.

Run in `style` mode (R12, R13, R16, R19, R21, R22, R26, R27) or `names` mode (R1),
given as the first argument; in Orbit, `scripts/rust-style/check-source-style-diff.py`
runs both and gates the findings a change adds. `--fix [--mod-block] [PATH...]`
rewrites each file's use block into the R27 groups, inserts each missing R12 blank
line that would not split a comment or part a doc comment from its item and, with
`--mod-block`, closes the blank lines inside each run of `mod x;` declarations; see
Fixes. Every tracked or new `.rs` file is read, apart from a file whose leading comment
block says `@generated`, which STD-12 exempts. Each breach is
printed as file:line: rule: message, and any breach exits 1.

- R1 (`names`): a module, source directory or source file name ending in `s`
  fails unless it is allowed. `examples` and `benches` are allowed only as a
  crate-root directory, where Cargo fixes them. `tests` is allowed as the
  crate-root directory and as a module's unit-test directory and module,
  which STD-02 R19 fixes (`<module>/tests/`, `mod tests;`). Module names are
  read from `mod` declarations, inline or with `#[path]`, as well as from
  paths. ALLOWED_SINGULARS holds singulars that end in `s`.
- R12 (STD-12@11): a blank line separates the module documentation (`//!`,
  `/*! */` and inner attributes) from what follows, the mod block and the use
  block from the items around them, each top-level item from the next, and
  each member of an `impl` (methods, associated consts and types; file-scope or in
  an inline module) from the member before and after it. An inline module's items
  are read as top-level items of that scope; a `const` in a function body is not
  an item or a member and is not read. Consecutive `mod x;` declarations form one block, like
  the use block, and a blank line between them is reported; an inline `mod x { … }` is
  an item, so it ends the run and blank lines part it from its neighbours. R20's test
  modules, `#[cfg(test)] mod x;` declarations that end the run, may follow it after a blank
  line and are then not part of the block; a blank line between two of them still is reported.
  Doc comments, comments and attributes belong to the item they precede, and
  a comment inside a use block does not split it.
- R13: no line is longer than 100 characters, the width R11 and R13 fix;
  `rustfmt.toml` must not set `max_width` to anything else. A line that lies
  within one string literal (plain, byte, C or raw, maybe followed by the
  punctuation that closes its statement) or is one URL (`scheme://…`, bare,
  in `<…>` or after a comment marker) is exempt.
- R16: a `use` imports from one module: its brace group holds no `::`. A `use`
  is found after an attribute on the same line or after a block comment.
- R19: a `#[rustfmt::skip]` has a comment (`//` or `/* */`, not a doc comment)
  on the line before it.
- R21: a `struct`, `enum` or `union` is followed at once by its impl blocks:
  inherent impls, then impls of standard-library traits, then impls of any
  other trait, with no other item between the type and any of them. Read per
  scope (the file, or an inline `mod`), for the impls of the type's bare name.
  A name defined more than once in a scope (`cfg` variants) has each definition's own run,
  and an impl needs to follow one of them.
  An impl whose self type this scope does not define (`u32`, or a path such
  as `cw_base::Error`) belongs to the types of the scope that its trait's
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
- R26: no path contains `super::super` (also `super::{super::…}`), read from
  the code with comments and string contents blanked.
- R27 (STD-12@6): a file-scope run of `use` items forms four groups, each its
  own blank-line-separated run, in order: imports from outside the crate;
  imports from inside it (`crate::`, `super::`, `self::`, or a module or type
  the file declares), cfg-gated ones included; re-exports (`pub use`, any
  `pub(...)`); re-exports whose `#[cfg(...)]` requires `feature = "test-support"`
  (`not(...)` gates and comment text do not; comments and whitespace may part the tokens).
  A group out of order, two groups with no blank line between them and a
  group a blank line splits are each reported. A comment inside a group does
  not split it.

Fixes (`--fix`): each PATH is a file, or a directory that stands for the `.rs`
files `tracked_sources()` selects beneath it (tracked or new, not ignored, not
under `target/`). A PATH that is neither exits 2 with a one-line error naming
it, before any file is rewritten. Each file-scope use block is rewritten into
the R27 groups, in order, one blank line apart, each group sorted as rustfmt
(style edition 2024) sorts a run; each item keeps its comments and attributes.
A rewritten block with a non-blank line directly above it (an item, a `mod x;`
line or module documentation) gets one blank line between them, so the regroup
leaves no R12 finding on the block's first line. Then each item that R12 finds with no
blank line before it gets one, above its doc comments and attributes. A row is left and
named on stderr as `R12: not fixed` instead when it sits below a line that ends in a
trailing outer doc comment (the blank line would part that comment from its item), or when
it starts inside a multiline comment that opened on an earlier line (the blank line would
land inside that comment). Only that row is skipped: the run still exits 0, so the finding
remains for a hand fix. Use blocks and `mod x;` runs take their own skips, which leave the
whole block intact and name it on stderr: a use block with a comment that a blank line parts
from every item, and a use block or `mod x;` run with a shared declaration line, an outer doc
comment that trails a declaration (it documents the item after it, however many blank lines
part them) or a multiline comment crossing a declaration boundary. A multiline comment
within one item is not such a crossing.
With `--mod-block`, each run of `mod x;` declarations that only blank lines part is closed
up and sorted by name, as rustfmt sorts it, except that a test-only module rustfmt would
sort before another module moves to the file's end, where R20 puts it; a run with a
`#[macro_use]` module is left alone, and only a file-scope run is read.
Apart from blank lines, that sort and that move, nothing else changes: a second run changes
nothing, and a file that says @generated is skipped. A file is replaced only after its fixed text is written in full, with its
permissions kept; when the write fails the file is unchanged and the run exits 1.

Known limits, left to review:
- R1 reads names, so it cannot tell an irregular plural (`children`) from a
  singular, nor a plural from a singular ending in `s` outside the allow-list.
- R16 also reads a `use` written inside a macro's tokens (`stringify!`) as an
  import.
- R19 checks that the comment is there, not that it gives a real reason.
- R27 reads the use items at file scope, not those inside an inline module or
  a function. It reads a path's first segment, so a path through a name a
  `use` brought in, or an `extern crate` alias, counts as outside the crate.
- R19 finds `rustfmt::skip` as written; a spelling with a comment inside the
  path (`#[rustfmt /* … */ :: skip]`) is not found.
- R21 and R22 read an item by its written head, so an item a macro expands
  into is not seen, and a type alias or trait stands between nothing. A
  trait named like a standard one (a project `Error` trait) counts as the
  standard library's. R22 reads a method's receiver from its first parameter
  and a constructor from `Self` or the impl's type in the return type; a
  `Self` that only appears inside a larger type (`Vec<Self>`) counts too.
  Where a group holds both constructors and other functions, R22 puts
  constructors first and, inside each, `pub` before private.
"""

import contextlib
import os
import re
import stat
import subprocess
import sys
import tempfile

WIDTH = 100
ALLOWED_SINGULARS = {"status"}
GENERATED = "@generated"

URL = re.compile(r"^(//[/!]?|/\*[*!]?|\*)?\s*<?[A-Za-z][A-Za-z0-9+.-]*://\S+?>?[.,;:)]*(\s*\*/)?$")
USE_START = re.compile(r"(?:^|(?<=[;{}\]]))\s*(?:pub(?:\([^)]*\))?\s+)?use\s")
FN_HEAD = re.compile(
    r"^(pub(\([^)]*\))?\s+)?((const|async|unsafe|default)\s+|extern\s+(\"[^\"]*\"\s+)?)*fn\b"
)
IMPL_HEAD = re.compile(r"^((unsafe|default)\s+)*impl\b")
MOD_HEAD = re.compile(r"^(pub(\([^)]*\))?\s+)?mod\s+(r#)?([A-Za-z_][A-Za-z0-9_]*)\s*([;{])")
USE_HEAD = re.compile(r"^(pub(\([^)]*\))?\s+)?use\b")
RAW_STRING = re.compile(r'(?:b|c)?r(#*)"')
PLAIN_STRING = re.compile(r'(?:b|c)?"')
CHAR_LITERAL = re.compile(r"'(\\(x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}|.)|[^\\'\n])'")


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
            elif text.startswith("/**", pos) and text[pos + 3 : pos + 4] not in ("*", "/"):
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
                lo = max(pos, lines[row].start)
                hi = min(scan, lines[row].start + len(lines[row].text))
                lines[row].comments.append((kind, text[lo:hi]))
                if row > first:
                    lines[row].starts_in_comment = True
            pos = scan
            continue
        boundary = pos == 0 or not (text[pos - 1].isalnum() or text[pos - 1] == "_")
        raw = RAW_STRING.match(text, pos) if boundary else None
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
        plain = PLAIN_STRING.match(text, pos) if boundary or char == '"' else None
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
            char_lit = CHAR_LITERAL.match(text, start)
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


# -- R12 ---------------------------------------------------------------------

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


def unit_last_row(lines, head_row, end, depth):
    """The last row of the item whose head is at `head_row`, within lines[:end].

    An item ends where a `;` or a closing brace returns to `depth`; a following row that
    opens with `.` or `?` continues the expression, as in `Pair { .. }\n.value();`.
    Comment-only rows between the closing row and the continuation belong to the
    item, as in `Pair { .. }\n// why\n.value();`.
    """
    unit_end = head_row
    while unit_end < end:
        current = lines[unit_end]
        if current.end_depth < depth:
            break
        if current.end_depth == depth and depth in current.closes:
            following = unit_end + 1
            while following < end and is_comment_only(lines[following]):
                following += 1
            if following < end and continues_expression(lines[following], depth):
                unit_end = following
                continue
            break
        unit_end += 1
    return min(unit_end, end - 1)


def continues_expression(line, depth):
    """True when `line` opens with a method call, field access or `?` on the previous row."""
    code = line.code_text.lstrip()
    return line.start_depth == depth and (code.startswith("?") or code[:1] == "." and code[:2] != "..")


def units(lines, begin, end, depth):
    """(first row, head row, last row, head) of each item at `depth` in lines[begin:end].

    A unit's first row is its first doc comment, comment or attribute. Attributes
    and doc comments stay attached across blank lines; other detached comments do not.
    """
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
        attached = False
        while cursor < end:
            current = lines[cursor]
            if current.is_blank() and head_row is None:
                if not attached:
                    break
                cursor += 1
                continue
            if is_comment_only(current):
                attached |= any(kind == "outer_doc" for kind, _ in current.comments)
                cursor += 1
                continue
            stripped = strip_attributes(current.code_text)
            if stripped == "" and current.code_text.strip().startswith("#"):
                attached = True
                cursor = attribute_end(lines, cursor) + 1
                continue
            head_row = cursor
            break
        if head_row is None:
            row = cursor if cursor > row else row + 1
            continue
        head = strip_attributes(lines[head_row].code_text)
        unit_end = unit_last_row(lines, head_row, end, depth)
        yield unit_start, head_row, unit_end, head
        row = unit_end + 1


def is_mod_declaration(head):
    """True for an out-of-line `mod x;`, not an inline module."""
    declared = MOD_HEAD.match(head)
    return declared is not None and declared.group(5) == ";"


def scan_units(path, lines, begin, end, depth, mode, report):
    """The items at `depth` in lines[begin:end], in `mode` module or impl.

    An inline module's items are read as the file's are; every member of an impl,
    associated consts and types as well as methods, is separated from its neighbours.
    """
    found = list(units(lines, begin, end, depth))
    kinds = []
    for _, _, _, head in found:
        if USE_HEAD.match(head):
            kinds.append("use")
        elif mode == "module" and is_mod_declaration(head):
            kinds.append("mod")
        else:
            kinds.append("item")
    previous = None
    for index, (unit_start, head_row, unit_end, head) in enumerate(found):
        kind = kinds[index]
        if previous is not None:
            gap = lines[previous[1] + 1 : unit_start]
            separated = any(between.is_blank() for between in gap)
            same_block = previous[0] == kind and kind in ("use", "mod")
            if same_block and kind == "mod" and all(between.is_blank() for between in gap) and gap:
                if len(gap) != 1 or not starts_test_section(lines, found, kinds, index):
                    report(path, unit_start + 1, "R12", "blank line between `mod x;` declarations")
            if not separated and not same_block:
                if mode == "impl":
                    where = "member of an impl"
                elif "use" in (kind, previous[0]):
                    where = "use block"
                elif "mod" in (kind, previous[0]):
                    where = "mod block"
                else:
                    where = "top-level item"
                report(path, unit_start + 1, "R12", f"no blank line before this {where}")
        if mode != "impl":
            body = body_range(lines, head_row, unit_end, depth)
            if body is not None and IMPL_HEAD.match(head):
                scan_units(path, lines, body[0], body[1], depth + 1, "impl", report)
            elif body is not None and MOD_HEAD.match(head):
                scan_units(path, lines, body[0], body[1], depth + 1, "module", report)
        previous = (kind, unit_end)


def starts_test_section(lines, found, kinds, index):
    """True when R20's test modules start at `found[index]`, one blank line after the mod block.

    The unit before it is a `mod x;` that is not test-only, and the unit and every `mod x;`
    after it, up to the next other item, are test-only. The test modules then are not part of
    the block, so the blank line before them is not an R12 breach. A blank line between two
    test-only modules, or between a test-only module and a module after it, still is.
    """
    if test_only_module(lines, found[index - 1]):
        return False
    tail = index
    while tail < len(found) and kinds[tail] == "mod":
        if not test_only_module(lines, found[tail]):
            return False
        tail += 1
    return True


def body_range(lines, head_row, unit_end, depth):
    """The rows inside the item's braces, when its body spans lines."""
    for row in range(head_row, unit_end + 1):
        if lines[row].end_depth == depth + 1 and "{" in lines[row].code_text:
            return (row + 1, unit_end + 1) if row < unit_end else None
    return None


# -- R27 ---------------------------------------------------------------------

USE_GROUP_NAMES = {
    1: "an import from outside the crate",
    2: "an import from inside the crate",
    3: "a re-export",
    4: "a test-support re-export",
}
USE_GROUP_RUNS = {
    1: "the imports from outside the crate",
    2: "the imports from inside the crate",
    3: "the re-exports",
    4: "the test-support re-exports",
}
USE_GROUP_ORDER = (
    "the use groups are imports from outside the crate, imports from inside the crate, "
    "re-exports, then test-support re-exports"
)
CFG_TOKEN = re.compile(
    r'\s+|//[^\n]*|/\*|(?:b|c)?r(#*)"|(?:b|c)?"(?:\\.|[^"\\])*"|[A-Za-z_][A-Za-z0-9_]*|.',
    re.DOTALL,
)
INSIDE_ROOTS = {"crate", "super", "self"}


def local_names(lines):
    """The modules and types the file's top level declares, which a `use` path may start at."""
    names = set()
    for _, _, _, head in units(lines, 0, len(lines), 0):
        declared = MOD_HEAD.match(head)
        if declared:
            names.add(declared.group(4))
        type_def = TYPE_HEAD.match(head)
        if type_def:
            names.add(type_def.group(2))
        trait = re.match(r"^" + VIS + r"(?:unsafe\s+)?trait\s+([A-Za-z_][A-Za-z0-9_]*)", head)
        if trait:
            names.add(trait.group(1))
    return names


def use_statement(lines, head_row, unit_end):
    """The `use` tree of a unit, without its visibility, `use` and `;`."""
    code = " ".join(
        [strip_attributes(lines[head_row].code_text)]
        + [lines[row].code_text for row in range(head_row + 1, unit_end + 1)]
    )
    code = re.sub(r"^(pub(\([^)]*\))?\s+)?use\s+", "", code.strip())
    return re.sub(r"\s+", " ", code.split(";", 1)[0]).strip()


def cfg_tokens(text):
    """The tokens of `text` without whitespace and comments; a string keeps its quotes."""
    tokens = []
    at = 0
    while at < len(text):
        found = CFG_TOKEN.match(text, at)
        token = found.group(0)
        at = found.end()
        if token.strip() == "" or token.startswith("//"):
            continue
        if token == "/*":
            level = 1
            while level and at < len(text):
                if text.startswith("/*", at):
                    level += 1
                    at += 2
                elif text.startswith("*/", at):
                    level -= 1
                    at += 2
                else:
                    at += 1
            continue
        if found.group(1) is not None:
            close = text.find('"' + found.group(1), at)
            body = text[at : len(text) if close == -1 else close]
            at = len(text) if close == -1 else close + 1 + len(found.group(1))
            token = '"' + body + '"'
        tokens.append(token)
    return tokens


def parse_cfg(tokens, at):
    """(predicate, next index) for the cfg predicate at tokens[at]; None when malformed."""
    if at >= len(tokens) or not re.match(r"[A-Za-z_]", tokens[at]):
        return None, at
    name = tokens[at]
    at += 1
    if tokens[at : at + 1] == ["="]:
        value = tokens[at + 1] if at + 1 < len(tokens) and tokens[at + 1].endswith('"') else None
        return (name, value), at + 2
    if tokens[at : at + 1] != ["("]:
        return (name, None), at
    at += 1
    children = []
    while at < len(tokens) and tokens[at] != ")":
        child, at = parse_cfg(tokens, at)
        if child is None:
            return None, at
        children.append(child)
        if tokens[at : at + 1] == [","]:
            at += 1
    return ((name, children), at + 1) if tokens[at : at + 1] == [")"] else (None, at)


def cfg_requires(predicate, holds=True):
    """True when `predicate` being `holds` implies `feature = "test-support"` is enabled."""
    if predicate is None:
        return False
    name, rest = predicate
    if name == "feature" and isinstance(rest, str):
        return holds and rest == '"test-support"'
    if not isinstance(rest, list):
        return False
    if name == "not" and len(rest) == 1:
        return cfg_requires(rest[0], not holds)
    if name in ("all", "any") and rest:
        every = (name == "all") != holds  # one child decides, or each must
        decisions = [cfg_requires(child, holds) for child in rest]
        return all(decisions) if every else any(decisions)
    return False


def requires_test_support(text):
    """True when an outer `#[cfg(...)]` in the leading attributes needs test-support enabled."""
    tokens = cfg_tokens(text)
    at = 0
    while tokens[at : at + 2] == ["#", "["]:
        level = 1
        end = at + 2
        while end < len(tokens) and level:
            level += (tokens[end] == "[") - (tokens[end] == "]")
            end += 1
        if tokens[at + 2 : at + 4] == ["cfg", "("]:
            predicate, _ = parse_cfg(tokens, at + 2)  # `cfg` holding the one predicate
            if predicate is not None and cfg_requires(("all", predicate[1])):
                return True
        at = end
    return False


def use_group(lines, start, head_row, unit_end, head, local):
    """1 to 4: the R27 group of one `use` unit."""
    if head.startswith("pub"):
        attributes = "\n".join(lines[row].text for row in range(start, head_row + 1))
        return 4 if requires_test_support(attributes) else 3
    tree = use_statement(lines, head_row, unit_end)
    if tree.startswith("::"):
        return 1
    first = re.match(r"\{?\s*(?:r#)?([A-Za-z_][A-Za-z0-9_]*)", tree)
    if first and (first.group(1) in INSIDE_ROOTS or first.group(1) in local):
        return 2
    return 1


def use_blocks(lines):
    """Each run of file-scope `use` units, as lists of (start, head_row, end, group)."""
    local = local_names(lines)
    blocks = []
    current = []
    for start, head_row, end, head in units(lines, module_header_end(lines), len(lines), 0):
        if not USE_HEAD.match(head):
            if current:
                blocks.append(current)
            current = []
            continue
        current.append((start, head_row, end, use_group(lines, start, head_row, end, head, local)))
    if current:
        blocks.append(current)
    return blocks


def parted(lines, earlier, later):
    """True when a blank line parts the unit `earlier` from the unit `later`."""
    return any(line.is_blank() for line in lines[earlier[2] + 1 : later[0]])


def shared_use_follows(lines, row, rest):
    """True when `rest`, the code after a `;` on `lines[row]`, opens with attributes and a `use`.

    An attribute that stays open at the end of the row runs on into the rows after it.
    """
    while True:
        stripped = strip_attributes(rest)
        if stripped or not rest.lstrip().startswith("#") or row + 1 >= len(lines):
            return bool(USE_HEAD.match(stripped))
        row += 1
        rest += "\n" + lines[row].code_text


def shared_use_head(rest):
    """True when `rest`, the code after a multiline attribute closes, opens with a `use`."""
    return bool(USE_HEAD.match(strip_attributes(rest)))


def split_shared_use_lines(lines):
    """Make shared-line use items visible to R27, retaining their original row numbers."""
    expanded = []
    origins = []
    for row, line in enumerate(lines):
        code = line.code_text
        depth = line.start_depth
        start = 0
        for index, char in enumerate(code):
            if char in "{([":
                depth += 1
                continue
            if char in "})]":
                depth -= 1
            closes_attribute = (
                char == "]" and depth == 0 and line.start_depth > 0
                and shared_use_head(code[index + 1:])
            )
            if closes_attribute or (
                char == ";" and depth == 0 and shared_use_follows(lines, row, code[index + 1:])
            ):
                expanded.append(line.text[start:index + 1])
                origins.append(row + 1)
                start = index + 1
        expanded.append(line.text[start:])
        origins.append(row + 1)
    return lex("\n".join(expanded))[0], origins


def check_use_order(path, lines, report):
    lines, origins = split_shared_use_lines(lines)

    emit = report

    def report(path, row, rule, message):
        emit(path, origins[row - 1], rule, message)
    for block in use_blocks(lines):
        highest = 0
        closed = set()  # groups whose run a blank line has ended
        previous = None
        for unit in block:
            group = unit[3]
            fresh = previous is None or previous[3] != group or parted(lines, previous, unit)
            if previous is not None and parted(lines, previous, unit):
                closed.add(previous[3])
            if fresh:
                name = USE_GROUP_NAMES[group]
                if group < highest:
                    report(path, unit[0] + 1, "R27",
                           f"{name} comes after {USE_GROUP_NAMES[highest]}; {USE_GROUP_ORDER}")
                elif previous is not None and previous[3] != group and not parted(lines, previous, unit):
                    report(path, unit[0] + 1, "R27",
                           f"{name} runs on from {USE_GROUP_NAMES[previous[3]]}; "
                           "a blank line parts each use group from the next")
                elif group in closed:
                    report(path, unit[0] + 1, "R27",
                           f"a blank line splits {USE_GROUP_RUNS[group]}; each use group is one run")
            highest = max(highest, group)
            previous = unit


# -- R27 and R12 fixes ---------------------------------------------------------

def version_key(name):
    """rustfmt's version sort: `_` first, then digit runs by value, then other characters."""
    key = []
    for found in re.finditer(r"_|[0-9]+|.", name):
        piece = found.group(0)
        if piece == "_":
            key.append((0, 0, 0))
        elif piece.isdigit():
            key.append((1, int(piece), -len(piece)))
        else:
            key.append((2, ord(piece), 0))
    return key


def split_top(text, separator):
    """`text` split on `separator` outside braces."""
    parts = []
    level = 0
    piece = ""
    at = 0
    while at < len(text):
        if text[at] == "{":
            level += 1
        elif text[at] == "}":
            level -= 1
        if level == 0 and text.startswith(separator, at):
            parts.append(piece)
            piece = ""
            at += len(separator)
            continue
        piece += text[at]
        at += 1
    parts.append(piece)
    return [part.strip() for part in parts]


def tree_key(tree):
    """A sort key for a `use` tree in rustfmt's order (style edition 2024)."""
    segments = []
    for segment in split_top(tree, "::"):
        if segment.startswith("{"):
            inner = [tree_key(part) for part in split_top(segment[1:-1], ",") if part]
            segments.append((5, inner))
            continue
        if segment == "*":
            segments.append((4, []))
            continue
        name = segment.partition(" as ")[0]  # rustfmt leaves aliases of one path in place
        sort_name = name.removeprefix("r#")
        rank = {"self": 0, "super": 1, "crate": 2}.get(sort_name)
        segments.append((rank, []) if rank is not None else (3, version_key(sort_name)))
    return segments


def unit_text(lines, unit):
    return [line.text for line in lines[unit[0] : unit[2] + 1]]


def covered(lines, block):
    """True when every non-blank line from the block's first row to its last is in a unit."""
    rows = set()
    for unit in block:
        rows.update(range(unit[0], unit[2] + 1))
    return all(row in rows or lines[row].is_blank() for row in range(block[0][0], block[-1][2] + 1))


def trails_outer_doc(line):
    """True when an outer doc comment follows the last code on `line`: it documents the next item."""
    last_code = max((at for at, char in enumerate(line.code_text) if char.strip()), default=-1)
    return any(kind == "outer_doc" and line.text.rfind(body) > last_code
               for kind, body in line.comments)


def documented_below(lines, row):
    """True when a trailing outer doc comment above `row` documents the item at `row`.

    An outer doc comment attaches to the next item it reaches, so the blank lines and plain
    comments between it and `row` do not part them.
    """
    for index in range(row - 1, -1, -1):
        if trails_outer_doc(lines[index]):
            return True
        if lines[index].has_code:
            return False
    return False


def comment_spans_one_unit(lines, row, block):
    """True when the multiline comment that covers `row` lies within one unit of the block."""
    first = row
    while first > 0 and lines[first].starts_in_comment:
        first -= 1
    last = row
    while last + 1 < len(lines) and lines[last + 1].starts_in_comment:
        last += 1
    return any(unit[0] <= first and last <= unit[2] for unit in block)


def unsafe_boundary(lines, block):
    """A line-based edit must not split a comment or another declaration.

    That includes a trailing outer doc comment, which documents the item after it, however
    many blank lines part it from the block, and one on the last row of any of its units.
    """
    first, last = block[0][0], block[-1][2]
    for row in range(first, min(last + 2, len(lines))):
        if lines[row].starts_in_comment and not comment_spans_one_unit(lines, row, block):
            return True
    if documented_below(lines, first):
        return True
    for unit in block:
        if shares_line(lines, unit) or trails_outer_doc(lines[unit[2]]):
            return True
    return False


def shares_line(lines, unit):
    """True when code follows the first `;` of any row of the unit: another item shares its line.

    A multiline neighbour that opens on the declaration's row extends the unit
    over its own rows, so every row counts, not only the last.
    """
    for line in lines[unit[1] : unit[2] + 1]:
        code = line.code_text
        if ";" in code and code.split(";", 1)[1].strip():
            return True
    return False


def leading_comment_rows(lines, unit):
    """The comment lines (not doc comments) that open a unit."""
    rows = 0
    for line in lines[unit[0] : unit[1]]:
        if not is_comment_only(line) or any(kind == "outer_doc" for kind, _ in line.comments):
            break
        rows += 1
    return rows


def fixed_use_block(lines, block):
    """The block's lines regrouped into the R27 groups, in their order and one blank line apart.

    A group keeps its items' order, apart from sorting each stretch that no comment
    line breaks, as rustfmt sorts it. A comment line stays where it opens a stretch.
    """
    out = []
    for group in (1, 2, 3, 4):
        members = [unit for unit in block if unit[3] == group]
        if members and out:
            out.append("")
        stretch = []
        for unit in members + [None]:
            comments = leading_comment_rows(lines, unit) if unit is not None else 0
            if unit is None or comments:
                stretch.sort(key=lambda item: item[0])
                for _, text in stretch:
                    out.extend(text)
                stretch = []
            if unit is None:
                break
            text = unit_text(lines, unit)
            out.extend(text[:comments])
            key = tree_key(use_statement(lines, unit[1], unit[2]))
            stretch.append((key, text[comments:]))
    return out


def mod_runs(lines):
    """Each run of file-scope `mod x;` units with only blank lines between them."""
    runs = []
    current = []
    for start, head_row, end, head in units(lines, module_header_end(lines), len(lines), 0):
        unit = (start, head_row, end, MOD_HEAD.match(head))
        joined = current and all(line.is_blank() for line in lines[current[-1][2] + 1 : start])
        if is_mod_declaration(head) and (joined or not current):
            current.append(unit)
            continue
        if len(current) > 1 or any(shares_line(lines, kept) for kept in current):
            runs.append(current)
        current = [unit] if is_mod_declaration(head) else []
    if len(current) > 1 or any(shares_line(lines, kept) for kept in current):
        runs.append(current)
    return runs


def ordered_mod_run(lines, run):
    """(the run's units kept in place, the units that move to the end), each sorted by name.

    A test-only module that rustfmt would sort before a module that is not test-only moves to
    the end: R20 puts the test module last, and rustfmt sorts the run it is in.
    """
    name = lambda unit: version_key(unit[3].group(4))
    plain = [unit for unit in run if not test_only_module(lines, unit)]
    moved = [unit for unit in run if test_only_module(lines, unit)
             and any(name(other) > name(unit) for other in plain)]
    return sorted((unit for unit in run if unit not in moved), key=name), sorted(moved, key=name)


def has_macro_use(lines, run):
    """True when a unit of the run carries `#[macro_use]`: rustfmt does not reorder it."""
    return any("macro_use" in lines[row].code_text for unit in run for row in range(unit[0], unit[1] + 1))


def fixed_mod_run(lines, run):
    """(the run's lines, the units moved to the file's end), or None when the run stays.

    The lines hold no blank line and are sorted by name as rustfmt does. A test-only module
    that rustfmt would sort before a module that is not test-only moves to the end of the
    file instead.
    """
    if has_macro_use(lines, run):
        return None
    kept, moved = ordered_mod_run(lines, run)
    out = []
    for unit in kept:
        out.extend(unit_text(lines, unit))
    return out, moved


def cfg_test_only(predicate):
    """True for a positive cfg predicate that can hold only under `test`."""
    if predicate is None:
        return False
    name, rest = predicate
    if name == "test" and rest is None:
        return True
    if name in ("all", "any") and isinstance(rest, list) and rest:
        decisions = [cfg_test_only(child) for child in rest]
        return any(decisions) if name == "all" else all(decisions)
    return False


def test_only_module(lines, unit):
    """True when an outer `#[cfg(...)]` on the module can hold only under `test`.

    Only the unit's outer attributes count: not the `mod` head, and not `cfg_attr`. The
    predicate rules are those of `check-rust-module-order.py`: `all` needs one test-only
    argument, `any` needs every argument test-only, and `not` never qualifies.
    """
    tokens = cfg_tokens("\n".join(line.code_text for line in lines[unit[0] : unit[1] + 1]))
    at = 0
    while tokens[at : at + 2] == ["#", "["]:
        level = 1
        end = at + 2
        while end < len(tokens) and level:
            level += (tokens[end] == "[") - (tokens[end] == "]")
            end += 1
        if tokens[at + 2 : at + 4] == ["cfg", "("]:
            predicate, _ = parse_cfg(tokens, at + 2)
            if predicate is not None and len(predicate[1]) == 1 and cfg_test_only(predicate[1][0]):
                return True
        at = end
    return False


def trailing_mod_run(lines, found):
    """The `mod x;` units that end the file with only blank lines between them, or [].

    Any row after the last unit is a comment that stands apart from it, so the file then ends
    in no run.
    """
    if not found or found[-1][2] != len(lines) - 1:
        return []
    run = []
    for unit in reversed(found):
        if not is_mod_declaration(unit[3]):
            break
        if run and not all(line.is_blank() for line in lines[unit[2] + 1 : run[0][0]]):
            break
        run.insert(0, unit)
    return run


def append_moved(rows, appended):
    """`rows` with the moved test-only modules as one tight block at the end.

    One blank line parts the block from a last item that is not a `mod x;` and from a comment
    that trails the last item. A file that ends in `mod x;` declarations takes the block into
    that run, sorted as `fixed_mod_run` sorts it, the test modules after one blank line: R12
    allows it there, and a tight run would be sorted by rustfmt, test modules first. A run
    that rustfmt does not reorder, or that an unsafe boundary crosses, takes the block after it
    with no blank line. Trailing blank rows go.
    """
    while rows and rows[-1].strip() == "":
        rows.pop()
    block = [row for moved in appended for row in moved]
    if not rows:
        return block
    lines, _ = lex("\n".join(rows))
    run = trailing_mod_run(lines, list(units(lines, module_header_end(lines), len(lines), 0)))
    if not run:
        return rows + [""] + block
    if unsafe_boundary(lines, run):
        # A trailing outer doc comment documents the module after it, so the run cannot be
        # sorted; the block follows it tight, as R12 needs between `mod x;` declarations.
        return rows + block
    merged = [line.text for line in lines[run[0][0] :]] + block
    again, _ = lex("\n".join(merged))
    combined = [(start, head_row, end, MOD_HEAD.match(head))
                for start, head_row, end, head in units(again, 0, len(again), 0)]
    if has_macro_use(again, combined) or any(shares_line(again, unit) for unit in combined):
        return rows + block
    kept, moved = ordered_mod_run(again, combined)
    if not moved:
        return rows[: run[0][0]] + [row for unit in kept for row in unit_text(again, unit)]
    # rustfmt sorts a tight run, so the test modules follow the others after one blank line.
    name = lambda unit: version_key(unit[3].group(4))
    plain = [unit for unit in kept if not test_only_module(again, unit)]
    tests = sorted([unit for unit in kept if test_only_module(again, unit)] + moved, key=name)
    out = [row for unit in plain for row in unit_text(again, unit)]
    if plain:
        out.append("")
    out.extend(row for unit in tests for row in unit_text(again, unit))
    return rows[: run[0][0]] + out


def fix_text(path, text, mod_block):
    """The text with its use block in the R27 groups and, with `mod_block`, one mod run."""
    trailing = text.endswith("\n")
    lines, _ = lex(text[:-1] if trailing else text)
    edits = []  # (first row, last row, replacement lines)
    appended = []  # test-only modules that move to the file's end
    for block in use_blocks(lines):
        if unsafe_boundary(lines, block):
            print(f"{path}:{block[0][0] + 1}: R27: not fixed; shared line, trailing doc comment or "
                  "multiline comment crosses a declaration boundary", file=sys.stderr)
            continue
        replacement = fixed_use_block(lines, block)
        current = [line.text for line in lines[block[0][0] : block[-1][2] + 1]]
        if replacement == current:
            continue
        if not covered(lines, block):
            print(f"{path}:{block[0][0] + 1}: R27: not fixed; a comment stands apart from the "
                  "use items", file=sys.stderr)
            continue
        if block[0][0] and not lines[block[0][0] - 1].is_blank():
            # The regroup changes the block's first line, which the diff gate keys recorded
            # R12 debt on. A blank line above leaves no R12 finding there to re-key.
            replacement = [""] + replacement
        edits.append((block[0][0], block[-1][2], replacement))
    if mod_block:
        for run in mod_runs(lines):
            if unsafe_boundary(lines, run):
                print(f"{path}:{run[0][0] + 1}: R12: not fixed; shared line, trailing doc comment or "
                      "multiline comment crosses a declaration boundary", file=sys.stderr)
                continue
            fixed = fixed_mod_run(lines, run)
            current = [line.text for line in lines[run[0][0] : run[-1][2] + 1]]
            if fixed is not None and (fixed[0] != current or fixed[1]):
                edits.append((run[0][0], run[-1][2], fixed[0]))
                for unit in fixed[1]:
                    appended.append(unit_text(lines, unit))
    if edits:
        rows = [line.text for line in lines]
        for first, last, replacement in sorted(edits, reverse=True):
            rows[first : last + 1] = replacement
        if appended:
            rows = append_moved(rows, appended)
        text = "\n".join(rows) + ("\n" if trailing else "")
    return with_blank_lines(path, text)


def with_blank_lines(path, text):
    """The text with one blank line inserted before each item that R12 finds no blank line before.

    The finding names the row where the item's doc comments, attributes or head open, so the
    blank line goes just above it. Rows inside a multiline comment, or following a line with a
    trailing outer doc comment, are left and named on stderr: the blank line would change
    comment contents or part a doc comment from its item.
    """
    trailing = text.endswith("\n")
    lines, _ = lex(text[:-1] if trailing else text)
    missing = []

    def collect(_path, row, rule, message):
        if message.startswith("no blank line"):
            missing.append(row - 1)

    check_blank_lines(path, lines, collect)
    rows = [line.text for line in lines]
    for row in sorted(set(missing), reverse=True):
        if row == 0:
            continue
        if lines[row].starts_in_comment:
            print(f"{path}:{row + 1}: R12: not fixed; a multiline comment crosses an item boundary",
                  file=sys.stderr)
            continue
        if lines[row - 1].is_blank():
            continue
        if trails_outer_doc(lines[row - 1]):
            print(f"{path}:{row + 1}: R12: not fixed; a trailing doc comment above documents "
                  "the item below", file=sys.stderr)
            continue
        rows.insert(row, "")
    return "\n".join(rows) + ("\n" if trailing else "")


def replace_file(path, text):
    """Replace the file with `text`, or leave it untouched when any step fails.

    The text goes to a sibling file with the original's access permissions and
    is moved over the original only once it is written and flushed to disk.
    """
    target = os.path.realpath(path)
    mode = stat.S_IMODE(os.stat(target).st_mode)
    handle, staged = tempfile.mkstemp(dir=os.path.dirname(target), prefix=".style-fix-")
    try:
        with os.fdopen(handle, "w", encoding="utf-8") as out:
            os.fchmod(out.fileno(), mode)
            out.write(text)
            out.flush()
            os.fsync(out.fileno())
        os.replace(staged, target)
    except BaseException:
        with contextlib.suppress(OSError):
            os.unlink(staged)
        raise


def fix_files(paths, mod_block):
    changed = 0
    failed = 0
    for path in paths:
        with open(path, encoding="utf-8") as handle:
            text = handle.read()
        lines, _ = lex(text)
        if leading_comments_say_generated(lines):
            continue
        fixed = fix_text(path, text, mod_block)
        if fixed == text:
            continue
        try:
            replace_file(path, fixed)
        except OSError as error:
            print(f"{path}: source-style fix: not rewritten, the file is unchanged: {error}",
                  file=sys.stderr)
            failed += 1
            continue
        changed += 1
    print(f"source-style fix: rewrote {changed} of {len(paths)} file(s)")
    return 1 if failed else 0


# -- R13 ---------------------------------------------------------------------

def within_one_literal(line, literals):
    """True when the line's text lies inside one string literal token."""
    text = line.text
    first = len(text) - len(text.lstrip())
    last = len(text.rstrip())
    tail = text[:last].rstrip(",;)")
    lo, hi = line.start + first, line.start + len(tail)
    if hi <= lo:
        return False
    return any(start <= lo and hi <= end for start, end in literals)


def check_width(path, lines, literals, report):
    for row, line in enumerate(lines, 1):
        if len(line.text) <= WIDTH:
            continue
        if within_one_literal(line, literals):
            continue
        if URL.match(line.text.strip()):
            continue
        report(path, row, "R13", f"{len(line.text)} characters, over {WIDTH}")


# -- R16 ---------------------------------------------------------------------

def check_use_groups(path, lines, report):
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


# -- R19 ---------------------------------------------------------------------

def check_skips(path, lines, report):
    for row, line in enumerate(lines):
        if "rustfmt::skip" not in line.code_text:
            continue
        before = lines[row - 1] if row > 0 else None
        reason = before is not None and not before.has_code and any(
            kind in ("line", "block") for kind, _ in before.comments
        )
        if not reason:
            report(path, row + 1, "R19", "rustfmt::skip needs a comment on the line before saying why")


# -- R21, R22 ---------------------------------------------------------------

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
PUBLIC = re.compile(r"^pub\b(?!\s*\(\s*(?:self|in\s+self)\s*\))")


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


def classify(head):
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
        unit_end = unit_last_row(lines, head_row, end, depth)
        header = head
        cursor = head_row
        while not re.search(r"[{;]", header) and cursor < unit_end:
            cursor += 1
            header += " " + lines[cursor].code_text.strip()
        header = re.split(r"[{;]", header, maxsplit=1)[0].strip()
        kind, name = classify(head)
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
    named = re.match(r"((?:[A-Za-z_][A-Za-z0-9_]*\s*::\s*)*)(?:r#)?([A-Za-z_][A-Za-z0-9_]*)", path)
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


def check_adjacency(path, lines, items, report):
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
    for name in covered:
        for other in items:
            if other.kind == "impl" and other not in covered[name] and name in owners(other, defined):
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
    """The text between the parentheses of a fn header, or None."""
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
    private = 0 if PUBLIC.match(member.head) else 1
    prefix = "private " if private else ""
    if member.name.startswith("with_"):
        return (2, 0, private), prefix + GROUP_NAMES[2]
    if receiver is not None:
        return (receiver, 0, private), prefix + GROUP_NAMES[receiver]
    return_type = re.split(r"\bwhere\b", tail, maxsplit=1)[0]
    returns_self = re.search(r"\bSelf\b", return_type) or (
        owner is not None and re.search(r"\b" + re.escape(owner) + r"\b", return_type)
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
    check_adjacency(path, lines, items, report)
    for item in items:
        if item.kind == "impl" and impl_target(item.header)[0] is None:
            check_member_order(path, lines, item, depth, report)
        elif item.kind == "mod":
            rows = body_rows(lines, item, depth)
            if rows is not None:
                check_item_order(path, lines, rows[0], rows[1], depth + 1, report)


# -- R26 ---------------------------------------------------------------------

DEEP_SUPER = re.compile(r"\bsuper\s*::\s*(?:\{[^{}]*?\bsuper\b|super\b)")


def check_deep_super(path, lines, report):
    pieces = []
    owner = []  # the line each character of the joined code came from
    for row, line in enumerate(lines):
        code = line.code_text + " "
        pieces.append(code)
        owner.extend([row] * len(code))
    for found in DEEP_SUPER.finditer("".join(pieces)):
        report(path, owner[found.start()] + 1, "R26", "`super::super`: name the item from `crate::`")


# -- R1 ----------------------------------------------------------------------

def crate_root(path):
    """The directory of the nearest Cargo.toml above `path`, or None."""
    folder = os.path.dirname(path)
    while folder:
        if os.path.exists(os.path.join(folder, "Cargo.toml")):
            return folder
        folder = os.path.dirname(folder)
    return "." if os.path.exists("Cargo.toml") else None


def plural(name):
    return name.endswith("s") and name not in ALLOWED_SINGULARS


def check_names(paths, report):
    seen = set()
    for path in paths:
        root = crate_root(path)
        if root is None:
            continue
        rel = os.path.relpath(path, root)
        parts = rel.split(os.sep)
        for index, part in enumerate(parts):
            is_file = index == len(parts) - 1
            name = part[:-3] if is_file and part.endswith(".rs") else part
            shown = os.path.join(root, *parts[: index + 1]) + ("" if is_file else "/")
            if shown in seen or not plural(name):
                continue
            seen.add(shown)
            if index == 0 and not is_file and name in ("tests", "examples", "benches"):
                continue
            if index > 0 and not is_file and name == "tests" and parts[0] == "src":
                continue
            report(shown, 0, "R1", "name it in the singular")
        with open(path, encoding="utf-8") as handle:
            lines, _ = lex(handle.read())
        for row, line in enumerate(lines):
            head = strip_attributes(line.code_text)
            declared = MOD_HEAD.match(head)
            if declared and plural(declared.group(4)) and declared.group(4) != "tests":
                report(path, row + 1, "R1", f"module `{declared.group(4)}`: name it in the singular")


# -- Entry -------------------------------------------------------------------

def tracked_sources():
    listing = subprocess.run(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "*.rs"],
        check=True,
        capture_output=True,
    ).stdout.decode()
    # A cached entry replaced by a directory in the working tree is no source file.
    return sorted(
        path for path in set(listing.split("\0"))
        if path and not path.startswith("target/") and os.path.isfile(path)
    )


def fix_paths(operands):
    """Expand the `--fix` operands into the files to rewrite.

    Returns (paths, None), or (None, the first operand that is neither a file
    nor a directory). A file operand stands for itself. A directory stands for
    the sources `tracked_sources()` selects beneath it, so an ignored file or
    one under `target/` is never rewritten through a directory.
    """
    paths = []
    tracked = None
    for operand in operands:
        if os.path.isfile(operand):
            paths.append(operand)
        elif os.path.isdir(operand):
            if tracked is None:
                tracked = tracked_sources()
            root = os.path.abspath(operand)
            paths.extend(
                path for path in tracked
                if os.path.commonpath([os.path.abspath(path), root]) == root
            )
        else:
            return None, operand
    return paths, None


def configured_width():
    """The max_width rustfmt.toml sets, or None when it sets none."""
    if not os.path.exists("rustfmt.toml"):
        return None
    with open("rustfmt.toml", encoding="utf-8") as handle:
        for raw in handle:
            found = re.match(r"\s*max_width\s*=\s*(\S+)", raw)
            if found:
                return found.group(1)
    return None


def main():
    mode = sys.argv[1] if len(sys.argv) > 1 else "style"
    if mode == "--fix":
        options = [arg for arg in sys.argv[2:] if arg.startswith("--")]
        unknown = [arg for arg in options if arg != "--mod-block"]
        if unknown:
            print(f"source-style fix: unknown option {unknown[0]}; the one option is --mod-block",
                  file=sys.stderr)
            return 2
        operands = [arg for arg in sys.argv[2:] if not arg.startswith("--")]
        paths, stray = fix_paths(operands) if operands else (tracked_sources(), None)
        if stray is not None:
            print(f"source-style fix: not a file or directory: {stray}", file=sys.stderr)
            return 2
        return fix_files(paths, "--mod-block" in options)
    if mode not in {"names", "style"}:
        print(f"source-style: unknown mode {mode!r}; use style, names, or --fix", file=sys.stderr)
        return 2
    breaches = []

    def report(path, row, rule, message):
        where = f"{path}:{row}" if row else path
        breaches.append(f"{where}: {rule}: {message}")

    sources = []
    for path in tracked_sources():
        with open(path, encoding="utf-8") as handle:
            text = handle.read()
        lines, literals = lex(text[:-1] if text.endswith("\n") else text)
        if leading_comments_say_generated(lines):
            continue
        sources.append((path, lines, literals))

    if mode == "names":
        check_names([path for path, _, _ in sources], report)
        label = "singular-names"
        rules = "R1"
    else:
        width = configured_width()
        if width is not None and width != str(WIDTH):
            report("rustfmt.toml", 0, "R13", f"max_width is {width}; STD-12 R11 fixes it at {WIDTH}")
        for path, lines, literals in sources:
            check_blank_lines(path, lines, report)
            check_width(path, lines, literals, report)
            check_use_groups(path, lines, report)
            check_use_order(path, lines, report)
            check_skips(path, lines, report)
            check_item_order(path, lines, 0, len(lines), 0, report)
            check_deep_super(path, lines, report)
        label = "source-style"
        rules = "R12, R13, R16, R19, R21, R22, R26, R27"

    if breaches:
        print("\n".join(breaches), file=sys.stderr)
        print(f"{label}: {len(breaches)} breach(es) of STD-12 ({rules})", file=sys.stderr)
        return 1
    print(f"{label}: ok ({len(sources)} files)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
