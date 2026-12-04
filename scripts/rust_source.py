"""Shared Rust source scanning helpers.

`mask_source` blanks comments and string and char literals while keeping
newlines and offsets. The architecture scans also blank items gated by
`#[cfg(test)]`, so later pattern and bracket matches see production code only.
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
                    raise ValueError("trailing cfg comma")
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


def _cfg_test_only_spans(masked):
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
        attribute_end = close_paren + 1 + end_attribute.end()
        delimiter = top_delimiter(masked, attribute_end, len(masked))
        if delimiter == -1:
            end = len(masked)
        elif masked[delimiter] == ";":
            end = delimiter + 1
        else:
            end = closing(masked, delimiter) + 1
        yield match.start(), end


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
