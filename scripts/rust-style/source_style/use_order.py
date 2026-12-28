"""R27 use-order analysis and rustfmt-compatible sort keys."""

import re

from .lex import (
    MOD_HEAD,
    TYPE_HEAD,
    USE_HEAD,
    VIS,
    cfg_tokens,
    lex,
    module_header_end,
    parse_cfg,
    strip_attributes,
)
from .units import units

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
    if len(expanded) == len(lines):
        return lines, origins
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
