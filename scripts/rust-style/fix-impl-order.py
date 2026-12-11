#!/usr/bin/env python3
"""Move impl blocks to follow their type, in the order STD-12 R21 reads (STD-12 R21).

Usage: fix-impl-order.py [--dry-run] [PATH...]

Each PATH is a `.rs` file or a directory of them, relative to the directory the command runs in
and inside the repository; one that is neither exits 2 before any file is rewritten. With none,
every tracked or new, not ignored, `.rs` file is read. Generated files are skipped.

In each scope (the file, or an inline `mod`), every impl that R21 assigns to a `struct`, `enum` or
`union` of the scope is moved, whole, to follow that type: inherent impls first, then impls of
standard-library traits, then the rest, each keeping its source order. An impl moves with its doc
comments, comments and attributes, and nothing inside it changes. Items that are not impls keep
their order, and every gap keeps its blank lines unless a move changes the item above it, when one
blank line stands. An impl that names several types of the scope follows the first one defined.

Two further moves keep the module-order guard (`check-rust-module-order.py`, R20) from reading
the same finding as a new one. A type whose impls moved goes, with them, above the first function
of the run of functions and types that stood directly before it, and a `const` that stood right
after a moved impl goes before the scope's first type or function.

Moving an item inside one module scope changes no name resolution, so it is no behaviour change;
`cargo check --workspace --all-targets` is the proof. The one exception is a `macro_rules!` macro,
whose textual scope depends on order: an impl that uses a macro defined above it is not moved
above that macro. It stays where it is, the command names it on stderr and exits 1.

A file is replaced only when the rewrite keeps every non-blank line (the same lines, reordered) and
leaves no R21 finding the checker can read; otherwise it is left unchanged and named on stderr.
`--dry-run` reports the files it would rewrite and rewrites none. Run `cargo fmt` afterwards.
"""

import importlib.util
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
HOISTABLE = {"fn", "struct", "enum", "union", "trait", "type", "impl", "const"}
MACRO_RULES = re.compile(r"^macro_rules!\s*([A-Za-z_][A-Za-z0-9_]*)")


def load_checker():
    path = os.path.join(ROOT, "scripts/rust-style/check-source-style.py")
    spec = importlib.util.spec_from_file_location("check_source_style", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


CHECKER = load_checker()


def tracked_sources():
    listing = subprocess.run(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "*.rs"],
        check=True, capture_output=True,
    ).stdout.decode()
    return sorted(
        path for path in set(listing.split("\0"))
        if path and not path.startswith("target/") and os.path.isfile(path)
    )


def rank(item):
    trait, _ = CHECKER.impl_target(item.header)
    return 0 if trait is None else 1 if CHECKER.is_std_trait(trait) else 2


def macro_pinned(lines, items, assigned_to, order, kept):
    """Impl indexes that would lose sight of a `macro_rules!` macro they use."""
    definitions = {}
    for index, item in enumerate(items):
        found = MACRO_RULES.match(item.head) if item.kind == "other" else None
        if found:
            definitions.setdefault(found.group(1), []).append(index)
    if not definitions:
        return set()
    position = {index: at for at, index in enumerate(order)}
    pinned = set()
    for index in assigned_to:
        item = items[index]
        text = "\n".join(line.code_text for line in lines[item.start : item.end + 1])
        for name, defined in definitions.items():
            if not re.search(r"\b" + re.escape(name) + r"\s*!", text):
                continue
            before = None
            for at in defined:
                if at < index:
                    before = at
                else:
                    break
            after = None
            for at in sorted(defined, key=lambda at: position[at]):
                if position[at] < position[index]:
                    after = at
                else:
                    break
            if before != after:
                pinned.add(index)
                break
    return pinned


def hoist(items, assigned, order):
    """Keep R20's per-item findings where they were, for each type that gained or lost a neighbour.

    The module-order guard (check-rust-module-order.py) names a finding by the item and the
    nearest earlier item of a later group, so a move that changes that neighbour reads as a new
    finding. Where a type group (the type and its impls) is disturbed, a `const` that sat inside
    it goes above the type, and the group goes above the run of functions that stood directly
    before it, so neither the type nor its impls stand after a function.
    """
    for owner, group in sorted(assigned.items()):
        inside = [owner, *group]
        if inside == list(range(owner, owner + len(inside))):
            continue  # the type already stood next to all its impls
        last = max(inside)
        consts = [at for at in range(owner + 1, last) if items[at].kind == "const" and at in order]
        block = [at for at in order if at in inside]
        for at in consts:
            order.remove(at)
        start = order.index(owner)
        order[start:start] = consts
        start = order.index(owner)
        run = start
        reach = start
        while reach > 0 and items[order[reach - 1]].kind in HOISTABLE:
            reach -= 1
            if items[order[reach]].kind == "fn":
                run = reach
        if run < start:
            for at in block:
                order.remove(at)
            order[run:run] = block
    # A `const` that stood right after an impl that moved away is left behind a different
    # function than before; it goes where R20 wants it, before the scope's first type or function.
    moved = {at for group in assigned.values() for at in group}
    for at in range(1, len(items)):
        if items[at].kind == "const" and at - 1 in moved and order[order.index(at) - 1] != at - 1:
            order.remove(at)
            first = next(
                (place for place, other in enumerate(order) if items[other].kind in HOISTABLE - {"const"}),
                len(order),
            )
            order.insert(first, at)
    return order


def plan(lines, items):
    """The new order of `items` (indexes) and the impls left in place for a macro."""
    defined = {}
    for index, item in enumerate(items):
        if item.kind in ("struct", "enum", "union") and item.name is not None:
            defined.setdefault(item.name, index)
    names = set(defined)
    # An impl that already follows a definition of its type stays with it, so a type written
    # twice under different `cfg`s keeps each impl beside the definition it belongs to.
    stays = {}
    for index, item in enumerate(items):
        if item.kind in ("struct", "enum", "union") and item.name is not None:
            at = index + 1
            while (
                at < len(items)
                and items[at].kind == "impl"
                and item.name in CHECKER.owners(items[at], names)
            ):
                stays.setdefault(at, index)
                at += 1
    pinned = set()
    while True:
        assigned = {}
        for index, item in enumerate(items):
            if item.kind != "impl" or index in pinned:
                continue
            owning = CHECKER.owners(item, names)
            if owning:
                target = stays.get(index, min(defined[name] for name in owning))
                assigned.setdefault(target, []).append(index)
        moved = {index for group in assigned.values() for index in group}
        order = []
        for index, item in enumerate(items):
            if index in moved:
                continue
            order.append(index)
            if index in assigned:
                order.extend(sorted(assigned[index], key=lambda at: rank(items[at])))
        if len(order) != len(items):  # an impl owned by a type of its own scope: none lost
            raise AssertionError("reorder lost an item")
        order = hoist(items, assigned, order)
        found = macro_pinned(lines, items, moved, order, assigned)
        if not found - pinned:
            return order, pinned
        pinned |= found


def rewrite_scope(lines, begin, end, depth, notes):
    """The new text rows for lines[begin:end] and 1-based rows of pinned impls in those rows."""
    items = CHECKER.parse_items(lines, begin, end, depth)
    if not items:
        return [line.text for line in lines[begin:end]], set()
    blocks = []
    inner_pinned = {}
    for index, item in enumerate(items):
        block = [line.text for line in lines[item.start : item.end + 1]]
        if item.kind == "mod":
            rows = CHECKER.body_rows(lines, item, depth)
            if rows is not None:
                inner, mod_pinned = rewrite_scope(lines, rows[0], rows[1], depth + 1, notes)
                block = (
                    [line.text for line in lines[item.start : rows[0]]]
                    + inner
                    + [line.text for line in lines[rows[1] : item.end + 1]]
                )
                if mod_pinned:
                    prefix = rows[0] - item.start
                    inner_pinned[index] = {prefix + offset for offset in mod_pinned}
        blocks.append(block)
    gaps = [[line.text for line in lines[items[i - 1].end + 1 : items[i].start]] for i in range(1, len(items))]
    order, pinned = plan(lines, items)
    for index in sorted(pinned):
        notes.append((items[index].head_row + 1, "uses a macro_rules! macro defined above it"))
    out = [line.text for line in lines[begin : items[0].start]]
    pinned_rows = set()
    previous = None
    for index in order:
        if previous is not None:
            out.extend(gaps[index - 1] if index == previous + 1 else [""])
        base = len(out)
        if index in pinned:
            pinned_rows.add(base + (items[index].head_row - items[index].start) + 1)
        if index in inner_pinned:
            pinned_rows.update(base + offset for offset in inner_pinned[index])
        out.extend(blocks[index])
        previous = index
    out.extend(line.text for line in lines[items[-1].end + 1 : end])
    return out, pinned_rows


def r21_findings(path, text):
    """(row, message) pairs for every R21 finding the checker reports on `text`."""
    lines, _ = CHECKER.lex(text[:-1] if text.endswith("\n") else text)
    found = []
    CHECKER.check_item_order(
        path,
        lines,
        0,
        len(lines),
        0,
        lambda _path, row, rule, message: found.append((row, message)) if rule == "R21" else None,
    )
    return found


def fix_file(path, dry_run):
    """(changed, left): whether the file was rewritten, and the impls left in place."""
    with open(path, encoding="utf-8") as handle:
        text = handle.read()
    lines, _ = CHECKER.lex(text[:-1] if text.endswith("\n") else text)
    if CHECKER.leading_comments_say_generated(lines):
        return False, []
    notes = []
    rows, pinned_rows = rewrite_scope(lines, 0, len(lines), 0, notes)
    new_text = "\n".join(rows) + ("\n" if text.endswith("\n") else "")
    left = [(path, row, why) for row, why in notes]
    if new_text == text:
        remaining = [
            (path, row, f"R21: {message}")
            for row, message in r21_findings(path, text)
            if row not in pinned_rows
        ]
        return False, left + remaining
    before = sorted(line for line in text.split("\n") if line.strip())
    after = sorted(line for line in new_text.split("\n") if line.strip())
    if before != after:
        print(f"{path}: not fixed: the rewrite would change a line", file=sys.stderr)
        return False, left + [(path, 0, "rewrite refused")]
    remaining = [
        (row, message)
        for row, message in r21_findings(path, new_text)
        if row not in pinned_rows
    ]
    if remaining:
        print(f"{path}: not fixed: an R21 finding remains after the rewrite", file=sys.stderr)
        return False, left + [
            (path, 0, f"R21 remains (line {row}: {message})" if row else f"R21 remains ({message})")
            for row, message in remaining
        ]
    if not dry_run:
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(new_text)
    return True, left


def resolve(operands, sources, invoked_from):
    """The repository paths of `operands`, each named relative to the directory the command ran in."""
    paths = []
    for operand in operands:
        named = os.path.join(invoked_from, operand)
        relative = os.path.relpath(named, ROOT)
        if relative.startswith(".."):
            return None, operand
        if os.path.isfile(named) and operand.endswith(".rs"):
            paths.append(relative)
        elif os.path.isdir(named):
            prefix = relative.rstrip("/") + "/" if relative != "." else ""
            paths.extend(path for path in sources if path.startswith(prefix))
        else:
            return None, operand
    return sorted(set(paths)), None


def main():
    args = sys.argv[1:]
    dry_run = "--dry-run" in args
    operands = [arg for arg in args if arg != "--dry-run"]
    if any(arg.startswith("--") for arg in operands):
        print("fix-impl-order: the one option is --dry-run", file=sys.stderr)
        return 2
    invoked_from = os.getcwd()
    os.chdir(ROOT)
    sources = tracked_sources()
    paths, stray = resolve(operands, sources, invoked_from) if operands else (sources, None)
    if stray is not None:
        print(f"fix-impl-order: not a Rust file or a directory in the repository: {stray}", file=sys.stderr)
        return 2
    changed = 0
    left = []
    for path in paths:
        did, found = fix_file(path, dry_run)
        changed += did
        left.extend(found)
    for path, row, why in left:
        print(f"{path}:{row}: left in place: {why}" if row else f"{path}: left unchanged: {why}",
              file=sys.stderr)
    verb = "would rewrite" if dry_run else "rewrote"
    print(f"fix-impl-order: {verb} {changed} file(s); {len(left)} impl(s) or file(s) left in place")
    return 1 if left else 0


if __name__ == "__main__":
    sys.exit(main())
