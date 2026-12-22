"""R27/R12 `--fix` rewriter and R20/R12 mod-block mover."""

import contextlib
import os
import stat
import sys
import tempfile

from .lex import (
    MOD_HEAD,
    is_comment_only,
    leading_comments_say_generated,
    lex,
    module_header_end,
)
from .units import check_blank_lines, is_mod_declaration, test_only_module, units
from .use_order import tree_key, use_blocks, use_statement, version_key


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
