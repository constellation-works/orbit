#!/usr/bin/env python3
"""Backfill bundled auto-task body fingerprints from landed asset history.

Requires PyYAML. Run from the checkout; the output is compiled into Orbit.
Existing records and source fixtures are retained when a shallow checkout lacks
their revisions; available revisions are recomputed to repair old fingerprints.
"""

import argparse
import hashlib
import json
import re
from pathlib import Path
import subprocess

import yaml


ROOT = Path(__file__).resolve().parents[2]
ASSETS = Path("crates/orbit-core/assets/auto_tasks")
OUTPUT = ROOT / ASSETS / "body-history.json"
SOURCES = ROOT / "crates/orbit-cli/tests/fixtures/auto-task-body-history/sources.json"
SUBSTITUTED = SOURCES.with_name("substituted.json")
PLACEHOLDER = "__ORBIT_BASE_BRANCH__"
CORPUS_REFERENCE = re.compile(r"(?<![\w.-])docs/agents/corpus/([A-Za-z0-9_-]+)/")
# A revision counts as landed only when reachable from an integration
# branch. Task-branch commits are reachable from HEAD but, after a squash
# merge, never become ancestors of the integration branch, so recording
# them makes `--check` fail there. Prefer the remote integration branch;
# fall back to HEAD's first-parent history when no integration ref exists
# (e.g. the isolated fixtures in the generator's test).
INTEGRATION_REF_GROUPS = (
    ("origin/agent-main", "agent-main"),
    ("origin/main", "main"),
    ("origin/master", "master"),
)


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True)


def ref_available(ref):
    return not subprocess.run(
        ["git", "rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}"], cwd=ROOT,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    ).returncode


def integration_refs():
    for group in INTEGRATION_REF_GROUPS:
        refs = [ref for ref in group if ref_available(ref)]
        if refs:
            return refs
    return []


def commit_available(revision):
    return not subprocess.run(
        ["git", "cat-file", "-e", f"{revision}^{{commit}}"], cwd=ROOT,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    ).returncode


def source(path, revision):
    # Missing commits in a shallow clone must not erase previously shipped bodies.
    if not commit_available(revision):
        return None
    # Distinguish a deleted tree entry from a present but unreadable blob.
    entry = subprocess.run(
        ["git", "ls-tree", "--full-tree", revision, "--", str(path)], cwd=ROOT,
        text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    if entry.returncode:
        raise ValueError(f"cannot inspect {path} at {revision}: {entry.stderr.strip()}")
    if not entry.stdout:
        return ""
    shown = subprocess.run(
        ["git", "show", f"{revision}:{path}"], cwd=ROOT, text=True,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    if shown.returncode:
        raise ValueError(f"cannot read {path} at {revision}: {shown.stderr.strip()}")
    return shown.stdout


def fixture_source(raw):
    """Hide links to corpus directories that no longer exist in this checkout."""

    def replace(match):
        directory = ROOT / "docs/agents/corpus" / match.group(1)
        if directory.is_dir():
            return match.group(0)
        return "<mapped-corpus-directory>/"

    return CORPUS_REFERENCE.sub(replace, raw)


def record(raw, revision):
    # Match the v1 definition's serde defaults/omissions before fingerprinting.
    where = f"auto-task body at {revision}" if revision else "current auto-task body"
    try:
        definition = yaml.safe_load(raw)
    except yaml.YAMLError as exc:
        raise ValueError(f"{where}: invalid YAML: {exc}") from exc
    if not isinstance(definition, dict):
        raise ValueError(f"{where}: definition must be a mapping, got {type(definition).__name__}")
    template = definition.get("template")
    if not isinstance(template, dict):
        raise ValueError(f"{where}: template must be a mapping, got {type(template).__name__}")
    if "schedule" not in definition:
        raise ValueError(f"{where}: missing schedule")
    if not isinstance(definition["schedule"], dict):
        raise ValueError(
            f"{where}: schedule must be a mapping, got {type(definition['schedule']).__name__}"
        )
    settings = {
        "enabled": definition.get("enabled", True),
        "schedule": definition["schedule"],
        "dedupe": definition.get("dedupe", "skip_if_open"),
        "priority": template.get("priority", "medium"),
        "tags": template.get("tags", []),
    }
    for field in ("crew", "complexity"):
        if template.get(field) is not None:
            settings[field] = template[field]
    for field in (
        "enabled", "schedule", "dedupe", "created_by", "created_at",
        "updated_by", "updated_at",
    ):
        definition.pop(field, None)
    for field in ("crew", "priority", "complexity", "tags"):
        template.pop(field, None)
    definition.setdefault("description", "")
    template.setdefault("description", "")
    template.setdefault("acceptance_criteria", [])
    template.setdefault("task_type", "chore")
    template.setdefault("status", "backlog")
    if template.get("required_tools"):
        # deserialize_required_tools uses a BTreeSet: sort and deduplicate exact
        # names without trimming or case folding.
        template["required_tools"] = sorted(set(template["required_tools"]))
    for field in ("required_tools", "context_files"):
        if not template.get(field):
            template.pop(field, None)
    probe = definition.get("skip_if_unchanged")
    if probe:
        if not isinstance(probe, dict):
            raise ValueError(f"{where}: skip_if_unchanged must be a mapping, got {type(probe).__name__}")
        cursor = probe.get("cursor")
        if not isinstance(cursor, dict):
            raise ValueError(f"{where}: skip_if_unchanged.cursor must be a mapping, got {type(cursor).__name__}")
        # Shipped probes used agent-main before branch rendering was introduced.
        if probe.get("ref") == "agent-main":
            probe["ref"] = PLACEHOLDER
        if not cursor.get("legacy_tags"):
            cursor.pop("legacy_tags", None)
    else:
        definition.pop("skip_if_unchanged", None)
    canonical = json.dumps(definition, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
    return {
        "digest": hashlib.sha256(canonical.encode()).hexdigest(),
        "revision": revision,
        "settings": settings,
        "comments": sorted({line.strip() for line in raw.splitlines() if line.strip().startswith("#")}),
    }


def same_body(left, right):
    return all(left[key] == right[key] for key in ("digest", "settings", "comments"))


def resolve_commit(ref):
    """Pin a moving ref name to one immutable commit id."""
    resolved = subprocess.run(
        ["git", "rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}"], cwd=ROOT,
        text=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    )
    return resolved.stdout.strip() if not resolved.returncode else None


def load_baselines(refs):
    """Read each integration snapshot's committed outputs; report unusable ones."""
    paths = (OUTPUT, SOURCES, SUBSTITUTED)
    baselines = []
    issues = []
    for ref in refs or ["HEAD"]:
        # Resolve once: every blob of this baseline comes from the same commit
        # even if the ref advances between reads.
        pinned = resolve_commit(ref)
        if pinned is None:
            issues.append(f"{ref}: cannot resolve to a commit")
            continue
        values = []
        for path in paths:
            relative_path = path.relative_to(ROOT)
            try:
                raw = source(relative_path, pinned)
            except ValueError as exc:
                issues.append(f"{ref} {relative_path}: {exc}")
                break
            if raw is None or raw == "":
                issues.append(f"{ref} {relative_path}: committed file is unavailable")
                break
            try:
                value = json.loads(raw)
            except json.JSONDecodeError as exc:
                issues.append(
                    f"{ref} {relative_path}: invalid JSON at line {exc.lineno}, "
                    f"column {exc.colno} ({exc.msg})"
                )
                break
            if not isinstance(value, dict):
                issues.append(f"{ref} {relative_path}: expected a JSON object")
                break
            values.append(value)
        else:
            baselines.append(tuple(values))
    return baselines, issues


def missing_baseline_substitutions(baselines):
    """Committed substituted revisions whose commits this checkout lacks."""
    missing = {}
    for _history, _sources, baseline_substituted in baselines:
        for name, revisions in baseline_substituted.items():
            if not isinstance(revisions, list):
                continue
            for revision in revisions:
                if isinstance(revision, str) and not commit_available(revision):
                    missing.setdefault(name, set()).add(revision)
    return missing


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check", action="store_true",
        help="verify superseded bodies and source fixtures without writing (uses saved fixtures for missing history)",
    )
    args = parser.parse_args()
    history = json.loads(OUTPUT.read_text()) if OUTPUT.exists() else {}
    sources = json.loads(SOURCES.read_text()) if SOURCES.exists() else {}
    substituted = json.loads(SUBSTITUTED.read_text()) if SUBSTITUTED.exists() else {}
    substitutions = {}
    parents = git("rev-list", "--parents", "-n", "1", "HEAD").split()[1:]
    refs = integration_refs()
    # All of HEAD's ancestors: a merge of the integration branch brings in its
    # revisions however many task-branch commits follow the merge.
    ancestors = set(git("rev-list", "HEAD").split()) if refs else set()
    snapshots = {}
    # A substituted source cannot reproduce the original digest. Load committed
    # metadata only if a missing historical revision needs that fallback.
    baselines = None
    baseline_issues = []
    names = set(history) | {asset.stem for asset in (ROOT / ASSETS).glob("*.yaml")}
    required = {}
    if args.check:
        # The candidate's own metadata cannot show that a substituted entry was
        # deleted. Any usable committed snapshot can: its substituted revisions
        # that this checkout cannot reproduce must survive in the candidate.
        baselines, baseline_issues = load_baselines(refs)
        required = missing_baseline_substitutions(baselines)
        names |= set(required)
    for name in sorted(names):
        path = (ASSETS / f"{name}.yaml").as_posix()
        records = []
        originals = sources.get(name, {})
        snapshots[name] = {}
        substitutions[name] = []
        current_path = ROOT / path
        current = record(current_path.read_text(), "") if current_path.exists() else None
        revisions = []
        if refs:
            # Revisions landed on an integration branch that HEAD contains.
            # Task-branch commits are not on its first-parent history.
            for ref in refs:
                revisions.extend(
                    revision for revision in
                    git("log", "--first-parent", "--format=%H", ref, "--", path).splitlines()
                    if revision in ancestors)
        else:
            # Include each side's first-parent history at a merge head, where
            # HEAD's first parent may be the task branch. Prefer the parents
            # to the merge commit as provenance for an identical body.
            starts = parents if len(parents) > 1 else []
            for start in [*reversed(starts), "HEAD"]:
                revisions.extend(
                    git("log", "--first-parent", "--format=%H", start, "--", path).splitlines())
        revisions = list(dict.fromkeys(revisions))
        landed = set(revisions)
        # Reject available draft bodies absent from these histories. Retain
        # unavailable revisions via their fixture, as in a shallow checkout.
        landed_bodies = [record(raw, revision) for revision in revisions
                         if (raw := source(path, revision))]
        for revision in sorted(required.get(name, ())):
            lost = [
                label for label, kept in (
                    ("history entry", any(old.get("revision") == revision
                                          for old in history.get(name, []))),
                    ("source fixture", revision in originals),
                    ("substitution marker", revision in substituted.get(name, [])),
                ) if not kept
            ]
            if lost:
                raise ValueError(
                    f"cannot verify substituted metadata for {name} at {revision}: "
                    f"the committed baseline records it but the candidate lost its "
                    f"{', '.join(lost)}; make historical revision {revision} "
                    f"available and rerun --check"
                )
        candidates = []
        for old in history.get(name, []):
            revision = old["revision"]
            raw = source(path, revision)
            # An older record may name a pre-squash commit whose same body
            # did land under another SHA. Keep its stable provenance even if
            # the draft object happens to exist in this checkout.
            if (revision in landed or raw is None
                    or (raw and any(same_body(record(raw, revision), body)
                                    for body in landed_bodies))):
                candidates.append(revision)
        candidates += revisions
        for revision in candidates:
            raw = source(path, revision)
            fixture_fallback = raw is None
            if raw == "":
                continue
            if fixture_fallback:
                raw = originals.get(revision)
            if raw is None:
                raise ValueError(f"missing source fixture for {name} at {revision}")
            if fixture_fallback and not SUBSTITUTED.exists() and "<mapped-corpus-directory>" in raw:
                raise ValueError(f"missing substitution metadata for {name} at {revision}")
            # A redacted fixture cannot reproduce the original digest. Keep
            # its already-recorded body entry when history is unavailable.
            candidate = next(
                (old for old in history.get(name, [])
                 if fixture_fallback and revision in substituted.get(name, [])
                 and old["revision"] == revision),
                None,
            ) or record(raw, revision)
            if args.check and fixture_fallback and revision in substituted.get(name, []):
                if not any(
                    candidate in baseline_history.get(name, [])
                    and baseline_sources.get(name, {}).get(revision) == raw
                    and revision in baseline_substituted.get(name, [])
                    for baseline_history, baseline_sources, baseline_substituted in baselines
                ):
                    if baselines:
                        detail = "no usable committed baseline confirms this fixture"
                        if baseline_issues:
                            detail += f"; unusable committed snapshots: {'; '.join(baseline_issues)}"
                    else:
                        detail = "no usable committed baseline (" + (
                            "; ".join(baseline_issues)
                            or "no committed integration snapshot is available") + ")"
                    raise ValueError(
                        f"cannot verify substituted metadata for {name} at {revision}: "
                        f"{detail}; make historical revision {revision} "
                        f"available and rerun --check"
                    )
            # A current body needs no entry until superseded. Compare with the
            # candidate checkout in both modes, so an uncommitted successor
            # still requires the last landed body. Retain any current entry
            # already recorded.
            if (current is not None and same_body(current, candidate)
                    and not any(same_body(old, candidate) for old in history.get(name, []))):
                continue
            if not any(same_body(old, candidate) for old in records):
                records.append(candidate)
                fixture = fixture_source(raw)
                snapshots[name][revision] = fixture
                if (fixture_fallback and revision in substituted.get(name, [])) or fixture != raw:
                    substitutions[name].append(revision)
        records.sort(key=lambda item: (item["digest"], item["revision"]))
        history[name] = records
    stale = []
    substitutions = {name: sorted(revisions) for name, revisions in substitutions.items() if revisions}
    for path, value in ((OUTPUT, history), (SOURCES, snapshots), (SUBSTITUTED, substitutions)):
        rendered = json.dumps(value, indent=2, ensure_ascii=False, sort_keys=True) + "\n"
        if args.check:
            if not path.exists() or path.read_text() != rendered:
                stale.append(str(path.relative_to(ROOT)))
        else:
            path.write_text(rendered)
    if stale:
        parser.exit(1, "auto-task body history is stale: " + ", ".join(stale)
                    + "\nRun python3 scripts/assets/update-auto-task-body-history.py and commit all outputs.\n")


if __name__ == "__main__":
    import sys

    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        print(f"update-auto-task-body-history: {exc}", file=sys.stderr)
        sys.exit(1)
