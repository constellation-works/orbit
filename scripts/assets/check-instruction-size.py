#!/usr/bin/env python3
"""Bound the words in each activity instruction and auto-task body.

An activity's `spec.instruction` and an auto-task's body (its description plus
its acceptance criteria) are reread on every run, so their growth is paid on
every run. Each file has a word limit in scripts/assets/instruction-size-budget.json.
A file without an entry takes the budget's `default`. A limit rises only by an
edit to that file in the same change, so the growth shows in review.

A word is a whitespace-separated token. Retired auto-task templates are not
measured; their names come from RETIRED_AUTO_TASK_FILES in the Rust source, so
the list lives in one place.
"""

import json
import re
import sys
from pathlib import Path

import yaml

DEFAULT_ROOT = Path(__file__).resolve().parents[2]
ACTIVITY_DIR = "crates/orbit-core/assets/activities"
AUTO_TASK_DIR = "crates/orbit-core/assets/auto_tasks"
RETIRED_SOURCE = "crates/orbit-core/src/app/auto_task/retired.rs"
BUDGET = "scripts/assets/instruction-size-budget.json"

RETIRED_LIST_MARKER = "RETIRED_AUTO_TASK_FILES: &[RetiredAutoTask] = &["
RETIRED_NAME = re.compile(r'RetiredAutoTask\s*\{\s*name:\s*"([^"]+)"')


def count_words(text):
    """Return the number of whitespace-separated words in `text`."""
    return len(text.split())


def activity_instruction(document):
    """Return `spec.instruction`, or None when the activity has none."""
    spec = document.get("spec") or {}
    instruction = spec.get("instruction")
    return instruction if isinstance(instruction, str) else None


def auto_task_body(document):
    """Return the description and acceptance criteria, or None when absent."""
    template = document.get("template")
    if not isinstance(template, dict):
        return None
    description = template.get("description")
    criteria = template.get("acceptance_criteria") or []
    if not isinstance(description, str) or not isinstance(criteria, list):
        return None
    return "\n".join([description, *criteria])


def load_document(path):
    """Parse one YAML file that must hold a mapping."""
    document = yaml.safe_load(path.read_text())
    if not isinstance(document, dict):
        raise ValueError(f"{path.name} is not a YAML mapping")
    return document


def retired_names(root):
    """Return the names listed in RETIRED_AUTO_TASK_FILES, failing closed if absent."""
    source = (root / RETIRED_SOURCE).read_text()
    if RETIRED_LIST_MARKER not in source:
        raise ValueError(f"{RETIRED_SOURCE} does not declare RETIRED_AUTO_TASK_FILES")
    block = source.split(RETIRED_LIST_MARKER, 1)[1].split("];", 1)[0]
    return set(RETIRED_NAME.findall(block))


def measure(root):
    """Return {repo-relative path: word count} for every measured body."""
    measured = {}
    for path in sorted((root / ACTIVITY_DIR).glob("*.yaml")):
        instruction = activity_instruction(load_document(path))
        if instruction is not None:
            measured[path.relative_to(root).as_posix()] = count_words(instruction)
    retired = retired_names(root)
    for path in sorted((root / AUTO_TASK_DIR).glob("*.yaml")):
        if path.stem in retired:
            continue
        relative = path.relative_to(root).as_posix()
        body = auto_task_body(load_document(path))
        if body is None:
            raise ValueError(f"{relative} has no template description and acceptance criteria")
        measured[relative] = count_words(body)
    return measured


def is_limit(value):
    """Return True for a positive integer word limit."""
    return isinstance(value, int) and not isinstance(value, bool) and value > 0


def load_budget(root):
    """Return (default limit, {path: limit}) from the checked-in budget."""
    budget = json.loads((root / BUDGET).read_text())
    default = budget.get("default")
    files = budget.get("files")
    if not is_limit(default) or not isinstance(files, dict):
        raise ValueError(f"{BUDGET} needs a positive integer `default` and a `files` object")
    for path, limit in files.items():
        if not is_limit(limit):
            raise ValueError(f"{BUDGET}: the limit for {path} must be a positive integer")
    return default, files


def check(root):
    """Return the list of budget violations for the checkout at `root`."""
    measured = measure(root)
    default, limits = load_budget(root)
    errors = []
    for path in sorted(set(limits) - set(measured)):
        errors.append(
            f"{path}: budget entry names no measured activity instruction or auto-task body; "
            f"remove it from {BUDGET}"
        )
    for path, words in measured.items():
        if path in limits:
            limit, source = limits[path], f"its entry in {BUDGET}"
        else:
            limit, source = default, f"the default in {BUDGET}; a file with its own limit needs an entry"
        if words > limit:
            errors.append(
                f"{path}: {words} words, limit {limit} ({source}). Trim it, or raise the "
                f"limit deliberately by editing this file's entry in {BUDGET} in the same change."
            )
    return errors


def main(argv):
    root = DEFAULT_ROOT
    if len(argv) == 2 and argv[0] == "--root":
        root = Path(argv[1])
    elif argv:
        print("usage: check-instruction-size.py [--root PATH]", file=sys.stderr)
        return 2
    try:
        errors = check(root)
    except (OSError, ValueError, yaml.YAMLError) as error:
        print(f"instruction size: {error}", file=sys.stderr)
        return 1
    if errors:
        for error in errors:
            print(f"instruction size: {error}", file=sys.stderr)
        return 1
    print("instruction size: every activity instruction and auto-task body is within its word limit")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
