"""Shared Rust source scanning helpers.

`mask_source` blanks comments and string and char literals while keeping
newlines and offsets. The architecture scans also blank each item, field,
parameter, argument or variant gated by `#[cfg(test)]`, so later pattern and
bracket matches see production code only.
The independent mask is shared by check-architecture-ratchet.py, app_order.py,
and check-too-many-arguments.py; the latter counts attributes in test items too.
"""

import re

TOKEN = re.compile(r"//|/\*|(?<!\w)[bc]?r(#*)\"|\"|'")
CHAR_LITERAL = re.compile(r"'(?:\\(?:u\{[^}\n]*\}|x[0-9a-fA-F]{2}|.)|[^\\'\n])'")
STRING_CLOSE = re.compile(r"\\[\s\S]|\"")
BLOCK_DELIMITER = re.compile(r"/\*|\*/")
CFG_ATTRIBUTE = re.compile(r"#\s*\[\s*cfg\s*\(")
CFG_TOKEN = re.compile(r"[A-Za-z_][A-Za-z_0-9]*|[(),=]")
CFG_MAX_DEPTH = 64
CFG_MAX_ATOMS = 16
ITEM_DELIMITER = re.compile(r"[;{(\[]")
BRACKET = {"{": re.compile(r"[{}]"), "(": re.compile(r"[()]"), "[": re.compile(r"[\[\]]")}


def blank(text):
    return re.sub(r"[^\n]", " ", text)


def _block_comment_end(text, start):
    depth = 0
    for match in BLOCK_DELIMITER.finditer(text, start):
        depth += 1 if match.group() == "/*" else -1
        if depth == 0:
            return match.end()
    return len(text)


def _string_end(text, start):
    for match in STRING_CLOSE.finditer(text, start):
        if match.group() == '"':
            return match.end()
    return len(text)


def mask_source(text):
    """Blank comments and literals, keeping every offset and newline."""
    pieces = []
    pos = 0
    while True:
        match = TOKEN.search(text, pos)
        if match is None:
            break
        pieces.append(text[pos:match.start()])
        token = match.group(0)
        if token == "//":
            end = text.find("\n", match.end())
            end = len(text) if end == -1 else end
        elif token == "/*":
            end = _block_comment_end(text, match.start())
        elif match.group(1) is not None:
            terminator = '"' + match.group(1)
            close = text.find(terminator, match.end())
            end = len(text) if close == -1 else close + len(terminator)
        elif token == '"':
            end = _string_end(text, match.end())
        else:
            char = CHAR_LITERAL.match(text, match.start())
            if char is None:  # a lifetime or a label: keep the quote
                pieces.append("'")
                pos = match.end()
                continue
            end = char.end()
        pieces.append(blank(text[match.start():end]))
        pos = end
    pieces.append(text[pos:])
    return "".join(pieces)


def closing(text, open_index, stop=None):
    """Offset of the bracket closing the one at open_index (stop - 1 when unclosed)."""
    stop = len(text) if stop is None else stop
    opener = text[open_index]
    depth = 0
    for match in BRACKET[opener].finditer(text, open_index, stop):
        depth += 1 if match.group() == opener else -1
        if depth == 0:
            return match.start()
    return stop - 1


def top_delimiter(text, start, stop):
    """Offset of the first `;` or `{` outside parentheses and brackets, or -1."""
    index = start
    while True:
        match = ITEM_DELIMITER.search(text, index, stop)
        if match is None:
            return -1
        if match.group() in ";{":
            return match.start()
        index = closing(text, match.start(), stop) + 1


def _cfg_expression(masked):
    """Parse the small boolean expression language used by Rust `cfg` items."""
    tokens = [match.group() for match in CFG_TOKEN.finditer(masked)]
    position = 0
    atom_id = 0

    def atom():
        nonlocal position, atom_id
        words = []
        while position < len(tokens) and tokens[position] not in (",", ")"):
            words.append(tokens[position])
            position += 1
        if words == ["test"]:
            return ("var", "test")
        atom_id += 1
        # Unknown cfg atoms are independent. This over-approximates possible
        # production configurations, so it can miss an optimization but never
        # hides an item that could be compiled without `test`.
        return ("var", f"atom-{atom_id}")

    def expression(depth=0):
        nonlocal position
        if depth > CFG_MAX_DEPTH:
            raise ValueError("cfg expression is too deep")
        if position >= len(tokens):
            raise ValueError("missing cfg expression")
        name = tokens[position]
        if name not in ("all", "any", "not") or position + 1 >= len(tokens) \
                or tokens[position + 1] != "(":
            return atom()
        position += 2
        children = []
        if position < len(tokens) and tokens[position] != ")":
            while True:
                children.append(expression(depth + 1))
                if position >= len(tokens) or tokens[position] != ",":
                    break
                position += 1
                if position < len(tokens) and tokens[position] == ")":
                    break
        if position >= len(tokens) or tokens[position] != ")":
            raise ValueError("unclosed cfg expression")
        position += 1
        if name == "not":
            if len(children) != 1:
                raise ValueError("cfg not requires one expression")
            return ("not", children[0])
        return (name, tuple(children))

    result = expression()
    if position != len(tokens):
        raise ValueError("unexpected cfg tokens")
    return result


def _can_match_without_test(expression):
    """Whether a cfg expression can be true when the built-in `test` is false."""
    variables = set()

    def collect(node):
        kind = node[0]
        if kind == "var":
            if node[1] != "test":
                variables.add(node[1])
        elif kind == "not":
            collect(node[1])
        else:
            for child in node[1]:
                collect(child)

    collect(expression)

    def value(node, assignment):
        kind = node[0]
        if kind == "var":
            return False if node[1] == "test" else assignment.get(node[1])
        if kind == "not":
            child = value(node[1], assignment)
            return None if child is None else not child
        children = [value(child, assignment) for child in node[1]]
        if kind == "all":
            if False in children:
                return False
            return True if all(child is True for child in children) else None
        if True in children:
            return True
        return False if all(child is False for child in children) else None

    def satisfiable(assignment):
        current = value(expression, assignment)
        if current is not None:
            return current
        for variable in variables:
            if variable not in assignment:
                assignment[variable] = False
                if satisfiable(assignment):
                    assignment.pop(variable)
                    return True
                assignment[variable] = True
                if satisfiable(assignment):
                    assignment.pop(variable)
                    return True
                assignment.pop(variable)
                return False
        return False

    initial = value(expression, {})
    if initial is not None:
        return initial
    if len(variables) > CFG_MAX_ATOMS:
        # Stay conservative when proving the expression would exceed this
        # small search bound: keep the source visible to production scans.
        return True
    return satisfiable({})


ITEM_KEYWORD = re.compile(
    r"(?:fn|mod|use|struct|enum|impl|trait|const|static|type|extern|unsafe|async"
    r"|macro_rules|union(?=\s+[A-Za-z_]))\b")
FURTHER_ATTRIBUTE = re.compile(r"\s*#\s*\[")
VISIBILITY = re.compile(r"\s*(?:pub\b\s*(?:\([^()]*\))?\s*)?")
ELEMENT_DELIMITER = re.compile(r"[;,{(\[)}\]<>]")
CLOSURE_START = re.compile(r"\s*(?:(?:async|move|static)\b\s*)*\|")
# A parameter list never holds `=>`, `;` or an unmatched closer: a leading `|`
# that reaches one is a match-arm pattern, not a closure.
CLOSURE_PARAM_DELIMITER = re.compile(r"[|(\[{;)}\]]|=>")
CONTINUES_AFTER_BLOCK =re.compile(r"[,;)}\]?.]|else\b")


def _bracket_parents(masked, positions):
    """The opening bracket enclosing each offset in `positions` (sorted), or None."""
    parents = {}
    stack = []
    wanted = iter(positions)
    target = next(wanted, None)
    for match in re.finditer(r"[(){}\[\]]", masked):
        while target is not None and target < match.start():
            parents[target] = stack[-1] if stack else None
            target = next(wanted, None)
        if match.group() in "({[":
            stack.append(match.group())
        elif stack:
            stack.pop()
    while target is not None:
        parents[target] = stack[-1] if stack else None
        target = next(wanted, None)
    return parents


def _skip_attributes(masked, index):
    """Offset after any further attributes and a visibility that start at index."""
    while True:
        match = FURTHER_ATTRIBUTE.match(masked, index)
        if match is None:
            break
        index = closing(masked, match.end() - 1) + 1
    return VISIBILITY.match(masked, index).end()


def _generic_open(text, index):
    """Whether the `<` at index opens generic arguments (`Vec<`, `::<`), not a comparison."""
    return index > 0 and (text[index - 1].isalnum() or text[index - 1] in "_:") \
        and text[index + 1:index + 2] not in ("=", "<")


def _closure_params_end(masked, start):
    """Offset just past the `|...|` parameter list of a closure starting at start, else start.

    Commas inside the list do not separate elements, so an element that is a
    closure must skip it before looking for its boundary. A leading `|` that
    reaches `=>`, `;` or an unmatched closer starts a match-arm pattern, not a
    closure, so the element start is returned.
    """
    match = CLOSURE_START.match(masked, start)
    if match is None:
        return start
    index = match.end()
    if masked.startswith("||", match.end() - 1):
        return match.end() + 1
    while True:
        found = CLOSURE_PARAM_DELIMITER.search(masked, index)
        if found is None:
            return start
        if found.group() == "|":
            return found.end()
        if found.group() in ("=>", ";", ")", "}", "]"):
            return start
        index = closing(masked, found.start()) + 1


def _element_end(masked, start, parent):
    """Offset just past the field, parameter, argument, variant or statement at start.

    It ends before the `,` or closing bracket that follows it, or after its `;`.
    A block ends it only in a statement position, where nothing continues the
    expression after the block.
    """
    angle = 0
    index = _closure_params_end(masked, start)
    while True:
        match = ELEMENT_DELIMITER.search(masked, index)
        if match is None:
            return len(masked)
        char = match.group()
        at = match.start()
        if char in "([{":
            end = closing(masked, at) + 1
            if char == "{" and parent == "{" and angle == 0:
                follow = re.compile(r"\s*").match(masked, end).end()
                if not CONTINUES_AFTER_BLOCK.match(masked, follow):
                    return end
            index = end
        elif char == "<":
            angle += 1 if _generic_open(masked, at) else 0
            index = at + 1
        elif char == ">":
            if angle and masked[at - 1:at] not in ("-", "="):
                angle -= 1
            index = at + 1
        elif angle and char == ",":
            index = at + 1
        elif char == ";":
            return at + 1
        else:  # `,` or an unmatched closing bracket
            return at


def _item_end(masked, start):
    delimiter = top_delimiter(masked, start, len(masked))
    if delimiter == -1:
        return len(masked)
    if masked[delimiter] == ";":
        return delimiter + 1
    return closing(masked, delimiter) + 1


def _cfg_test_only_spans(masked):
    """Spans of the attribute and the single element it gates, for cfg(test)-only attributes.

    An item runs to its `;` or block. A field, parameter, argument or variant
    runs to the `,` or closing bracket after it, so the code that follows the
    element stays visible.
    """
    candidates = []
    for match in CFG_ATTRIBUTE.finditer(masked):
        open_paren = match.end() - 1
        close_paren = closing(masked, open_paren)
        if close_paren < open_paren or masked[close_paren] != ")":
            continue
        end_attribute = re.match(r"\s*\]", masked[close_paren + 1:])
        if end_attribute is None:
            continue
        try:
            expression = _cfg_expression(masked[open_paren + 1:close_paren])
        except ValueError:
            continue
        if _can_match_without_test(expression):
            continue
        candidates.append((match.start(), close_paren + 1 + end_attribute.end()))
    parents = _bracket_parents(masked, [start for start, _ in candidates])
    for start, attribute_end in candidates:
        parent = parents[start]
        body = _skip_attributes(masked, attribute_end)
        if parent in ("(", "[") or (parent == "{" and not ITEM_KEYWORD.match(masked, body)):
            end = _element_end(masked, body, parent)
        else:
            end = _item_end(masked, attribute_end)
        yield start, end


def strip_test_items(masked):
    """Blank every item whose cfg requires the `test` build configuration."""
    spans = []
    spans.extend(_cfg_test_only_spans(masked))
    pieces = []
    pos = 0
    for start, end in sorted(spans):
        if end <= pos:
            continue
        start = max(start, pos)
        pieces.append(masked[pos:start])
        pieces.append(blank(masked[start:end]))
        pos = end
    pieces.append(masked[pos:])
    return "".join(pieces)


def is_test_name(name):
    return name in ("tests", "tests.rs") or name.endswith("_tests.rs")
