#!/usr/bin/env python3
"""Inventory unit tests per crate and ratchet them against a checked-in baseline.

A unit test is a `#[test]` (including `#[r#test]`) or `#[<path>::test]`
attribute (such as `#[tokio::test]` or `#[::core::prelude::v1::test]`) under
`crates/<crate>/src/**`, whether it
sits inline or in a sibling `tests/` directory. Other attributes on the same
line, such as `#[cfg(test)]` or `#[allow(dead_code)]`, do not hide it. This is
the measure the boundary-first retirement used (see
docs/design-patterns/test_strategy.md), so the numbers stay comparable.

  unit-test-inventory.py                          print the inventory as JSON
  unit-test-inventory.py --check BASELINE         fail when a test is not admitted
  unit-test-inventory.py --write-baseline BASELINE  record the current test identities
"""

import argparse
import json
import os
import tempfile
import re
import stat
import sys
from collections import Counter
from pathlib import Path

SCHEMA_VERSION = 2
# Not anchored at the start of the line: `#[cfg(test)] #[test]` is still a test.
TEST_ATTRIBUTE = re.compile(r"#\[(?:::)?(?:(?:r#)?[A-Za-z_][A-Za-z0-9_]*::)*(?:r#)?test\b")
FUNCTION = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?"
    # The header is matched against `rust_code_only` output, where every
    # string literal (including an `extern \"ABI\"`) is blanked to spaces,
    # so the quoted ABI can never be present. Accept a bare `extern` (the
    # masked form) as well as `extern \"ABI\"` (the unmasked form).
    r"(?:(?:const|async|unsafe)\s+|extern(?:\s+\"[^\"]*\")?\s+)*"
    r"fn\s+(r#)?([^\s(<{]+)"
)
RUST_TOKEN = re.compile(
    r'''(?P<comment>//[^\n]*|/\*)|(?P<raw>(?:br|cr|r)(?P<hashes>\#*)")|'''
    r'''(?P<literal>(?:b|c)?"(?:\\.|[^"\\])*"|'''
    r'''b?'(?:\\(?:u\{[0-9A-Fa-f_]+\}|x[0-9A-Fa-f]{2}|.)|[^'\\\n])')|'''
    r'''(?:r\#)?[A-Za-z_]\w*|\s+|.''',
    re.DOTALL,
)
BLOCK_COMMENT_EDGE = re.compile(r"/\*|\*/")
DEFAULT_ROOT = Path(__file__).resolve().parents[2]


def rust_code_only(text):
    """Mask Rust literals and nested comments, preserving source line numbers.

    Consume identifiers atomically so raw identifiers and lifetimes do not
    start strings. Quotes and comment delimiters inside literals are data.
    """
    chunks = []
    index = 0
    while index < len(text):
        token = RUST_TOKEN.match(text, index)
        end = token.end()
        if token["raw"] is not None:
            closer = '"' + token["hashes"]
            closing = text.find(closer, end)
            if closing < 0:
                raise ValueError("unterminated Rust raw string")
            end = closing + len(closer)
        elif token[0] == "/*":
            depth = 1
            for edge in BLOCK_COMMENT_EDGE.finditer(text, end):
                depth += 1 if edge[0] == "/*" else -1
                if depth == 0:
                    end = edge.end()
                    break
            else:
                raise ValueError("unterminated Rust block comment")
        chunk = text[index:end]
        if any(token[name] is not None for name in ("comment", "raw", "literal")):
            chunk = re.sub(r"[^\n]+", lambda match: " " * len(match[0]), chunk)
        chunks.append(chunk)
        index = end
    return "".join(chunks)


def test_function_paths(text, relative_path):
    """Associate test attributes with function names, across intervening attributes/comments.

    Like the retirement inventory, this scans source rather than expanding Rust
    macros or evaluating cfg. A test attribute counts wherever it appears on a
    masked line, so an earlier attribute on that line cannot hide it. Keep
    repeated identities: two inline modules in one file may have the same
    function name, and both consume an admission.
    """
    paths = []
    pending = None
    pending_has_code = False
    for number, line in enumerate(rust_code_only(text).splitlines(), 1):
        if TEST_ATTRIBUTE.search(line):
            # Duplicate test attributes on one function are accepted by
            # rustc (warning only); they still name a single test.
            if pending is not None:
                if pending_has_code:
                    raise ValueError(f"{relative_path}:{pending}: test attribute has no function name")
                # Otherwise this is another attribute on the same function;
                # keep the first pending line and fall through to the header
                # check below (a same-line `#[test] fn` still names the test).
            else:
                pending = number
        if pending is not None:
            # Also accept attributes and the function header on the same line.
            header = line
            while True:
                stripped = re.sub(r"^\s*#\[.*?\]\s*", "", header)
                if stripped == header:
                    break
                header = stripped
            function = FUNCTION.match(header)
            if function and function.group(2).isidentifier():
                paths.append(f"{relative_path}::{function.group(1) or ''}{function.group(2)}")
                pending = None
                pending_has_code = False
            elif header.strip():
                # A non-empty remainder that is not a function header is an
                # unnameable item (macro call, const/static, `extern crate`,
                # ...) or a split-header fragment. Remember it so a later
                # test attribute fails with the first location instead of
                # silently dropping the first test. Pure attribute, comment
                # (masked to spaces) and blank lines leave this unset, so
                # stacked attributes on one function still count once.
                pending_has_code = True
    if pending is not None:
        raise ValueError(f"{relative_path}:{pending}: test attribute has no function name")
    return paths


def inventory(root):
    crates = {}
    for crate_dir in sorted((root / "crates").iterdir()):
        src = crate_dir / "src"
        if not src.is_dir():
            continue
        paths = []
        test_file_lines = 0
        for path in sorted(src.rglob("*.rs")):
            text = path.read_text(encoding="utf-8")
            paths.extend(test_function_paths(text, path.relative_to(src).as_posix()))
            if "tests" in path.relative_to(src).parts[:-1]:
                test_file_lines += len(text.splitlines())
        crates[crate_dir.name] = {"test_functions": len(paths), "test_file_lines": test_file_lines,
                                  "test_function_paths": sorted(paths)}
    return {"schema_version": SCHEMA_VERSION, "crates": crates}


def baseline_of(inventory_doc):
    return {
        "schema_version": SCHEMA_VERSION,
        "crates": {name: {"test_function_paths": counts["test_function_paths"]}
                   for name, counts in inventory_doc["crates"].items()},
    }


def load_baseline(path):
    baseline = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(baseline, dict) or baseline.get("schema_version") != SCHEMA_VERSION:
        raise ValueError(f"{path}: expected schema_version {SCHEMA_VERSION}")
    crates = baseline.get("crates")
    if not isinstance(crates, dict):
        raise ValueError(f"{path}: expected a crates object")
    for name, entry in crates.items():
        paths = entry.get("test_function_paths") if isinstance(entry, dict) else None
        if not isinstance(paths, list) or any(not isinstance(value, str) or not value for value in paths):
            raise ValueError(f"{path}: {name}: expected a test_function_paths array of non-empty strings")
    return crates


def over_baseline(current, baseline_crates):
    failures = []
    for name, counts in current["crates"].items():
        # A crate missing from the baseline has no admitted tests. Stale entries
        # are allowed so deleting tests never requires replenishing the allowance.
        admitted = baseline_crates.get(name, {}).get("test_function_paths", [])
        unadmitted = Counter(counts["test_function_paths"]) - Counter(admitted)
        if unadmitted:
            comparison = "above" if counts["test_functions"] > len(admitted) else "with tests outside"
            failures.append(
                f"unit-test ratchet: {name} has {counts['test_functions']} unit-test functions "
                f"under crates/{name}/src, {comparison} its baseline of {len(admitted)}. New unit tests "
                "must satisfy the workspace guide's test rules (regression checks at a public CLI/API "
                "boundary; no private-function tests) before the baseline is raised: "
                "scripts/test-guards/unit-test-inventory.py --write-baseline scripts/test-guards/unit-test-baseline.json\n"
                + "\n".join(f"  unadmitted: {identity}" for identity in sorted(unadmitted.elements()))
            )
    return failures


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT, help="repository root (default: this checkout)")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", type=Path, metavar="BASELINE", help="fail when a test is not admitted")
    mode.add_argument("--write-baseline", type=Path, metavar="BASELINE", help="write the current test identities as the baseline")
    args = parser.parse_args(argv)

    try:
        current = inventory(args.root)
    except (OSError, ValueError) as error:
        print(f"unit-test ratchet: cannot inventory tests: {error}", file=sys.stderr)
        return 2

    if args.write_baseline:
        temporary = None
        try:
            destination = args.write_baseline
            if destination.is_symlink():
                destination = destination.resolve(strict=True)
            # Resolution proves existence, not type: a FIFO or device would be replaced by os.replace (STD-03 §R29).
            if destination.exists() and not destination.is_file():
                raise OSError(f"{destination} is not a regular file")
            with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=destination.parent,
                                             prefix=f".{destination.name}.", delete=False) as stream:
                temporary = Path(stream.name)
                if destination.is_file():
                    os.fchmod(stream.fileno(), stat.S_IMODE(destination.stat().st_mode))
                stream.write(json.dumps(baseline_of(current), indent=2, sort_keys=True) + "\n")
                # Make the complete temporary file durable before it can replace the baseline (STD-03 §R5).
                stream.flush()
                os.fsync(stream.fileno())
            os.replace(temporary, destination)
            # Sync the parent directory so the rename itself survives a crash (STD-03 §R5).
            directory_fd = os.open(destination.parent, os.O_RDONLY)
            try:
                os.fsync(directory_fd)
            finally:
                os.close(directory_fd)
        except OSError as error:
            print(f"unit-test ratchet: cannot write baseline {args.write_baseline}: {error}", file=sys.stderr)
            return 2
        finally:
            if temporary is not None and temporary.exists():
                try:
                    temporary.unlink()
                except OSError as error:
                    print(f"unit-test ratchet: cannot remove temporary baseline {temporary}: {error}", file=sys.stderr)
        return 0

    if args.check:
        try:
            baseline_crates = load_baseline(args.check)
        except (OSError, ValueError) as error:
            print(f"unit-test ratchet: cannot read baseline: {error}", file=sys.stderr)
            return 2
        failures = over_baseline(current, baseline_crates)
        for failure in failures:
            print(failure, file=sys.stderr)
        if failures:
            return 1
        print("unit-test ratchet passed")
        return 0

    print(json.dumps(current, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
