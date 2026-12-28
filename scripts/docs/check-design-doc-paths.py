#!/usr/bin/env python3
"""Check frontmatter `paths:` declarations in `docs/design/*/2_design.md`.

Two checks run together:
1. Dead-path check (blocking, exit 1): every entry in a design doc's YAML
   frontmatter `paths:` list must match at least one tracked file.
2. Diff-scoped overlap notice (advisory, exit 0): against `--base`,
   `CI_TEST_BASE`, or the `agent-main` merge-base, report every untouched
   `docs/design/*/2_design.md` whose `paths:` match a changed file so code
   changes review their owning design doc before contract drift accumulates.
   When the default `agent-main` ref resolves but shares no ancestor with
   HEAD, report overlap coverage as unavailable instead of silently
   skipping the overlap scan; an absent `agent-main` still skips silently.
"""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys

import yaml

from removal_diff_base import comparison_base


ROOT = Path(__file__).resolve().parents[2]
DESIGN_DOC_GLOB = "docs/design/*/2_design.md"
WEBSITE_MANIFEST = "scripts/docs/website-doc-paths.json"
WEBSITE_PREFIX = "website/src/content/docs/"
MAX_LISTED_MATCHES = 8
GLOB_CHARS = frozenset("*?[")


def git(repo: Path, *arguments: str) -> subprocess.CompletedProcess[bytes]:
    """Run Git in `repo` with optional locks disabled and raw byte output."""
    return subprocess.run(
        ["git", "-C", str(repo), *arguments],
        env=dict(os.environ, GIT_OPTIONAL_LOCKS="0"),
        capture_output=True,
    )


def git_text(repo: Path, *arguments: str) -> subprocess.CompletedProcess[str]:
    """Run Git in `repo` with optional locks disabled and text output."""
    return subprocess.run(
        ["git", "-C", str(repo), *arguments],
        env=dict(os.environ, GIT_OPTIONAL_LOCKS="0"),
        capture_output=True,
        text=True,
    )


def split_nul_paths(payload: bytes) -> list[str]:
    """Decode NUL-delimited Git path output into unique sorted strings."""
    return sorted({
        entry.decode("utf-8", errors="replace")
        for entry in payload.split(b"\0")
        if entry
    })


def tracked_files(repo: Path, *pathspecs: str) -> list[str]:
    """Return tracked files in `repo`, optionally filtered by pathspecs."""
    args = ["ls-files", "-z"]
    if pathspecs:
        args.extend(["--", *pathspecs])
    result = git(repo, *args)
    if result.returncode != 0:
        detail = result.stderr.decode("utf-8", errors="replace").strip()
        raise RuntimeError(f"git {' '.join(args)} failed: {detail}")
    return split_nul_paths(result.stdout)


def git_paths(repo: Path, *arguments: str) -> set[str]:
    """Run a NUL-delimited Git path listing in `repo` and return its paths."""
    result = git(repo, *arguments)
    if result.returncode != 0:
        detail = result.stderr.decode("utf-8", errors="replace").strip()
        raise RuntimeError(f"git {' '.join(arguments)} failed: {detail}")
    return set(split_nul_paths(result.stdout))


def changed_files(repo: Path, base: str) -> list[str]:
    """Return paths that differ from `base` in the index or working tree, plus untracked paths."""
    # `git diff <base>` compares base with the working tree alone, so a path staged
    # with an edit and then restored to base bytes would cancel out. Compare the
    # index separately; the next commit takes the staged bytes.
    staged = git_paths(repo, "diff", "--cached", "--name-only", "--no-renames", "-z", base, "--")
    unstaged = git_paths(repo, "diff", "--name-only", "--no-renames", "-z", base, "--")
    untracked = git_paths(repo, "ls-files", "--others", "--exclude-standard", "-z")
    return sorted(staged | unstaged | untracked)


def resolve_base(repo: Path, base_arg: str | None) -> tuple[str | None, str | None]:
    """Resolve the diff base commit and any overlap-unavailable notice.

    Returns `(base, unavailable_notice)`. The notice is set only for the
    default `agent-main` fallback when that ref resolves but shares no
    ancestor with HEAD; an absent `agent-main` returns `(None, None)` so
    overlap discovery is skipped silently. Explicit `--base` and
    `CI_TEST_BASE` failures still raise `ValueError` as before.
    """
    def runner(*args: str) -> subprocess.CompletedProcess[str]:
        return git_text(repo, *args)
    if base_arg:
        result = runner("rev-parse", "--verify", f"{base_arg}^{{commit}}")
        if result.returncode != 0:
            raise ValueError(f"cannot resolve --base {base_arg!r} to a commit")
        tip = result.stdout.strip()
        fork = runner("merge-base", tip, "HEAD")
        if fork.returncode == 0 and fork.stdout.strip():
            return fork.stdout.strip(), None
        raise ValueError(
            f"insufficient history: no common ancestor of --base {base_arg!r} and HEAD "
            "in this checkout; fetch enough history to reach it (git fetch --unshallow "
            "in a shallow clone)"
        )
    if os.environ.get("CI_TEST_BASE"):
        return comparison_base(runner), None
    try:
        return comparison_base(runner), None
    except ValueError as exc:
        if str(exc).startswith("insufficient history:"):
            return None, f"design-doc-paths: overlap coverage unavailable: {exc}"
        return None, None


def parse_frontmatter_paths(doc_path: Path, rel_path: str) -> list[str] | None:
    """Return the frontmatter `paths:` list for a design doc, or None if absent."""
    text = doc_path.read_text(encoding="utf-8")
    lines = text.splitlines()
    if not lines or lines[0] != "---":
        return None
    end_index = None
    for index in range(1, len(lines)):
        if lines[index] == "---":
            end_index = index
            break
    if end_index is None:
        raise ValueError(f"{rel_path}: unterminated YAML frontmatter")
    raw_yaml = "\n".join(lines[1:end_index])
    try:
        data = yaml.safe_load(raw_yaml)
    except yaml.YAMLError as exc:
        raise ValueError(f"{rel_path}: invalid YAML frontmatter: {exc}") from exc
    if data is None:
        return None
    if not isinstance(data, dict):
        raise ValueError(f"{rel_path}: YAML frontmatter must be a mapping")
    if "paths" not in data or data["paths"] is None:
        return None
    raw_paths = data["paths"]
    if not isinstance(raw_paths, list):
        raise ValueError(f"{rel_path}: frontmatter 'paths' must be a list of strings")
    entries: list[str] = []
    for item in raw_paths:
        if not isinstance(item, str) or not item.strip():
            raise ValueError(
                f"{rel_path}: frontmatter 'paths' entries must be non-empty strings (got {item!r})"
            )
        entries.append(item.strip())
    return entries


def _glob_to_regex(pattern: str) -> re.Pattern[str]:
    """Translate a repo-relative path glob (`*`, `**`, `?`, `[...]`) to a regex."""
    effective = f"{pattern}**" if pattern.endswith("/") else pattern
    parts: list[str] = ["^"]
    index = 0
    length = len(effective)
    while index < length:
        if effective[index:index + 3] == "**/":
            parts.append("(?:[^/]+/)*")
            index += 3
        elif effective[index:index + 2] == "**":
            parts.append(".*")
            index += 2
        else:
            char = effective[index]
            if char == "*":
                parts.append("[^/]*")
                index += 1
            elif char == "?":
                parts.append("[^/]")
                index += 1
            elif char == "[":
                close = index + 1
                if close < length and effective[close] in ("!", "^"):
                    close += 1
                if close < length and effective[close] == "]":
                    close += 1
                while close < length and effective[close] != "]":
                    close += 1
                if close >= length:
                    parts.append(re.escape("["))
                    index += 1
                else:
                    body = effective[index + 1:close]
                    if body.startswith("!"):
                        body = "^" + body[1:]
                    # A bracket class matches one character within a single
                    # path segment, so it must never match "/": not via
                    # negation ([!a]/[^a] would otherwise include it), not
                    # via an explicit "/" in the class, and not via a range
                    # that covers it.
                    parts.append(f"(?!/)[{body}]")
                    index = close + 1
            else:
                parts.append(re.escape(char))
                index += 1
    parts.append("$")
    return re.compile("".join(parts))


def compile_matcher(pattern: str):
    """Return a predicate matching repo-relative POSIX paths against `pattern`."""
    has_glob = any(ch in pattern for ch in GLOB_CHARS)
    if not has_glob:
        if pattern.endswith("/"):
            return lambda candidate, prefix=pattern: candidate.startswith(prefix)
        return lambda candidate, exact=pattern: candidate == exact
    if pattern.endswith("/**"):
        prefix = pattern[:-2]
        if not any(ch in prefix for ch in GLOB_CHARS):
            return lambda candidate, p=prefix: candidate.startswith(p)
    regex = _glob_to_regex(pattern)
    return lambda candidate, r=regex: r.match(candidate) is not None


def format_matched_paths(paths: list[str]) -> str:
    """Format matched changed paths compactly on one line."""
    if len(paths) <= MAX_LISTED_MATCHES:
        return ", ".join(paths)
    shown = ", ".join(paths[:MAX_LISTED_MATCHES])
    extra = len(paths) - MAX_LISTED_MATCHES
    return f"{shown} (+{extra} more)"


def is_live_design_doc(rel_path: str) -> bool:
    """True only for `docs/design/<feature>/2_design.md` (depth 4, non-`_` dir)."""
    parts = rel_path.split("/")
    return (
        len(parts) == 4
        and parts[0] == "docs"
        and parts[1] == "design"
        and not parts[2].startswith("_")
        and parts[3] == "2_design.md"
    )


def load_website_docs(repo: Path, tracked_set: set[str], errors: list[str]) -> dict[str, list[str]]:
    """Load and validate the optional contributor website mapping."""
    manifest = repo / WEBSITE_MANIFEST
    if not manifest.exists():
        return {}

    def reject_duplicate_keys(pairs: list[tuple[str, object]]) -> dict[str, object]:
        data: dict[str, object] = {}
        for key, value in pairs:
            if key in data:
                raise ValueError(f"duplicate website page key {key!r}")
            data[key] = value
        return data

    try:
        data = json.loads(
            manifest.read_text(encoding="utf-8"),
            object_pairs_hook=reject_duplicate_keys,
        )
    except (ValueError, OSError) as exc:
        errors.append(f"{WEBSITE_MANIFEST}: invalid JSON: {exc}")
        return {}
    if not isinstance(data, dict):
        errors.append(f"{WEBSITE_MANIFEST}: expected an object mapping docs to source globs")
        return {}
    result = {}
    for doc, entries in data.items():
        parts = doc.split("/")
        if (not doc.startswith(WEBSITE_PREFIX) or not doc.endswith(".md")
                or any(part in ("", ".", "..") for part in parts)):
            errors.append(f"{WEBSITE_MANIFEST}: invalid website doc path {doc!r}")
        elif doc not in tracked_set:
            errors.append(f"{WEBSITE_MANIFEST}: website doc {doc!r} is not tracked")
        if not isinstance(entries, list) or not entries:
            errors.append(f"{WEBSITE_MANIFEST}: {doc!r}: expected a non-empty list of source globs")
            continue
        if any(not isinstance(entry, str) or not entry.strip() for entry in entries):
            errors.append(f"{WEBSITE_MANIFEST}: {doc!r}: source globs must be non-empty strings: {entries!r}")
            continue
        result[doc] = [entry.strip() for entry in entries]
    return result


def check_repo(repo: Path, base_arg: str | None = None) -> tuple[list[str], list[str], int, int]:
    """Run dead-path and overlap checks on `repo`.

    Returns `(errors, notices, doc_count, entry_count)`.
    """
    all_tracked = tracked_files(repo)
    tracked_set = set(all_tracked)
    design_docs = [
        path for path in tracked_files(repo, DESIGN_DOC_GLOB)
        if is_live_design_doc(path)
    ]

    errors: list[str] = []
    parsed_docs: list[tuple[str, list[tuple[str, object]]]] = []
    entry_count = 0

    for rel_path in design_docs:
        doc_path = repo / rel_path
        if not doc_path.is_file():
            continue
        try:
            entries = parse_frontmatter_paths(doc_path, rel_path)
        except ValueError as exc:
            errors.append(str(exc))
            continue
        if not entries:
            continue
        matchers: list[tuple[str, object]] = []
        for entry in entries:
            entry_count += 1
            try:
                matcher = compile_matcher(entry)
            except re.error as exc:
                errors.append(f"{rel_path}: invalid path pattern '{entry}': {exc}")
                continue
            matchers.append((entry, matcher))
            if not any(ch in entry for ch in GLOB_CHARS) and not entry.endswith("/"):
                exists = entry in tracked_set
            else:
                exists = any(matcher(path) for path in all_tracked)
            if not exists:
                errors.append(f"{rel_path}: dead path '{entry}' matches 0 tracked files")
        parsed_docs.append((rel_path, matchers))

    website_docs = []
    for rel_path, entries in load_website_docs(repo, tracked_set, errors).items():
        matchers = []
        for entry in entries:
            try:
                matcher = compile_matcher(entry)
            except re.error as exc:
                errors.append(f"{WEBSITE_MANIFEST}: {rel_path}: invalid path pattern {entry!r}: {exc}")
                continue
            matchers.append((entry, matcher))
            if not any(matcher(path) for path in all_tracked):
                errors.append(f"{WEBSITE_MANIFEST}: {rel_path}: dead path {entry!r} matches 0 tracked files")
        website_docs.append((rel_path, matchers))

    notices: list[str] = []
    base, unavailable_notice = resolve_base(repo, base_arg)
    if unavailable_notice is not None:
        notices.append(unavailable_notice)
    if base is not None:
        changed = changed_files(repo, base)
        changed_set = set(changed)
        for label, docs in (("design-doc-paths", parsed_docs), ("website-doc-paths", website_docs)):
            for rel_path, matchers in docs:
                if rel_path in changed_set:
                    continue
                matched = [
                    path for path in changed
                    if any(matcher(path) for _, matcher in matchers)
                ]
                if matched:
                    notices.append(
                        f"{label}: {rel_path} untouched; "
                        f"changed: {format_matched_paths(matched)}"
                    )

    return errors, notices, len(parsed_docs), entry_count


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Check frontmatter `paths:` entries in docs/design/*/2_design.md."
    )
    parser.add_argument(
        "--repo",
        type=Path,
        default=ROOT,
        help="Repository root to inspect (default: enclosing Orbit checkout).",
    )
    parser.add_argument(
        "--base",
        default=None,
        help="Diff base commit or ref (overrides CI_TEST_BASE and agent-main fallback).",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    repo = args.repo.resolve()
    try:
        errors, notices, doc_count, entry_count = check_repo(repo, args.base)
    except (ValueError, RuntimeError, re.error) as exc:
        print(f"design-doc-paths: {exc}", file=sys.stderr)
        return 1

    for notice in notices:
        print(notice)
    if errors:
        for error in errors:
            print(error, file=sys.stderr)
        return 1
    print(
        f"design-doc-paths: OK ({doc_count} docs with paths, {entry_count} entries, 0 dead)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
