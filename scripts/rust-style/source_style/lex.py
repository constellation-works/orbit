"""Project Rust syntax spans onto source lines and read cfg predicates."""

from bisect import bisect_right
import re

from .syntax import syntax_spans

GENERATED = "@generated"

MOD_HEAD = re.compile(r"^(pub(\([^)]*\))?\s+)?mod\s+(r#)?([A-Za-z_][A-Za-z0-9_]*)\s*([;{])")
USE_HEAD = re.compile(r"^(pub(\([^)]*\))?\s+)?use\b")
IMPL_HEAD = re.compile(r"^((unsafe|default)\s+)*impl\b")
VIS = r"(?:pub(?:\s*\([^)]*\))?\s+)?"
TYPE_HEAD = re.compile(r"^" + VIS + r"(struct|enum|union)\s+(?:r#)?([A-Za-z_][A-Za-z0-9_]*)")
CFG_TOKEN = re.compile(
    r'\s+|//[^\n]*|/\*|(?:b|c)?r(#*)"|(?:b|c)?"(?:\\.|[^"\\])*"|[A-Za-z_][A-Za-z0-9_]*|.',
    re.DOTALL,
)


class Line:
    """The source and syntax information for one line."""

    def __init__(self, text, start):
        self.text = text
        self.start = start  # offset of the line's first character in the file
        self.start_depth = 0  # delimiter depth before the line's first character
        self.end_depth = 0
        self.code = []  # the line with comments and literal contents blanked
        self.closes = []  # depths a `;` or a closing `}` on the line returns to
        self.comments = []  # (kind, text) of each comment piece on the line
        self.starts_in_comment = False
        self.outer_doc_columns = []
        self.item_end = None  # last row of a parsed item that starts here

    @property
    def has_code(self):
        return "".join(self.code).strip() != ""

    @property
    def code_text(self):
        return "".join(self.code)

    def is_blank(self):
        return self.text.strip() == "" and not self.starts_in_comment


def lex(text):
    """Return source lines with Rust trivia masked and the original string spans."""
    syntax = syntax_spans(text)
    lines = []
    offset = 0
    for raw in text.split("\n"):
        lines.append(Line(raw, offset))
        offset += len(raw) + 1
    starts = [line.start for line in lines]

    def row_of(position):
        return bisect_right(starts, position) - 1

    masked = list(text)
    literals = []
    for start, end, kind in syntax["trivia"]:
        first, last = row_of(start), row_of(end - 1)
        if kind == "string":
            literals.append((start, end))
        for row in range(first, last + 1):
            line = lines[row]
            lo = max(start, line.start)
            hi = min(end, line.start + len(line.text))
            masked[lo:hi] = " " * (hi - lo)
            if kind not in ("string", "char"):
                line.comments.append((kind, text[lo:hi]))
                line.starts_in_comment |= row > first
                if kind == "outer_doc":
                    line.outer_doc_columns.append(lo - line.start)
        if kind == "string":
            masked[start] = masked[end - 1] = '"'

    depth = 0
    for line in lines:
        line.start_depth = depth
        line.code = masked[line.start : line.start + len(line.text)]
        for char in line.code:
            if char in "{([":
                depth += 1
            elif char in "})]":
                depth -= 1
            if char in "};":
                line.closes.append(depth)
        line.end_depth = depth

    for start, end in syntax["items"]:
        first, last = row_of(start), row_of(end - 1)
        prefix = masked[lines[first].start:start]
        suffix = masked[end : lines[last].start + len(lines[last].text)]
        # A line-based unit can use exact parser bounds when its head and end
        # lines are its own. Keep shared lines under the fixer's boundary checks.
        if not strip_attributes("".join(prefix)) and not "".join(suffix).strip():
            lines[first].item_end = last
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
