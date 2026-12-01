"""Mask Rust source for the line-based architecture scans.

Comments and string and char literals become spaces (newlines kept), and items
gated by `#[cfg(test)]` are blanked, so every later pattern and bracket match
sees production code only, at its original offsets. Shared by
check-architecture-ratchet.py and app_order.py.
"""

import re

TOKEN = re.compile(r"//|/\*|(?<!\w)[bc]?r(#*)\"|\"|'")
CHAR_LITERAL = re.compile(r"'(?:\\(?:u\{[^}\n]*\}|x[0-9a-fA-F]{2}|.)|[^\\'\n])'")
STRING_CLOSE = re.compile(r"\\[\s\S]|\"")
BLOCK_DELIMITER = re.compile(r"/\*|\*/")
CFG_TEST = re.compile(r"#\[cfg\(test\)\]")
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


def strip_test_items(masked):
    """Blank every item gated by #[cfg(test)]; only production code is counted."""
    spans = []
    for match in CFG_TEST.finditer(masked):
        delimiter = top_delimiter(masked, match.end(), len(masked))
        if delimiter == -1:
            end = len(masked)
        elif masked[delimiter] == ";":
            end = delimiter + 1
        else:
            end = closing(masked, delimiter) + 1
        spans.append((match.start(), end))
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
