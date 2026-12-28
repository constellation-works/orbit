"""R12 blank-line checking, unit scanning, and test-only module detection."""

from .lex import (
    IMPL_HEAD,
    MOD_HEAD,
    USE_HEAD,
    attribute_end,
    cfg_tokens,
    is_comment_only,
    module_header_end,
    parse_cfg,
    strip_attributes,
)


def check_blank_lines(path, lines, report):
    begin = module_header_end(lines)
    if begin and begin < len(lines) and not lines[begin].is_blank():
        report(path, begin + 1, "R12", "no blank line after the module documentation")
    scan_units(path, lines, begin, len(lines), 0, "module", report)


def unit_last_row(lines, head_row, end, depth):
    """The last row of the item whose head is at `head_row`, within lines[:end].

    Prefer the Rust parser. For shared lines or an incomplete parse, look for a `;`
    or closing brace at `depth`. A following row that opens with `.` or `?` continues
    the expression, as in `Pair { .. }\n.value();`.
    Comment-only rows between the closing row and the continuation belong to the
    item, as in `Pair { .. }\n// why\n.value();`.
    """
    parsed_end = lines[head_row].item_end
    if parsed_end is not None and parsed_end < end:
        return parsed_end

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
