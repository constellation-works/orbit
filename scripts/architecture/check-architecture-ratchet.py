#!/usr/bin/env python3
"""Ratchet the old shape of the architecture restructure.

The restructure (docs/design/architecture-restructure/2_design.md §10) moves
about a thousand operations over many weeks while unrelated work lands daily,
so the old shape can regrow. This check holds the counts of that shape still
falling at or below scripts/architecture/architecture-ratchet-baseline.json, the
pattern of scripts/dashboard/check-dashboard-css-literals.py. Each count names
the open task that takes it to zero; at zero the count is removed and its
end-state gate in §10 holds the rule. Global accessor calls are forbidden even during baseline
updates. Keep that gate when the last count is retired.

  check-architecture-ratchet.py                    check against the baseline
  check-architecture-ratchet.py --list            also print every counted location
  check-architecture-ratchet.py --write-baseline   lower the baseline to the current counts

A count above its baseline fails and names the count. A count below its
baseline also fails until the baseline is lowered in the same change, so the
baseline always states the truth. --write-baseline refuses to raise any count.
The script reports only: it changes no source. Counts at zero cannot increase.

Scope: every non-test Rust source under crates/*/src. A file is test code when
a path component is `tests`, or its name is `tests.rs` or ends in `_tests.rs`.
Inside other files, each item, field, parameter or argument gated by `#[cfg(test)]`
is removed before counting; the production code after it stays.
Comments and string and char literals are blanked first, so they neither match
nor hide a name.
"""

import argparse
import bisect
import json
import re
import sys
from pathlib import Path

from rust_source import is_test_name, mask_source, strip_test_items

SCHEMA_VERSION = 1
DEFAULT_ROOT = Path(__file__).resolve().parents[2]
BASELINE = "scripts/architecture/architecture-ratchet-baseline.json"
CRATES = "crates"
# Each count and the open task that takes it to zero.
DEFINITIONS = {
    # ORB-36485
    "env_process_env_method_calls":
        "calls of a `process_env()` method on a runtime or host value (`.process_env()`)",
    # ORB-36486
    "worker_or_owner_reads":
        "calls that read the worker invocation or the coordination owner",
}

FN_BEFORE = re.compile(r"\bfn\s+$")

# Count patterns.
OWNER_READ = re.compile(
    r"\b(worker_invocation|coordination_write_owner|coordination_task_reads_visible"
    r"|coordination_task_write_refusal)\s*\(")
# The two replacements for direct `std::env` reads (§8): a call that fetches
# the whole captured `Env` at the point of use. The global shape is a free
# call of `composition_env()`, `captured_env()` or `process_env()`; a method
# call through `.` is the other shape and is not counted here. Definitions
# (`fn composition_env`, `fn captured_env`, `fn process_env`) are excluded by
# `preceded_by_fn`.
ENV_GLOBAL_ACCESSOR = re.compile(r"\b(composition_env|captured_env|process_env)\s*\(")
ENV_METHOD = re.compile(r"\.\s*process_env\s*\(")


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


def measure(sources):
    """Return {count key: [location, ...]}; each count is the length of its list."""
    counts = {}
    counts["env_process_env_method_calls"] = [
        source.location(match.start())
        for source in sources for match in ENV_METHOD.finditer(source.masked)]
    counts["worker_or_owner_reads"] = [
        source.location(match.start(), match.group(1))
        for source in sources for match in OWNER_READ.finditer(source.masked)
        if not preceded_by_fn(source.masked, match.start())]
    return counts


def read_baseline(path):
    document = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(document, dict) or document.get("schema_version") != SCHEMA_VERSION:
        raise ValueError(f"{BASELINE}: expected schema_version {SCHEMA_VERSION}")
    counts = document.get("counts")
    if not isinstance(counts, dict):
        raise ValueError(f"{BASELINE}: expected a counts object")
    for key, value in counts.items():
        if type(value) is not int or value < 0:
            raise ValueError(f"{BASELINE}: {key} must be a non-negative integer")
    return counts


def write_baseline(path, counts):
    document = {
        "schema_version": SCHEMA_VERSION,
        "counts": {key: len(locations) for key, locations in sorted(counts.items())},
    }
    path.write_text(json.dumps(document, indent=2) + "\n", encoding="utf-8")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT,
                        help="repository root (default: this checkout)")
    parser.add_argument("--list", action="store_true",
                        help="print every counted location")
    parser.add_argument("--write-baseline", action="store_true",
                        help="lower the baseline to the current counts; refuses any rise")
    args = parser.parse_args(argv)
    root = args.root.resolve()
    baseline_path = root / BASELINE

    try:
        sources = rust_sources(root)
        forbidden = global_accessor_calls(sources)
        if forbidden:
            for location in forbidden:
                print(f"{location}: pass the entry environment through composition "
                      "instead of calling a global accessor", file=sys.stderr)
            return 1
        counts = measure(sources)
    except (OSError, ValueError) as error:
        print(f"architecture ratchet: cannot scan: {error}", file=sys.stderr)
        return 2

    if args.write_baseline:
        try:
            existing = read_baseline(baseline_path) if baseline_path.exists() else {}
        except (OSError, ValueError) as error:
            print(f"architecture ratchet: cannot read baseline: {error}", file=sys.stderr)
            return 2
        rises = [(key, len(locations), existing[key]) for key, locations in counts.items()
                 if key in existing and len(locations) > existing[key]]
        if rises:
            print("architecture ratchet: refusing to raise the baseline; remove the new "
                  "occurrences (--list shows each one):", file=sys.stderr)
            print("\n".join(f"architecture ratchet: {key} is {current}, above its baseline "
                            f"of {admitted}" for key, current, admitted in rises),
                  file=sys.stderr)
            return 1
        write_baseline(baseline_path, counts)
        print(f"architecture ratchet: wrote {BASELINE}")
        return 0

    try:
        baseline = read_baseline(baseline_path)
    except (OSError, ValueError) as error:
        print(f"architecture ratchet: cannot read baseline: {error}", file=sys.stderr)
        return 2
    unlisted = sorted(set(counts) - set(baseline))
    stale = sorted(set(baseline) - set(counts))
    if unlisted or stale:
        print(f"architecture ratchet: {BASELINE} does not list the current counts "
              f"(unlisted: {unlisted or 'none'}; stale: {stale or 'none'})", file=sys.stderr)
        return 2

    if args.list:
        for key, locations in counts.items():
            print(f"{key} ({DEFINITIONS[key]}): {len(locations)}")
            print("\n".join(f"  {location}" for location in locations))

    rises = [(key, len(locations), baseline[key]) for key, locations in counts.items()
             if len(locations) > baseline[key]]
    falls = [(key, len(locations), baseline[key]) for key, locations in counts.items()
             if len(locations) < baseline[key]]
    if rises or falls:
        messages = [f"architecture ratchet: {key} is {current}, above its baseline of {admitted}; "
                    "remove or move the new occurrence (--list shows each counted location)"
                    for key, current, admitted in rises]
        messages += [f"architecture ratchet: {key} is {current}, below its baseline of {admitted}; "
                     "lower the baseline in this change: scripts/architecture/check-architecture-ratchet.py "
                     "--write-baseline"
                     for key, current, admitted in falls]
        print("\n".join(messages), file=sys.stderr)
        return 1

    print(f"architecture ratchet: {len(counts)} counts match the baseline")
    for key, locations in counts.items():
        print(f"  {key}: {len(locations)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
