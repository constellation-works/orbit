"""Lexer, comment classification, attribute stripping, and cfg predicate parsing."""

import re

GENERATED = "@generated"

MOD_HEAD = re.compile(r"^(pub(\([^)]*\))?\s+)?mod\s+(r#)?([A-Za-z_][A-Za-z0-9_]*)\s*([;{])")
USE_HEAD = re.compile(r"^(pub(\([^)]*\))?\s+)?use\b")
IMPL_HEAD = re.compile(r"^((unsafe|default)\s+)*impl\b")
VIS = r"(?:pub(?:\s*\([^)]*\))?\s+)?"
TYPE_HEAD = re.compile(r"^" + VIS + r"(struct|enum|union)\s+(?:r#)?([A-Za-z_][A-Za-z0-9_]*)")
RAW_STRING = re.compile(r'(?:b|c)?r(#*)"')
PLAIN_STRING = re.compile(r'(?:b|c)?"')
CHAR_LITERAL = re.compile(r"'(\\(x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}|.)|[^\\'\n])'")
CFG_TOKEN = re.compile(
    r'\s+|//[^\n]*|/\*|(?:b|c)?r(#*)"|(?:b|c)?"(?:\\.|[^"\\])*"|[A-Za-z_][A-Za-z0-9_]*|.',
    re.DOTALL,
)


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
