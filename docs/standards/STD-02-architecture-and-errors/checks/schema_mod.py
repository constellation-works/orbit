"""STD-02 §R53: a `schema/mod.rs` defines no function, struct or enum.

Run from the repository root. Walks the tree (skipping `.git`, `target` and
`node_modules`) for every `schema/mod.rs`, removes comments and string and
character literals, and reports each line that declares `fn`, `struct` or
`enum` under any visibility, qualifier or ABI. Exits 0 when clean, 1 with
findings and 2 when a directory or file cannot be read.
"""

import os
import re
import sys

SKIP = {".git", "target", "node_modules"}
RAW = re.compile(r'[bc]?r(#*)"')
CHAR = re.compile(r"'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|[^\n\r])|[^'\\\n\r])'")
DECL = re.compile(r"(?<![\w#])(?:fn|struct|enum)\s+(?:r#)?[^\W\d]\w*")


def strip(text):
    """Blank comments and literals, keeping every newline in place."""
    out, i, n = [], 0, len(text)
    while i < n:
        c = text[i]
        if text.startswith("//", i):
            while i < n and text[i] != "\n":
                i += 1
        elif text.startswith("/*", i):
            # A comment separates tokens, even an empty one: `fn/**/f`.
            depth, i = 1, i + 2
            out.append(" ")
            while i < n and depth:
                if text.startswith("/*", i):
                    depth, i = depth + 1, i + 2
                elif text.startswith("*/", i):
                    depth, i = depth - 1, i + 2
                else:
                    out.append("\n" if text[i] == "\n" else " ")
                    i += 1
        elif c in "rbc" and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] in "_#")) and RAW.match(
            text, i
        ):
            m = RAW.match(text, i)
            end, i = '"' + m.group(1), m.end()
            out.append(" ")
            while i < n:
                if text.startswith(end, i):
                    i += len(end)
                    break
                if text[i] == "\n":
                    out.append("\n")
                i += 1
        elif c == "'":
            m = CHAR.match(text, i)
            if m:
                out.append(" ")
                i = m.end()
            else:
                out.append(c)
                i += 1
        elif c == '"':
            i += 1
            out.append(" ")
            while i < n:
                if text[i] == "\\":
                    if i + 1 < n and text[i + 1] == "\n":
                        out.append("\n")
                    i += 2
                elif text[i] == '"':
                    i += 1
                    break
                else:
                    if text[i] == "\n":
                        out.append("\n")
                    i += 1
        else:
            out.append(c)
            i += 1
    return "".join(out)


def main():
    failed = []

    def on_error(err):
        failed.append(err)

    found = False
    for dirpath, dirnames, filenames in os.walk(".", onerror=on_error):
        dirnames[:] = sorted(d for d in dirnames if d not in SKIP)
        if os.path.basename(dirpath) != "schema" or "mod.rs" not in filenames:
            continue
        path = os.path.relpath(os.path.join(dirpath, "mod.rs"))
        try:
            with open(path, encoding="utf-8") as f:
                text = f.read()
        except (OSError, UnicodeDecodeError) as err:
            failed.append(err)
            continue
        seen = set()
        stripped = strip(text)
        for m in DECL.finditer(stripped):
            line = stripped.count("\n", 0, m.start()) + 1
            if line not in seen:
                seen.add(line)
                found = True
                print(f"STD-02 §R53 {path}:{line}: schema/mod.rs defines a function, struct or enum")
    for err in failed:
        print(f"schema_mod: cannot read: {err}", file=sys.stderr)
    if failed:
        return 2
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
