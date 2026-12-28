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

import os
from pathlib import Path
import re
import subprocess
import sys

# Resolve the sibling package relative to this script so `python3 -I` and
# `importlib.util.spec_from_file_location` both find `source_style/`.
_SCRIPT_DIR = str(Path(__file__).resolve().parent)
if _SCRIPT_DIR not in sys.path:
    sys.path.insert(0, _SCRIPT_DIR)

from source_style import (  # noqa: E402 -- sibling package needs the sys.path insert above
    MOD_HEAD,
    body_rows,
    check_blank_lines,
    check_item_order,
    check_use_order,
    fix_files,
    impl_target,
    is_std_trait,
    leading_comments_say_generated,
    lex,
    module_header_end,
    owners,
    parse_items,
    strip_attributes,
    syntax_spans,
)

__all__ = [
    "body_rows",
    "check_item_order",
    "impl_target",
    "is_std_trait",
    "leading_comments_say_generated",
    "lex",
    "module_header_end",
    "owners",
    "parse_items",
    "syntax_spans",
]

WIDTH = 100
ALLOWED_SINGULARS = {"status", "pass", "process", "access", "progress", "address", "alias"}
URL = re.compile(r"^(//[/!]?|/\*[*!]?|\*)?\s*<?[A-Za-z][A-Za-z0-9+.-]*://\S+?>?[.,;:)]*(\s*\*/)?$")
USE_START = re.compile(r"(?:^|(?<=[;{}\]]))\s*(?:pub(?:\([^)]*\))?\s+)?use\s")
DEEP_SUPER = re.compile(r"\bsuper\s*::\s*(?:\{[^{}]*?\bsuper\b|super\b)")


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


# -- R26 ---------------------------------------------------------------------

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


def check_names(sources, report):
    seen = set()
    for path, lines, _ in sources:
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


def collect_findings(modes):
    """Return (findings, source count), reading this checkout once for all requested modes."""
    breaches = []

    def report(path, row, rule, message):
        breaches.append((path, row, rule, message))

    sources = []
    for path in tracked_sources():
        with open(path, encoding="utf-8") as handle:
            text = handle.read()
        lines, literals = lex(text[:-1] if text.endswith("\n") else text)
        if leading_comments_say_generated(lines):
            continue
        sources.append((path, lines, literals))

    if "names" in modes:
        check_names(sources, report)
    if "style" in modes:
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
    return breaches, len(sources)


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
    breaches, count = collect_findings((mode,))
    if mode == "names":
        label = "singular-names"
        rules = "R1"
    else:
        label = "source-style"
        rules = "R12, R13, R16, R19, R21, R22, R26, R27"

    if breaches:
        for path, row, rule, message in breaches:
            where = f"{path}:{row}" if row else path
            print(f"{where}: {rule}: {message}", file=sys.stderr)
        print(f"{label}: {len(breaches)} breach(es) of STD-12 ({rules})", file=sys.stderr)
        return 1
    print(f"{label}: ok ({count} files)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
