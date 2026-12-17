#!/usr/bin/env python3
"""Hold the end state of the architecture restructure that no compiler rule holds.

The restructure (docs/design/architecture-restructure/2_design.md §10) ratcheted
counts of its old shape down to zero against a baseline. Every count has now
reached zero and been retired to a hard gate or to Rust visibility; the last,
`worker_or_owner_reads`, retired when the `Role` worker field and the underlying
owner route became crate-private to `orbit-runtime` while the public claimed-owner
routing API (`Run::claim_owner()` / `ClaimOwner::binding()`) keeps exposing the
full binding [ORB-36486]. What stays here is the
unconditional ban on calls of the former global environment accessors
(`composition_env`, `captured_env`, `process_env`) [ORB-36432].

  check-architecture-ratchet.py    fail on any global accessor call

Scope: every non-test Rust source under crates/*/src. A file is test code when
a path component is `tests`, or its name is `tests.rs` or ends in `_tests.rs`.
Inside other files, each item, field, parameter or argument gated by `#[cfg(test)]`
is removed before scanning; the production code after it stays.
Comments and string and char literals are blanked first, so they neither match
nor hide a name. The script reports only: it changes no source.
"""

import argparse
import bisect
import re
import sys
from pathlib import Path

from rust_source import is_test_name, mask_source, strip_test_items

DEFAULT_ROOT = Path(__file__).resolve().parents[2]
CRATES = "crates"

FN_BEFORE = re.compile(r"\bfn\s+$")

# Free accessors of the former global snapshot (§8). Dotted method calls
# are outside this check. Definitions
# (`fn composition_env`, `fn captured_env`, `fn process_env`) are excluded by
# `preceded_by_fn`.
ENV_GLOBAL_ACCESSOR = re.compile(r"\b(composition_env|captured_env|process_env)\s*\(")


def preceded_by_fn(masked, start):
    return FN_BEFORE.search(masked, max(0, start - 16), start) is not None


def preceded_by_dot(masked, start):
    """Whether the call at start is a method call through `.` (spaces allowed)."""
    index = start - 1
    while index >= 0 and masked[index] in " \t\n\r":
        index -= 1
    return index >= 0 and masked[index] == "."


class Source:
    def __init__(self, path, masked):
        self.path = path
        self.masked = masked
        self._newlines = [match.start() for match in re.finditer("\n", masked)]

    def location(self, offset, detail=""):
        line = bisect.bisect_right(self._newlines, offset) + 1
        return f"{self.path}:{line}" + (f" {detail}" if detail else "")


def rust_sources(root):
    sources = []
    for path in sorted((root / CRATES).glob("*/src/**/*.rs")):
        relative = path.relative_to(root).as_posix()
        if any(is_test_name(part) for part in relative.split("/")):
            continue
        masked = strip_test_items(mask_source(path.read_text(encoding="utf-8")))
        sources.append(Source(relative, masked))
    return sources


def global_accessor_calls(sources):
    return [
        source.location(match.start(), match.group(1))
        for source in sources for match in ENV_GLOBAL_ACCESSOR.finditer(source.masked)
        if not preceded_by_fn(source.masked, match.start())
        and not preceded_by_dot(source.masked, match.start())]


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT,
                        help="repository root (default: this checkout)")
    args = parser.parse_args(argv)
    root = args.root.resolve()

    try:
        forbidden = global_accessor_calls(rust_sources(root))
    except (OSError, ValueError) as error:
        print(f"architecture ratchet: cannot scan: {error}", file=sys.stderr)
        return 2
    if forbidden:
        for location in forbidden:
            print(f"{location}: pass the entry environment through composition "
                  "instead of calling a global accessor", file=sys.stderr)
        return 1
    print("architecture ratchet: no global environment accessor calls")
    return 0


if __name__ == "__main__":
    sys.exit(main())
