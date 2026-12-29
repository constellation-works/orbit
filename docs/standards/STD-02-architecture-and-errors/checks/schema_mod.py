"""STD-02 §R53: a `schema/mod.rs` defines no function, struct or enum.

Run from the repository root. Asks git for every tracked or new
`schema/mod.rs` (skipping ignored files, `target` and `node_modules`), removes
comments and string and character literals, and reports each line that declares
`fn`, `struct` or `enum` under any visibility, qualifier or ABI. Exits 0 when
clean, 1 with findings and 2 when git cannot list the files or a file that
exists cannot be read. A file that is gone by the time it is read is skipped.
"""

import os
import re
import subprocess
import sys

SKIP = {"target", "node_modules"}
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


def listed():
    """Every tracked or new `schema/mod.rs`, from git, outside the skipped folders."""
    listing = subprocess.run(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard",
         "--", ":(glob)**/schema/mod.rs"],
        check=True,
        stdout=subprocess.PIPE,
    ).stdout.decode("utf-8")
    return sorted(
        path for path in set(listing.split("\0")) if path and SKIP.isdisjoint(path.split("/"))
    )


def is_gone(path):
    """True when nothing is at `path`; an error other than that is not an answer."""
    try:
        os.lstat(path)
    except (FileNotFoundError, NotADirectoryError):
        return True
    except OSError:
        return False
    return False


def main():
    try:
        paths = listed()
    except (OSError, subprocess.CalledProcessError, UnicodeDecodeError) as err:
        print(f"schema_mod: cannot list the files with git: {err}", file=sys.stderr)
        return 2

    failed = []
    found = False
    for path in paths:
        try:
            with open(path, encoding="utf-8") as f:
                text = f.read()
        except (OSError, UnicodeDecodeError) as err:
            if not is_gone(path):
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
