#!/usr/bin/env python3
"""Rewrite each `super::super…` path to the equivalent `crate::…` path (STD-12 R26).

Usage: fix-super-super.py [--dry-run] [PATH...]

Each PATH is a `.rs` file or a directory of them, absolute or relative to the directory the command
runs in, and inside the repository; one that is outside it, or neither, exits 2 before any file is
rewritten. With none, every tracked or new, not ignored, `.rs` file is rewritten. A file's module
path is always resolved from the whole tree, so naming a few files changes only those.

The module path of a file comes from the crate's `mod` tree: each crate root (a `lib.rs`,
`main.rs`, `build.rs`, `src/bin/*`, `tests/*`, `benches/*` or `examples/*` target, or a path a
`Cargo.toml` names) is read for its `mod x;` declarations, honouring `#[path = "…"]` and an
inline `mod x { … }`. `super` repeated k times from module `a::b::c` names `a::b::c` less its last
k segments, so `super::super::item` there is `crate::a::item`. The edit changes no item the
path names, so it is not a behaviour change; `cargo check --workspace --all-targets` is the
proof. Run `check-source-style.py --fix` afterwards so the R27 groups stay ordered, then
`cargo fmt`.

A chain is left unchanged, and named on stderr, when its meaning is not fixed by the file's place
in the tree: the file is reached under two module paths or from no crate root (`include!`
files), the chain stands in a `macro_rules!` body, it opens a brace group (`super::{super::…}`)
or it climbs past the crate root. The command exits 1 when it left any chain unchanged.
"""

import importlib.util
import os
import re
import subprocess
import sys
import tomllib

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
TOKEN = re.compile(r"[A-Za-z_][A-Za-z0-9_]*|::|[{}()\[\];#!]|\S")
ROOT_TARGETS = ("src/lib.rs", "src/main.rs", "build.rs")
ROOT_DIRS = ("src/bin", "tests", "benches", "examples")


def load_checker():
    path = os.path.join(ROOT, "scripts/rust-style/check-source-style.py")
    spec = importlib.util.spec_from_file_location("check_source_style", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


CHECKER = load_checker()


def tracked_sources():
    listing = subprocess.run(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "*.rs"],
        check=True, capture_output=True,
    ).stdout.decode()
    return sorted(
        path for path in set(listing.split("\0"))
        if path and not path.startswith("target/") and os.path.isfile(path)
    )


def crate_roots(sources):
    """The target root files: by Cargo's conventions, plus each `path` a manifest names."""
    known = set(sources)
    roots = set()
    for manifest in subprocess.run(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "*Cargo.toml"],
        check=True, capture_output=True,
    ).stdout.decode().split("\0"):
        if not manifest:
            continue
        folder = os.path.dirname(manifest)
        join = lambda *parts: os.path.normpath(os.path.join(folder, *parts))
        for target in ROOT_TARGETS:
            if join(target) in known:
                roots.add(join(target))
        for directory in ROOT_DIRS:
            prefix = join(directory) + "/"
            for path in known:
                if path.startswith(prefix):
                    rest = path[len(prefix):]
                    if "/" not in rest or (rest.endswith("/main.rs") and rest.count("/") == 1):
                        roots.add(path)
        with open(manifest, "rb") as handle:
            data = tomllib.load(handle)
        named = [data.get("lib", {})] + [
            entry for key in ("bin", "test", "bench", "example") for entry in data.get(key, [])
        ]
        for entry in named:
            if isinstance(entry, dict) and "path" in entry and join(entry["path"]) in known:
                roots.add(join(entry["path"]))
    return sorted(roots)


class Parsed:
    """What one file says about the module tree and where its `super` chains stand."""

    def __init__(self):
        self.decls = []  # (inline names, module name, path attribute or None)
        self.chains = []  # (start, end, count, inline names, in macro, opens group)


def parse(path):
    with open(path, encoding="utf-8") as handle:
        text = handle.read()
    lines, _ = CHECKER.lex(text)
    code = "\n".join(line.code_text for line in lines)
    if len(code) != len(text):
        return None, text
    tokens = [(m.group(0), m.start()) for m in TOKEN.finditer(code)]
    parsed = Parsed()
    stack = []  # ("mod", name) or ("blk", None)
    pending = []  # attribute texts since the last item boundary
    macro_spans = []
    count = len(tokens)
    index = 0

    def matching(at):
        """The index of the token closing the delimiter opened at `at`."""
        depth = 0
        for scan in range(at, count):
            if tokens[scan][0] in ("(", "[", "{"):
                depth += 1
            elif tokens[scan][0] in (")", "]", "}"):
                depth -= 1
                if depth == 0:
                    return scan
        return count - 1

    def inline_names():
        return [name for kind, name in stack if kind == "mod"]

    while index < count:
        token, offset = tokens[index]
        nxt = tokens[index + 1][0] if index + 1 < count else ""
        prev = tokens[index - 1][0] if index else ""
        if token == "#":
            at = index + 2 if nxt == "!" else index + 1
            if at < count and tokens[at][0] == "[":
                close = matching(at)
                end = tokens[close][1] + 1
                pending.append(text[offset:end])
                index = close + 1
                continue
        elif token == "macro_rules" and nxt == "!" and index + 3 < count:
            opener = index + 3
            close = matching(opener)
            macro_spans.append((offset, tokens[close][1] + 1))
            pending.clear()
        elif token == "mod" and prev != "::" and re.match(r"[A-Za-z_]", nxt or "") and index + 2 < count:
            after = tokens[index + 2][0]
            if after == ";":
                path_attr = None
                for attribute in pending:
                    found = re.search(r'\bpath\s*=\s*"((?:[^"\\]|\\.)*)"', attribute)
                    if found:
                        path_attr = found.group(1)
                parsed.decls.append((inline_names(), nxt, path_attr))
            elif after == "{":
                stack.append(("mod", nxt))
                pending.clear()
                index += 3
                continue
        elif token == "{":
            stack.append(("blk", None))
            pending.clear()
        elif token == "}":
            if stack:
                stack.pop()
            pending.clear()
        elif token == ";":
            pending.clear()
        elif token == "super" and prev != "::":
            last = index
            chain = 1
            while (
                last + 2 < count and tokens[last + 1][0] == "::" and tokens[last + 2][0] == "super"
            ):
                last += 2
                chain += 1
            opens_group = (
                last + 2 < count and tokens[last + 1][0] == "::" and tokens[last + 2][0] == "{"
            )
            if opens_group:
                inner = range(last + 2, matching(last + 2))
                opens_group = any(tokens[scan][0] == "super" for scan in inner)
            end = tokens[last][1] + len("super")
            parsed.chains.append((offset, end, chain, inline_names(), False, opens_group))
            # A group holding `super` is skipped whole: its inner chains are left unchanged too.
            index = matching(last + 2) + 1 if opens_group else last + 1
            continue
        index += 1
    marked = []
    for start, end, chain, names, _, group in parsed.chains:
        within = any(lo <= start < hi for lo, hi in macro_spans)
        marked.append((start, end, chain, names, within, group))
    parsed.chains = marked
    return parsed, text


def resolve_tree(roots, sources):
    """Map each reachable file to its set of module paths; also the parses."""
    known = set(sources)
    modules = {}
    parses = {}
    queue = [(root, (), True) for root in roots]
    while queue:
        path, module, mod_rs = queue.pop()
        if module in modules.setdefault(path, set()):
            continue
        modules[path].add(module)
        if path not in parses:
            parses[path] = parse(path)
        parsed, _ = parses[path]
        if parsed is None:
            continue
        directory = os.path.dirname(path)
        own = directory if mod_rs else path[: -len(".rs")]
        for names, name, path_attr in parsed.decls:
            nested = os.path.join(own, *names) if names else own
            child_module = module + tuple(names) + (name,)
            if path_attr is not None:
                base = os.path.join(directory, *names) if names and mod_rs else nested if names else directory
                child = os.path.normpath(os.path.join(base, path_attr))
                if child in known:
                    queue.append((child, child_module, True))
                continue
            flat = os.path.normpath(os.path.join(nested, name + ".rs"))
            nest = os.path.normpath(os.path.join(nested, name, "mod.rs"))
            if flat in known:
                queue.append((flat, child_module, False))
            elif nest in known:
                queue.append((nest, child_module, True))
    return modules, parses


def repo_path(operand, start):
    """The repo-relative path an operand names, or None when it lies outside the repository.

    A relative operand is read from `start`, the directory the command ran in. Both sides go
    through symlinks (macOS's /var is one), so a directory matches however it is spelled.
    """
    absolute = os.path.realpath(os.path.join(start, operand))
    root = os.path.realpath(ROOT)
    if os.path.commonpath([absolute, root]) != root:
        return None
    return os.path.relpath(absolute, root)


def selected(operands, sources, start):
    if not operands:
        return list(sources)
    chosen = []
    for operand in operands:
        relative = repo_path(operand, start)
        if relative is None:
            print(f"fix-super-super: outside the repository: {operand}", file=sys.stderr)
            sys.exit(2)
        if os.path.isdir(relative):
            prefix = "" if relative == os.curdir else relative + "/"
            chosen += [path for path in sources if path.startswith(prefix)]
        elif relative in sources:
            chosen.append(relative)
        else:
            print(f"fix-super-super: not a Rust source or directory: {operand}", file=sys.stderr)
            sys.exit(2)
    return sorted(set(chosen))


def main():
    arguments = sys.argv[1:]
    dry_run = "--dry-run" in arguments
    operands = [argument for argument in arguments if argument != "--dry-run"]
    start = os.getcwd()
    os.chdir(ROOT)
    sources = tracked_sources()
    modules, parses = resolve_tree(crate_roots(sources), sources)
    changed = rewritten = left = 0
    for path in selected(operands, sources, start):
        parsed, text = parses.get(path) or parse(path)
        if parsed is None:
            continue
        chains = [chain for chain in parsed.chains if chain[2] >= 2 or chain[5]]
        if not chains:
            continue
        paths = modules.get(path, set())
        edits = []
        for start, end, climb, names, in_macro, group in chains:
            row = text.count("\n", 0, start) + 1
            if len(paths) != 1:
                why = "reached under two module paths" if paths else "not reached from a crate root"
            elif in_macro:
                why = "inside a macro_rules! body"
            elif group:
                why = "opens a brace group with `super`"
            else:
                module = next(iter(paths)) + tuple(names)
                if climb > len(module):
                    why = "climbs past the crate root"
                else:
                    target = module[: len(module) - climb]
                    edits.append((start, end, "crate" + "".join("::" + name for name in target)))
                    continue
            print(f"{path}:{row}: left unchanged: {why}", file=sys.stderr)
            left += 1
        if not edits:
            continue
        for start, end, replacement in sorted(edits, reverse=True):
            text = text[:start] + replacement + text[end:]
        rewritten += len(edits)
        changed += 1
        if not dry_run:
            with open(path, "w", encoding="utf-8", newline="") as handle:
                handle.write(text)
    verb = "would rewrite" if dry_run else "rewrote"
    print(f"fix-super-super: {verb} {rewritten} path(s) in {changed} file(s); left {left}")
    return 1 if left else 0


if __name__ == "__main__":
    sys.exit(main())
