#!/usr/bin/env python3
"""The declared order of orbit-core's apps, and what each app names today.

docs/architecture/orbit-core.md, section "App order", holds one table of the
apps and subsystem units in order, lowest first, with each one's tier and, for
an app or frame module, the apps it names
(docs/design/architecture-restructure/2_design.md §5, "App tiers"). Three gates
read it through this module:

  check-architecture-map.py       every app has a row, and its mod.rs line matches it
  check-dependency-direction.sh   nothing names an app or unit above it, and an
                                  app names only the apps its row lists
  check-architecture-ratchet.py   counts the places that name upward

  app_order.py check-order   fail when an app, frame module or unit names an
                             app or unit above it, or a leaf app names an app
  app_order.py check-names   fail when an app or frame module names an app its
                             row does not list, or lists one it no longer names
  app_order.py names         print what each app and frame module names today

A place is one line where a production source under app/ or unit/ names another
app (`app::<name>`) or unit (`unit::<name>`): an absolute `crate::` path, a
`super::` or `self::` chain resolved from the file's module and its inline
`mod` blocks, or a leaf of a grouped `use` tree, `pub use` included. Test code,
comments and literals are not read. A glob import names the module it globs;
the names it brings in, an alias of `app` or `unit` itself and a name
re-exported through a third module are not followed.
"""

import argparse
import bisect
from collections import namedtuple
from pathlib import Path
import re
import sys

from rust_source import closing, is_test_name, mask_source, strip_test_items, top_delimiter

DEFAULT_ROOT = Path(__file__).resolve().parent.parent
CORE_SRC = "crates/orbit-core/src"
APP_DIR = f"{CORE_SRC}/app"
UNIT_DIR = f"{CORE_SRC}/unit"
FRAME = ("exec", "invocation", "tool_call", "tool_fields")
BINDER = ("port",)
ORDER_PAGE = "docs/architecture/orbit-core.md"
ORDER_HEADING = "App order"
APP_TIERS = ("leaf", "core", "composing")
# The frame is what every app runs against; the binder is the one file that
# names both sides of a port and is exempt. A unit's row places it: a unit
# names nothing above its row, and its Names cell lists no edges.
NAMED_TIERS = APP_TIERS + ("frame",)
ORDERED_TIERS = NAMED_TIERS + ("unit",)
TIERS = NAMED_TIERS + ("binder", "unit")
NO_NAMES = "—"

Row = namedtuple("Row", "name tier names line")
Place = namedtuple("Place", "source target path line")

NAME_CELL = re.compile(r"^`((?:unit::)?[a-z][a-z0-9_]*)`$")
NAMES_ITEM = re.compile(r"^`([a-z][a-z0-9_]*)`$")
TIER_LINE = re.compile(r"^//!\s*Tier:\s*([a-z]+)\.\s*Names:\s*(.*?)\.\s*$")
USE = re.compile(r"(?<![\w:])use\s+")
ANCHORED_PATH = re.compile(
    r"(?<![\w:$])(?:crate|super|self)(?:\s*::\s*[A-Za-z_]\w*)+")
SEGMENT = re.compile(r"[A-Za-z_]\w*")
INLINE_MOD = re.compile(r"(?<![\w:])mod\s+([A-Za-z_]\w*)\s*\{")
TREE_TOKEN = re.compile(r"::|[{},*]|[A-Za-z_]\w*")


class OrderError(ValueError):
    """The declared order is missing or malformed."""


def row_label(name):
    return name if name.startswith("unit::") else f"app::{name}"


def parse_names(cell):
    if cell == NO_NAMES:
        return ()
    names = []
    for item in (part.strip() for part in cell.split(",")):
        match = NAMES_ITEM.fullmatch(item)
        if match is None:
            raise OrderError(f"names must be `{NO_NAMES}` or backticked app names: {cell!r}")
        names.append(match.group(1))
    return tuple(names)


def parse_order(text, label=ORDER_PAGE):
    """Return the rows of the declared order, lowest first."""
    lines = text.splitlines()
    try:
        start = lines.index(f"## {ORDER_HEADING}") + 1
    except ValueError:
        raise OrderError(f"{label}: missing `## {ORDER_HEADING}` section") from None
    rows = []
    seen = set()
    header = None
    for index in range(start, len(lines)):
        stripped = lines[index].strip()
        if stripped.startswith("#"):
            break
        if not stripped.startswith("|"):
            if header is not None:
                break
            continue
        cells = [cell.strip() for cell in stripped.strip("|").split("|")]
        if header is None:
            header = [cell.lower() for cell in cells]
            if header != ["app", "tier", "names"]:
                raise OrderError(f"{label}:{index + 1}: the order table's columns must be "
                                 "App, Tier, Names")
            continue
        if all(re.fullmatch(r":?-{2,}:?", cell) for cell in cells):
            continue
        lineno = index + 1
        if len(cells) != 3:
            raise OrderError(f"{label}:{lineno}: an order row has three cells")
        name_match = NAME_CELL.fullmatch(cells[0])
        if name_match is None:
            raise OrderError(f"{label}:{lineno}: the App cell must be a backticked name: "
                             f"{cells[0]!r}")
        name, tier = name_match.group(1), cells[1]
        if tier not in TIERS:
            raise OrderError(f"{label}:{lineno}: tier of `{name}` must be one of "
                             f"{', '.join(TIERS)}: {tier!r}")
        if (tier == "unit") != name.startswith("unit::"):
            raise OrderError(f"{label}:{lineno}: only a `unit::` row has the tier unit")
        if name in seen:
            raise OrderError(f"{label}:{lineno}: duplicate order row `{name}`")
        seen.add(name)
        try:
            names = parse_names(cells[2]) if tier in NAMED_TIERS else None
        except OrderError as error:
            raise OrderError(f"{label}:{lineno}: `{name}` {error}") from None
        rows.append(Row(name, tier, names, lineno))
    if header is None:
        raise OrderError(f"{label}: the `## {ORDER_HEADING}` section has no table")
    return rows


def read_order(root):
    page = root / ORDER_PAGE
    if not page.is_file():
        raise OrderError(f"{ORDER_PAGE}: missing")
    return parse_order(page.read_text(encoding="utf-8"))


def tier_line(row):
    names = ", ".join(row.names) if row.names else "none"
    return f"//! Tier: {row.tier}. Names: {names}."


def read_tier_line(text):
    """Return (lineno, tier, names) from the leading `//!` block, or None.

    The Tier line may wrap onto the following `//!` lines; it ends at the `.` after its names.
    """
    lines = text.splitlines()
    for index, line in enumerate(lines):
        if not line.startswith("//!"):
            return None
        if not line[3:].lstrip().startswith("Tier:"):
            continue
        joined = line
        follow = index + 1
        while not ("Names:" in joined and joined.rstrip().endswith(".")) \
                and follow < len(lines) and lines[follow].startswith("//!") \
                and lines[follow][3:].strip():
            joined += " " + lines[follow][3:].strip()
            follow += 1
        match = TIER_LINE.match(joined)
        if match is None:
            return index + 1, None, None
        cell = match.group(2).strip()
        names = () if cell == "none" else tuple(part.strip() for part in cell.split(","))
        return index + 1, match.group(1), names
    return None


def module_path(relative):
    """The module path of a source relative to the crate's src, e.g. ['app', 'run']."""
    parts = relative[:-len(".rs")].split("/")
    return parts[:-1] if parts[-1] == "mod" else parts


def inline_mods(masked):
    spans = []
    for match in INLINE_MOD.finditer(masked):
        brace = match.end() - 1
        spans.append((brace, closing(masked, brace), match.group(1)))
    return spans


def module_at(base, spans, offset):
    return base + [name for start, end, name in spans if start < offset < end]


def resolve(module, path):
    """Resolve an anchored path of (segment, offset) pairs to an absolute one.

    Segments taken from the module path carry the offset None.
    """
    head, rest = path[0][0], list(path[1:])
    prefix = [] if head == "crate" else [(name, None) for name in module]
    if head == "super":
        prefix = prefix[:-1]
        while rest and rest[0][0] == "super":
            rest.pop(0)
            prefix = prefix[:-1]
    while rest and rest[0][0] == "self":
        rest.pop(0)
    return prefix + rest


def use_trees(masked, start, stop):
    """Each leaf path of the use tree in masked[start:stop] as [(segment, offset), ...]."""
    tokens = [(match.group(), match.start()) for match in TREE_TOKEN.finditer(masked, start, stop)]
    position = 0

    def tree(prefix):
        nonlocal position
        path = list(prefix)
        while position < len(tokens):
            text, offset = tokens[position]
            if text == "::":
                position += 1
            elif text == "{":
                position += 1
                leaves = []
                while position < len(tokens) and tokens[position][0] != "}":
                    if tokens[position][0] == ",":
                        position += 1
                        continue
                    leaves.extend(tree(path))
                position += 1
                return leaves
            elif text in ("}", ","):
                break
            elif text == "*":
                # A glob names the module its path reaches. In a group, `{*}`
                # leaves the path equal to the prefix, so it cannot fall
                # through to the `path != prefix` test below.
                position += 1
                return [path]
            elif text == "as":
                position += 2
                break
            else:
                path.append((text, offset))
                position += 1
        return [path] if path != prefix else []

    leaves = []
    while position < len(tokens):
        if tokens[position][0] == ",":
            position += 1
            continue
        leaves.extend(tree([]))
        if position < len(tokens) and tokens[position][0] == "}":
            position += 1
    return leaves


def target_of(path, module):
    """The app or unit an anchored path names, with the offset of that segment, or None."""
    if not path or path[0][0] not in ("crate", "super", "self"):
        return None
    absolute = resolve(module, path)
    if len(absolute) < 2 or absolute[0][0] not in ("app", "unit"):
        return None
    segment, offset = absolute[1]
    if offset is None:
        return None
    return (segment if absolute[0][0] == "app" else f"unit::{segment}"), offset


def scan_source(relative, masked):
    """Yield (target, offset) for each app or unit the masked source names."""
    base = module_path(relative)
    spans = inline_mods(masked)
    use_spans = []
    for match in USE.finditer(masked):
        end = top_delimiter(masked, match.end(), len(masked))
        if end == -1:
            continue
        while masked[end] == "{":
            end = top_delimiter(masked, closing(masked, end) + 1, len(masked))
            if end == -1:
                end = len(masked) - 1
                break
        use_spans.append((match.start(), end))
        module = module_at(base, spans, match.start())
        for leaf in use_trees(masked, match.end(), end):
            found = target_of(leaf, module)
            if found:
                yield found
    for match in ANCHORED_PATH.finditer(masked):
        if any(start <= match.start() < end for start, end in use_spans):
            continue
        path = [(segment.group(), segment.start())
                for segment in SEGMENT.finditer(masked, match.start(), match.end())]
        found = target_of(path, module_at(base, spans, match.start()))
        if found:
            yield found


def module_entries(directory):
    """Names of the child modules of a module directory."""
    return {child.stem for child in directory.iterdir()
            if child.name != "mod.rs" and not is_test_name(child.name)
            and (child.is_dir() or child.suffix == ".rs")}


def app_names(root):
    """Every app: each child module of app/ other than the frame and the binder."""
    return module_entries(root / APP_DIR) - set(FRAME) - set(BINDER)


def app_sources(root):
    """Production sources under app/, each with the app or frame module it belongs to."""
    app_dir = root / APP_DIR
    if not app_dir.is_dir():
        raise OrderError(f"{APP_DIR}: missing")
    for path in sorted(app_dir.rglob("*.rs")):
        relative = path.relative_to(root / CORE_SRC).as_posix()
        parts = relative.split("/")
        if len(parts) == 2 and parts[1] == "mod.rs":
            continue
        if any(is_test_name(part) for part in parts[1:]):
            continue
        owner = parts[1][:-len(".rs")] if len(parts) == 2 else parts[1]
        yield owner, path, relative


def unit_sources(root):
    """Production sources under unit/, each with the `unit::<name>` it belongs to."""
    unit_dir = root / UNIT_DIR
    if not unit_dir.is_dir():
        return
    for path in sorted(unit_dir.rglob("*.rs")):
        relative = path.relative_to(root / CORE_SRC).as_posix()
        parts = relative.split("/")
        if len(parts) == 2 and parts[1] == "mod.rs":
            continue
        if any(is_test_name(part) for part in parts[1:]):
            continue
        owner = parts[1][:-len(".rs")] if len(parts) == 2 else parts[1]
        yield f"unit::{owner}", path, relative


def scan(root):
    """Every place where an app, frame module or unit names another app or unit."""
    apps = app_names(root)
    units = {f"unit::{name}" for name in module_entries(root / UNIT_DIR)} \
        if (root / UNIT_DIR).is_dir() else set()
    places = []
    for owner, path, relative in [*app_sources(root), *unit_sources(root)]:
        masked = strip_test_items(mask_source(path.read_text(encoding="utf-8")))
        newlines = [match.start() for match in re.finditer("\n", masked)]
        seen = set()
        for target, offset in scan_source(relative, masked):
            if target == owner or (target not in apps and target not in units):
                continue
            line = bisect.bisect_right(newlines, offset) + 1
            if (target, line) in seen:
                continue
            seen.add((target, line))
            places.append(Place(owner, target, f"{CORE_SRC}/{relative}", line))
    return places


def names_today(places):
    """{source: set of apps it names} from the scanned places."""
    named = {}
    for place in places:
        if not place.source.startswith("unit::") and not place.target.startswith("unit::"):
            named.setdefault(place.source, set()).add(place.target)
    return named


def wrong_direction(rows, places):
    """Places where an app, frame module or unit names an app or unit above it, or a leaf app
    names any app.

    The binder is exempt. A source or target without a row is an OrderError.
    """
    position = {row.name: index for index, row in enumerate(rows)}
    tier = {row.name: row.tier for row in rows}
    wrong = []
    for place in places:
        for name in (place.source, place.target):
            if name not in position:
                raise OrderError(f"{ORDER_PAGE}: `{name}` has no row in the declared order "
                                 f"(named at {place.path}:{place.line})")
        source_tier = tier[place.source]
        if source_tier not in ORDERED_TIERS:
            continue
        leaf_to_app = source_tier == "leaf" and not place.target.startswith("unit::")
        if leaf_to_app or position[place.target] > position[place.source]:
            wrong.append(place)
    return wrong


def name_violations(rows, places):
    """Messages for an app or frame module that names an app its row does not list, or the reverse."""
    named = names_today(places)
    messages = []
    for row in rows:
        if row.tier not in NAMED_TIERS:
            continue
        today = named.get(row.name, set())
        listed = set(row.names)
        for place in places:
            if place.source == row.name and place.target in today - listed:
                messages.append(
                    f"orbit-core app {row.name} names {row_label(place.target)} at "
                    f"{place.path}:{place.line}, which its row in {ORDER_PAGE} does not list; "
                    "add the edge to the row and the app's Tier line, or remove it")
        for stale in sorted(listed - today):
            messages.append(
                f"orbit-core app {row.name} no longer names app::{stale}; remove it from "
                f"its row in {ORDER_PAGE} (line {row.line}) and the app's Tier line")
    return messages


def order_violations(rows, places):
    """Messages for each place that names against the declared order.

    A place whose source or target has no row is skipped here:
    check-architecture-map.py requires a row for every app and unit.
    """
    rowed = {row.name for row in rows}
    places = [place for place in places if place.source in rowed and place.target in rowed]
    return [
        f"orbit-core {row_label(place.source)} names {row_label(place.target)} at "
        f"{place.path}:{place.line}, against the declared order in {ORDER_PAGE}; reach it "
        f"through a port {row_label(place.source)} owns, bound in app::port"
        for place in wrong_direction(rows, places)]


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=("check-order", "check-names", "names"))
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT,
                        help="repository root (default: this checkout)")
    args = parser.parse_args(argv)
    root = args.root.resolve()
    try:
        places = scan(root)
        rows = read_order(root) if args.command != "names" else None
        messages = order_violations(rows, places) if args.command == "check-order" \
            else name_violations(rows, places) if args.command == "check-names" else []
    except (OSError, UnicodeError, OrderError) as error:
        print(f"app order: {error}")
        return 2
    if args.command == "names":
        for source, targets in sorted(names_today(places).items()):
            print(f"{source}: {', '.join(sorted(targets))}")
        return 0
    if messages:
        print("\n".join(messages))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
