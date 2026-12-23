#!/usr/bin/env python3
"""Exercise the history generator CLI against real, isolated Git histories."""

import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
ASSETS = Path("crates/orbit-core/assets/auto_tasks")
SOURCES = Path("crates/orbit-cli/tests/fixtures/auto-task-body-history/sources.json")


class BodyHistoryTests(unittest.TestCase):
    def setUp(self):
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(dir=scratch, prefix="body-history-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name) / "repo"
        isolated_home = Path(self.temporary.name) / "home"
        isolated_home.mkdir()
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        self.env.update(
            HOME=str(isolated_home),
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_CONFIG_NOSYSTEM="1",
            GIT_CEILING_DIRECTORIES=str(self.root.parent),
        )
        (self.root / ASSETS).mkdir(parents=True)
        (self.root / SOURCES).parent.mkdir(parents=True)
        (self.root / "scripts/assets").mkdir(parents=True)
        shutil.copy2(ROOT / "scripts/assets/update-auto-task-body-history.py", self.root / "scripts/assets")
        self.git("init", "-q")
        self.git("config", "user.name", "Fixture")
        self.git("config", "user.email", "fixture@example.invalid")
        self.asset = self.root / ASSETS / "example.yaml"
        self.history = self.root / ASSETS / "body-history.json"
        self.sources = self.root / SOURCES
        self.substituted = self.sources.with_name("substituted.json")
        self.substituted.write_text("{}\n")
        self.asset.write_text("""schemaVersion: 1
name: example
schedule:
  every_minutes: 60
template:
  title: Original body
""")
        self.git("add", ".")
        self.git("commit", "-qm", "Original shipped body")
        self.original = self.git("rev-parse", "HEAD").strip()

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, env=self.env,
                                       text=True, timeout=30)

    def run_generator(self, *args, root=None, code=0, env=None):
        result = subprocess.run(
            [sys.executable, "scripts/assets/update-auto-task-body-history.py", *args],
            cwd=root or self.root, env=env or self.env, text=True, capture_output=True,
            timeout=30,
        )
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        return result

    def record_for(self, raw, revision):
        script = self.root / "scripts/assets/update-auto-task-body-history.py"
        spec = importlib.util.spec_from_file_location("body_history_generator", script)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module.record(raw, revision)

    def snapshot(self):
        return self.history.read_bytes(), self.sources.read_bytes()

    def successor(self):
        self.asset.write_text(self.asset.read_text().replace("Original body", "Successor body"))

    def create_substituted_history(self):
        self.asset.write_text("""schemaVersion: 1
name: example
schedule:
  every_minutes: 60
template:
  title: Substituted body
  description: See docs/agents/corpus/retired-kind/example.md.
""")
        self.git("add", str(ASSETS / "example.yaml"))
        self.git("commit", "-qm", "Ship substituted body")
        revision = self.git("rev-parse", "HEAD").strip()
        self.asset.write_text("""schemaVersion: 1
name: example
schedule:
  every_minutes: 60
template:
  title: Successor body
""")
        self.git("add", str(ASSETS / "example.yaml"))
        self.git("commit", "-qm", "Supersede substituted body")
        self.run_generator()
        self.git("add", ".")
        self.git("commit", "-qm", "Record substituted body history")
        return revision

    def test_missing_superseded_body_fails_read_only_and_regeneration_repairs_it(self):
        # Current bodies may be absent; no landed history has been superseded.
        self.history.write_text('{"example": []}\n')
        self.sources.write_text('{"example": {}}\n')
        # Use the generator's canonical formatting for empty tables.
        for path in (self.history, self.sources):
            path.write_text(json.dumps(json.loads(path.read_text()), indent=2) + "\n")
        self.run_generator("--check")
        self.successor()
        # The uncommitted successor must already require the landed predecessor.
        before = self.snapshot()
        self.assertIn("stale", self.run_generator("--check", code=1).stderr)
        self.assertEqual(self.snapshot(), before, "check mode must not repair its inputs")
        self.git("add", str(ASSETS / "example.yaml"))
        self.git("commit", "-qm", "Supersede shipped body")
        self.run_generator("--check", code=1)
        self.run_generator()
        self.assertIn(self.original, json.loads(self.sources.read_text())["example"])
        generated = self.snapshot()
        self.run_generator()
        self.assertEqual(self.snapshot(), generated, "regeneration must be deterministic")
        self.run_generator("--check")
        # Remove both halves, as happened when an asset changed without a backfill.
        history = json.loads(self.history.read_text())
        history["example"] = [r for r in history["example"] if r["revision"] != self.original]
        sources = json.loads(self.sources.read_text())
        del sources["example"][self.original]
        self.history.write_text(json.dumps(history, indent=2, sort_keys=True) + "\n")
        self.sources.write_text(json.dumps(sources, indent=2, sort_keys=True) + "\n")
        self.run_generator("--check", code=1)

    def test_write_mode_does_not_record_current_body(self):
        self.run_generator()

        self.assertEqual(json.loads(self.history.read_text())["example"], [])
        self.assertEqual(json.loads(self.sources.read_text())["example"], {})

    def test_known_side_branch_body_is_not_retained_as_shipped(self):
        # A draft committed only on a side branch (e.g. pre-squash) is a
        # known commit, but it never landed on the first-parent history.
        branch = self.git("branch", "--show-current").strip()
        self.git("checkout", "-qb", "draft")
        self.asset.write_text(self.asset.read_text().replace("Original body", "Draft body"))
        self.git("add", str(ASSETS / "example.yaml"))
        self.git("commit", "-qm", "Draft body")
        draft = self.git("rev-parse", "HEAD").strip()
        draft_raw = self.git("show", f"{draft}:{(ASSETS / 'example.yaml').as_posix()}")
        self.run_generator()
        # Branch-only revisions are no longer recorded; build the record a
        # pre-fix generator would have written so the seeded-history checks
        # below still exercise dropping it.
        self.assertNotIn(draft, [r["revision"] for r in
                                 json.loads(self.history.read_text())["example"]])
        draft_record = self.record_for(draft_raw, draft)
        self.history.unlink()
        self.sources.unlink()
        self.git("checkout", "-q", branch)
        # Seed the draft as if it had been recorded as a shipped body.
        self.run_generator()
        history = json.loads(self.history.read_text())
        history["example"].append(draft_record)
        history["example"].sort(key=lambda item: (item["digest"], item["revision"]))
        sources = json.loads(self.sources.read_text())
        sources["example"][draft] = draft_raw
        self.history.write_text(json.dumps(history, indent=2, sort_keys=True) + "\n")
        self.sources.write_text(json.dumps(sources, indent=2, sort_keys=True) + "\n")
        self.assertIn("stale", self.run_generator("--check", code=1).stderr)
        # Supersede the landed body; the draft must be dropped, the landed
        # body must remain recognised in history and sources.
        self.successor()
        self.git("add", str(ASSETS / "example.yaml"))
        self.git("commit", "-qm", "Supersede shipped body")
        self.run_generator()
        history = json.loads(self.history.read_text())
        self.assertNotIn(draft, [r["revision"] for r in history["example"]])
        self.assertIn(self.original, [r["revision"] for r in history["example"]])
        sources = json.loads(self.sources.read_text())
        self.assertNotIn(draft, sources["example"])
        self.assertIn(self.original, sources["example"])
        self.run_generator("--check")

    def test_task_branch_edits_are_not_recorded_until_squash_landed(self):
        branch = self.git("branch", "--show-current").strip()
        self.git("checkout", "-qb", "task")
        branch_revisions = []
        for title in ("First branch body", "Second branch body"):
            self.asset.write_text(self.asset.read_text().replace(
                "Original body" if not branch_revisions else "First branch body", title))
            self.git("add", str(ASSETS / "example.yaml"))
            self.git("commit", "-qm", title)
            branch_revisions.append(self.git("rev-parse", "HEAD").strip())
        self.run_generator()
        history = json.loads(self.history.read_text())
        sources = json.loads(self.sources.read_text())
        for revision in branch_revisions:
            self.assertNotIn(revision, [r["revision"] for r in history["example"]])
            self.assertNotIn(revision, sources["example"])
        self.assertIn(self.original, [r["revision"] for r in history["example"]])
        self.assertIn(self.original, sources["example"])
        self.run_generator("--check")
        # Land the generated history with the asset, as a task PR would.
        self.git("add", ".")
        self.git("commit", "-qm", "Record history on task branch")
        self.git("checkout", "-q", branch)
        self.git("merge", "--squash", "task")
        self.git("commit", "-qm", "Land branch bodies")
        # The branch-only SHAs still exist (the task ref remains) but are
        # not ancestors of the integration branch; check must pass.
        self.run_generator("--check")

    def test_merge_base_into_task_branch_preserves_base_history(self):
        branch = self.git("branch", "--show-current").strip()
        self.git("checkout", "-qb", "task")
        (self.root / "task.txt").write_text("Unrelated task\n")
        self.git("add", "task.txt")
        self.git("commit", "-qm", "Task change")
        self.git("checkout", "-q", branch)
        self.successor()
        self.git("add", str(ASSETS / "example.yaml"))
        self.git("commit", "-qm", "Base body change")
        self.run_generator()
        self.git("add", ".")
        self.git("commit", "-qm", "Record base history")
        self.asset.write_text(self.asset.read_text().replace("Successor body", "Latest body"))
        self.git("add", str(ASSETS / "example.yaml"))
        self.git("commit", "-qm", "Another base body change")
        self.run_generator()
        self.git("add", ".")
        self.git("commit", "-qm", "Record successor")
        self.run_generator("--check")
        self.git("checkout", "-q", "task")
        self.git("merge", "--no-ff", "-qm", "Merge base", branch)
        self.run_generator("--check")
        # With the merge below HEAD, HEAD's first-parent line leads to the old
        # base; revisions landed since then must still count.
        (self.root / "task.txt").write_text("More unrelated task work\n")
        self.git("add", "task.txt")
        self.git("commit", "-qm", "Task change after base merge")
        self.run_generator("--check")
        before = self.snapshot()
        self.run_generator()
        self.assertEqual(self.snapshot(), before)
        self.asset.write_text(self.asset.read_text().replace("Latest body", "Unrecorded body"))
        self.assertIn("stale", self.run_generator("--check", code=1).stderr)

    def test_available_presquash_record_with_landed_body_remains_stable(self):
        branch = self.git("branch", "--show-current").strip()
        self.git("checkout", "-qb", "draft")
        self.successor()
        self.git("add", str(ASSETS / "example.yaml"))
        self.git("commit", "-qm", "Draft successor")
        draft = self.git("rev-parse", "HEAD").strip()
        self.git("checkout", "-q", branch)
        self.git("merge", "--squash", "draft")
        self.git("commit", "-qm", "Land successor")
        self.run_generator()
        landed = self.git("rev-parse", "HEAD").strip()
        self.assertNotIn(landed, [entry["revision"] for entry in
                                  json.loads(self.history.read_text())["example"]])
        self.asset.write_text(self.asset.read_text().replace("Successor body", "Latest body"))
        self.git("add", str(ASSETS / "example.yaml"))
        self.git("commit", "-qm", "Supersede landed successor")
        self.run_generator()
        history = json.loads(self.history.read_text())
        sources = json.loads(self.sources.read_text())
        for entry in history["example"]:
            if entry["revision"] == landed:
                entry["revision"] = draft
        sources["example"][draft] = sources["example"].pop(landed)
        self.history.write_text(json.dumps(history, indent=2, sort_keys=True) + "\n")
        self.sources.write_text(json.dumps(sources, indent=2, sort_keys=True) + "\n")
        self.run_generator("--check")

    def test_malformed_bodies_raise_contextual_value_error(self):
        shapes = [
            "name: example\nschedule:\n  every_minutes: 60\n",
            "name: example\ntemplate:\n  title: Body\n",
            "name: example\nschedule: soon\ntemplate: not-a-mapping\n",
            (
                "name: example\nschedule:\n  every_minutes: 60\n"
                "template:\n  title: Body\nskip_if_unchanged:\n  ref: main\n"
            ),
        ]
        for raw in shapes:
            with self.subTest(raw=raw):
                with self.assertRaises(ValueError) as caught:
                    self.record_for(raw, "deadbeef")
                self.assertIn("deadbeef", str(caught.exception))

    def test_corrupt_source_fixture_fails_without_writing(self):
        self.successor()
        self.git("add", str(ASSETS / "example.yaml"))
        self.git("commit", "-qm", "Supersede current body")
        self.run_generator()
        sources = json.loads(self.sources.read_text())
        sources["example"][self.original] += "# Not the shipped source\n"
        self.sources.write_text(json.dumps(sources, indent=2, sort_keys=True) + "\n")
        before = self.snapshot()
        self.run_generator("--check", code=1)
        self.assertEqual(self.snapshot(), before)

    def test_removed_corpus_links_are_generic_without_changing_body_digest(self):
        legacy = self.root / ASSETS / "legacy.yaml"
        original = (
            "schemaVersion: 1\n"
            "name: legacy\n"
            "schedule:\n"
            "  every_minutes: 60\n"
            "template:\n"
            "  title: Original body\n"
            "  description: Use docs/agents/corpus/retired-kind/example.md and "
            "docs/agents/corpus/decisions/example.md here.\n"
        )
        decisions = self.root / "docs/agents/corpus/decisions"
        decisions.mkdir(parents=True)
        (decisions / "example.md").write_text("Current corpus document\n")
        legacy.write_text(original)
        self.git("add", str(ASSETS / "legacy.yaml"), "docs/agents/corpus/decisions/example.md")
        self.git("commit", "-qm", "Ship legacy body")
        revision = self.git("rev-parse", "HEAD").strip()
        legacy.write_text(original.replace("Original body", "Successor body"))
        self.git("add", str(ASSETS / "legacy.yaml"))
        self.git("commit", "-qm", "Supersede legacy body")

        self.run_generator()
        history = json.loads(self.history.read_text())["legacy"]
        sources = json.loads(self.sources.read_text())["legacy"]
        expected = self.record_for(original, revision)
        self.assertIn(expected["digest"], [entry["digest"] for entry in history])
        self.assertIn("<mapped-corpus-directory>/example.md", sources[revision])
        self.assertNotIn("docs/agents/corpus/retired-kind/", sources[revision])
        self.assertIn("docs/agents/corpus/decisions/example.md", sources[revision])
        self.run_generator("--check")
        original_history = self.history.read_bytes()
        damaged = json.loads(original_history)
        entry = next(item for item in damaged["legacy"] if item["revision"] == revision)
        entry["digest"] = "0" * 64
        damaged["legacy"].sort(key=lambda item: (item["digest"], item["revision"]))
        self.history.write_text(json.dumps(damaged, indent=2, sort_keys=True) + "\n")
        paths = (self.history, self.sources, self.substituted)
        before_check = tuple(path.read_bytes() for path in paths)
        self.assertIn("stale", self.run_generator("--check", code=1).stderr)
        self.assertEqual(tuple(path.read_bytes() for path in paths), before_check)
        self.history.write_bytes(original_history)

        self.assertIn(revision, json.loads(self.substituted.read_text())["legacy"])
        self.git("add", ".")
        self.git("commit", "-qm", "Record generic source fixture")
        clone = self.root.parent / "shallow-corpus"
        subprocess.run(
            ["git", "clone", "-q", "--depth=1", self.root.as_uri(), str(clone)],
            check=True, capture_output=True, timeout=30,
        )
        before = (
            (clone / ASSETS / "body-history.json").read_bytes(),
            (clone / SOURCES).read_bytes(),
        )
        self.run_generator("--check", root=clone)
        self.run_generator(root=clone)
        self.assertEqual(
            ((clone / ASSETS / "body-history.json").read_bytes(),
             (clone / SOURCES).read_bytes()),
            before,
        )
        history_path = clone / ASSETS / "body-history.json"
        history = json.loads(history_path.read_text())
        entry = next(item for item in history["legacy"] if item["revision"] == revision)
        entry["digest"] = "0" * 64
        history["legacy"].sort(key=lambda item: (item["digest"], item["revision"]))
        history_path.write_text(json.dumps(history, indent=2, sort_keys=True) + "\n")
        paths = (history_path, clone / SOURCES, clone / SOURCES.with_name("substituted.json"))
        changed = tuple(path.read_bytes() for path in paths)
        failure = self.run_generator("--check", root=clone, code=1)
        self.assertIn(revision, failure.stderr)
        self.assertIn("make historical revision", failure.stderr)
        self.assertEqual(tuple(path.read_bytes() for path in paths), changed)

    def test_malformed_unused_integration_snapshot_is_ignored_with_full_history(self):
        self.create_substituted_history()
        branch = self.git("branch", "--show-current").strip()
        good_snapshot = self.git("rev-parse", "HEAD").strip()
        self.git("branch", "agent-main", good_snapshot)
        self.git("checkout", "-qb", "malformed-snapshot")
        self.substituted.write_text("{malformed committed metadata\n")
        self.git("add", str(self.substituted.relative_to(self.root)))
        self.git("commit", "-qm", "Corrupt unused integration metadata")
        malformed_snapshot = self.git("rev-parse", "HEAD").strip()
        self.git("update-ref", "refs/remotes/origin/agent-main", malformed_snapshot)
        self.git("checkout", "-q", branch)

        paths = (self.history, self.sources, self.substituted)
        before = tuple(path.read_bytes() for path in paths)
        self.run_generator("--check")
        self.assertEqual(tuple(path.read_bytes() for path in paths), before)

    def test_missing_substituted_revision_requires_usable_baseline(self):
        revision = self.create_substituted_history()
        clone = self.root.parent / "shallow-substituted"
        subprocess.run(
            ["git", "clone", "-q", "--depth=1", self.root.as_uri(), str(clone)],
            check=True, capture_output=True, timeout=30,
        )
        paths = (
            clone / ASSETS / "body-history.json",
            clone / SOURCES,
            clone / SOURCES.with_name("substituted.json"),
        )
        before = tuple(path.read_bytes() for path in paths)
        self.assertIn(revision, json.loads(paths[2].read_text())["example"])
        self.run_generator("--check", root=clone)

        def clone_git(*args):
            return subprocess.check_output(
                ["git", "-C", str(clone), *args], cwd=self.root, env=self.env,
                text=True, timeout=30,
            )

        clone_git("config", "user.name", "Fixture")
        clone_git("config", "user.email", "fixture@example.invalid")
        paths[2].write_text("{malformed committed metadata\n")
        clone_git("add", str(SOURCES.with_name("substituted.json")))
        clone_git("commit", "-qm", "Corrupt committed substituted metadata")
        malformed_snapshot = clone_git("rev-parse", "HEAD").strip()
        clone_git("update-ref", "refs/heads/agent-main", malformed_snapshot)
        clone_git("update-ref", "refs/remotes/origin/agent-main", malformed_snapshot)
        paths[2].write_bytes(before[2])

        corrected = tuple(path.read_bytes() for path in paths)
        failure = self.run_generator("--check", root=clone, code=1)
        self.assertIn(revision, failure.stderr)
        self.assertIn("agent-main", failure.stderr)
        self.assertIn("substituted.json", failure.stderr)
        self.assertIn("make historical revision", failure.stderr)
        self.assertEqual(tuple(path.read_bytes() for path in paths), corrected)

    def shallow_substituted_clone(self, name):
        revision = self.create_substituted_history()
        clone = self.root.parent / name
        subprocess.run(
            ["git", "clone", "-q", "--depth=1", self.root.as_uri(), str(clone)],
            check=True, capture_output=True, timeout=30,
        )
        paths = (
            clone / ASSETS / "body-history.json",
            clone / SOURCES,
            clone / SOURCES.with_name("substituted.json"),
        )
        self.run_generator("--check", root=clone)
        return revision, clone, paths

    def test_shallow_check_rejects_removed_substituted_entries(self):
        revision, clone, paths = self.shallow_substituted_clone("shallow-removed")
        history_path, sources_path, marker_path = paths
        original = tuple(path.read_bytes() for path in paths)

        def write(path, value):
            path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")

        # Drop the history entry, the source fixture and the marker together.
        history = json.loads(original[0])
        history["example"] = [e for e in history["example"] if e["revision"] != revision]
        write(history_path, history)
        sources = json.loads(original[1])
        del sources["example"][revision]
        write(sources_path, sources)
        write(marker_path, {})
        removed = tuple(path.read_bytes() for path in paths)
        failure = self.run_generator("--check", root=clone, code=1)
        self.assertIn(revision, failure.stderr)
        self.assertIn("make historical revision", failure.stderr)
        self.assertEqual(tuple(path.read_bytes() for path in paths), removed)

        # Dropping only the marker and regenerating from the redacted fixture
        # changes the recognized digest; the check must still reject it.
        for path, content in zip(paths, original):
            path.write_bytes(content)
        write(marker_path, {})
        self.run_generator(root=clone)
        regenerated = json.loads(history_path.read_text())["example"]
        self.assertNotEqual(regenerated, json.loads(original[0])["example"])
        remarked = tuple(path.read_bytes() for path in paths)
        failure = self.run_generator("--check", root=clone, code=1)
        self.assertIn(revision, failure.stderr)
        self.assertIn("substitution marker", failure.stderr)
        self.assertIn("make historical revision", failure.stderr)
        self.assertEqual(tuple(path.read_bytes() for path in paths), remarked)

        # Restoring the committed bytes validates again.
        for path, content in zip(paths, original):
            path.write_bytes(content)
        self.run_generator("--check", root=clone)

    def test_full_history_regenerates_removed_substituted_entries(self):
        revision = self.create_substituted_history()
        paths = (self.history, self.sources, self.substituted)
        original = tuple(path.read_bytes() for path in paths)
        self.substituted.write_text("{}\n")
        self.assertIn("stale", self.run_generator("--check", code=1).stderr)
        self.run_generator()
        self.assertEqual(tuple(path.read_bytes() for path in paths), original)
        self.assertIn(revision, json.loads(self.substituted.read_text())["example"])

    def test_substituted_baseline_is_read_from_one_commit_when_ref_advances(self):
        revision = self.create_substituted_history()
        clone = self.root.parent / "shallow-race"
        subprocess.run(
            ["git", "clone", "-q", "--depth=1", self.root.as_uri(), str(clone)],
            check=True, capture_output=True, timeout=30,
        )

        def clone_git(*args):
            return subprocess.check_output(
                ["git", "-C", str(clone), *args], cwd=self.root, env=self.env,
                text=True, timeout=30,
            ).strip()

        clone_git("config", "user.name", "Fixture")
        clone_git("config", "user.email", "fixture@example.invalid")
        history_path = clone / ASSETS / "body-history.json"
        sources_path = clone / SOURCES
        snapshot_a = clone_git("rev-parse", "HEAD")
        record_a = history_path.read_bytes()
        fixture_a = sources_path.read_bytes()
        # Snapshot B carries a different record and fixture for the same revision.
        history = json.loads(record_a)
        history["example"][0]["digest"] = "1" * 64
        history_path.write_text(json.dumps(history, indent=2, sort_keys=True) + "\n")
        sources = json.loads(fixture_a)
        sources["example"][revision] += "# Snapshot B fixture\n"
        fixture_b = (json.dumps(sources, indent=2, sort_keys=True) + "\n").encode()
        sources_path.write_bytes(fixture_b)
        clone_git("commit", "-qam", "Integration snapshot B")
        snapshot_b = clone_git("rev-parse", "HEAD")
        clone_git("reset", "-q", "--hard", snapshot_a)
        # The candidate mixes A's record with B's fixture: neither complete
        # committed snapshot contains this pair.
        sources_path.write_bytes(fixture_b)
        integration = "refs/remotes/origin/agent-main"

        for tip in (snapshot_a, snapshot_b):
            clone_git("update-ref", integration, tip)
            failure = self.run_generator("--check", root=clone, code=1)
            self.assertIn("no usable committed baseline confirms", failure.stderr)

        # Advance the integration ref from A to B right after the baseline's
        # first blob read, using a Git wrapper so the interleaving is exact.
        clone_git("update-ref", integration, snapshot_a)
        real_git = shutil.which("git", path=self.env["PATH"])
        marker = self.root.parent / "advanced"
        shim = self.root.parent / "shim" / "git"
        shim.parent.mkdir()
        shim.write_text(
            "#!/bin/sh\n"
            '"$REAL_GIT" "$@"\n'
            "status=$?\n"
            'if [ "$1" = show ] && [ ! -e "$ADVANCED" ]; then\n'
            '  case "$*" in *body-history.json*)\n'
            '    : > "$ADVANCED"\n'
            '    "$REAL_GIT" update-ref "$INTEGRATION" "$SNAPSHOT_B";;\n'
            "  esac\n"
            "fi\n"
            "exit $status\n"
        )
        shim.chmod(0o755)
        env = dict(
            self.env, REAL_GIT=real_git, ADVANCED=str(marker), INTEGRATION=integration,
            SNAPSHOT_B=snapshot_b, PATH=f"{shim.parent}{os.pathsep}{self.env['PATH']}",
        )
        before = (history_path.read_bytes(), sources_path.read_bytes())
        failure = self.run_generator("--check", root=clone, code=1, env=env)
        self.assertTrue(marker.exists(), "the ref never advanced between blob reads")
        self.assertEqual(clone_git("rev-parse", integration), snapshot_b)
        self.assertIn("no usable committed baseline confirms", failure.stderr)
        self.assertEqual((history_path.read_bytes(), sources_path.read_bytes()), before)

    def test_shallow_recomputes_literal_placeholder(self):
        legacy = self.root / ASSETS / "legacy.yaml"
        original = (
            "schemaVersion: 1\nname: legacy\nschedule:\n  every_minutes: 60\n"
            "template:\n  title: Literal <mapped-corpus-directory>\n"
        )
        legacy.write_text(original)
        self.git("add", str(ASSETS / "legacy.yaml"))
        self.git("commit", "-qm", "Ship literal placeholder")
        revision = self.git("rev-parse", "HEAD").strip()
        expected = self.record_for(original, revision)
        legacy.write_text(original.replace("Literal", "Successor"))
        self.git("add", str(ASSETS / "legacy.yaml"))
        self.git("commit", "-qm", "Supersede literal placeholder")
        self.run_generator()
        history = json.loads(self.history.read_text())
        entry = next(entry for entry in history["legacy"] if entry["revision"] == revision)
        entry["digest"] = "0" * 64
        self.history.write_text(json.dumps(history, indent=2, sort_keys=True) + "\n")
        self.git("add", ".")
        self.git("commit", "-qm", "Seed stale fingerprint")
        clone = self.root.parent / "shallow-literal"
        subprocess.run(
            ["git", "clone", "-q", "--depth=1", self.root.as_uri(), str(clone)],
            check=True, capture_output=True, timeout=30,
        )
        self.run_generator(root=clone)
        generated = json.loads((clone / ASSETS / "body-history.json").read_text())
        self.assertIn(expected, generated["legacy"])
        self.assertNotIn("0" * 64, [entry["digest"] for entry in generated["legacy"]])

    def test_deleted_entry_and_unreadable_blob_are_distinct(self):
        self.run_generator()
        self.successor()
        self.git("add", ".")
        self.git("commit", "-qm", "Successor")
        self.run_generator()
        before = self.snapshot()
        blob = self.git("rev-parse", f"{self.original}:{ASSETS / 'example.yaml'}").strip()
        object_path = self.root / ".git/objects" / blob[:2] / blob[2:]
        object_path.unlink()
        failed = self.run_generator(code=1)
        self.assertIn("cannot read", failed.stderr)
        self.assertIn(self.original, failed.stderr)
        self.assertEqual(self.snapshot(), before)

    def test_deleted_revision_has_no_source(self):
        self.run_generator()
        self.git("rm", str(ASSETS / "example.yaml"))
        self.git("commit", "-qm", "Delete asset")
        revision = self.git("rev-parse", "HEAD").strip()
        self.run_generator()
        sources = json.loads(self.sources.read_text())["example"]
        self.assertNotIn(revision, sources)
        self.assertIn(self.original, sources)

    def test_shallow_check_uses_saved_fixtures_and_generation_retains_them(self):
        self.run_generator()
        self.successor()
        self.git("add", ".")
        self.git("commit", "-qm", "Successor with original history")
        self.run_generator()
        self.git("add", ".")
        self.git("commit", "-qm", "Record successor history")
        clone = self.root.parent / "shallow"
        subprocess.run(
            ["git", "clone", "-q", "--depth=1", self.root.as_uri(), str(clone)],
            check=True, capture_output=True, timeout=30,
        )
        self.run_generator("--check", root=clone)
        before = (clone / SOURCES).read_bytes()
        history_path = clone / ASSETS / "body-history.json"
        history = json.loads(history_path.read_text())
        history["example"][0]["digest"] = "0" * 64
        history_path.write_text(json.dumps(history, indent=2, sort_keys=True) + "\n")
        self.assertIn("stale", self.run_generator("--check", root=clone, code=1).stderr)
        self.run_generator(root=clone)
        self.assertEqual((clone / SOURCES).read_bytes(), before)
        self.run_generator("--check", root=clone)


class HistorySignalTests(unittest.TestCase):
    def test_escaping_is_not_envelope(self):
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as temp_dir:
            bundle = Path(temp_dir) / "task"
            bundle.mkdir()
            payload = '"line"\n café'
            row = {"body": payload, "id": "x"}
            (bundle / "comments.jsonl").write_text(json.dumps(row) + "\n")
            result = subprocess.run(
                [sys.executable, str(ROOT / "scripts/history/measure-history-signal.py"), temp_dir, "--json"],
                capture_output=True, text=True, check=True)
            surface = json.loads(result.stdout)["surfaces"][1]
            payload_bytes = len(payload.encode("utf-8"))
            envelope = len(json.dumps({"body": "", "id": "x"}, ensure_ascii=False).encode())
            self.assertEqual(surface["payload_bytes"], payload_bytes)
            self.assertEqual(surface["ratio_total_bytes"], envelope + payload_bytes)
            self.assertEqual(surface["boilerplate_ratio"], round(envelope / (envelope + payload_bytes), 3))

    def test_requires_explicit_canonical_bundle_root_and_measures_it(self):
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        script = ROOT / "scripts/history/measure-history-signal.py"
        with tempfile.TemporaryDirectory(dir=scratch) as temp_dir:
            root = Path(temp_dir)
            legacy = root / ".orbit/tasks/ORB-00001"
            legacy.mkdir(parents=True)
            (legacy / "comments.jsonl").write_text(json.dumps({"body": "legacy", "id": "1"}) + "\n")

            missing = subprocess.run(
                [sys.executable, str(script)],
                cwd=root,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(missing.returncode, 2, missing.stdout + missing.stderr)
            self.assertIn("tasks_root", missing.stderr)

            canonical = root / "home/.orbit/tasks/workspaces/ws_fixture"
            bundle = canonical / "ORB-00002"
            bundle.mkdir(parents=True)
            (bundle / "events.jsonl").write_text(json.dumps({"note": "ok", "type": "created"}) + "\n")
            (bundle / "comments.jsonl").write_text(json.dumps({"body": "canonical", "id": "2"}) + "\n")

            measured = subprocess.run(
                [sys.executable, str(script), str(canonical), "--json"],
                cwd=root,
                capture_output=True,
                text=True,
                check=True,
            )
            report = json.loads(measured.stdout)
            self.assertEqual(report["bundles"], 1)
            self.assertEqual(report["surfaces"][0]["entries"]["n"], 1)
            self.assertEqual(report["surfaces"][1]["entries"]["n"], 1)

    def test_documented_measurement_commands(self):
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as temp_dir:
            home = Path(temp_dir) / "home with spaces"
            bundle = home / ".orbit/tasks/workspaces/ws_example/ORB-00001"
            bundle.mkdir(parents=True)
            (bundle / "events.jsonl").write_text(json.dumps({"note": "seed", "type": "created"}) + "\n")
            (bundle / "comments.jsonl").write_text(json.dumps({"body": "seed"}) + "\n")
            sources = [
                "scripts/history/measure-history-signal.py",
                "scripts/history/check-history-note-size.sh",
                "docs/design/task-artifacts/4_decisions.md",
                "docs/design/task-artifacts/specs/task-bundle-v2.md",
            ]
            pattern = r'scripts/history/measure-history-signal\.py "\$HOME/\.orbit/tasks/workspaces/ws_example"(?: --json)?'
            for source in sources:
                commands = re.findall(pattern, (ROOT / source).read_text())
                self.assertTrue(commands, source)
                for command in commands:
                    with self.subTest(source=source, command=command):
                        result = subprocess.run(
                            command, shell=True, cwd=ROOT,
                            env={**os.environ, "HOME": str(home)},
                            capture_output=True, text=True, check=True,
                        )
                        if command.endswith("--json"):
                            report = json.loads(result.stdout)
                            self.assertEqual([s["entries"]["n"] for s in report["surfaces"]], [1, 1])
                        else:
                            self.assertRegex(result.stdout, r'\[events\.jsonl\]\n  entries n=1\b')
                            self.assertRegex(result.stdout, r'\[comments\.jsonl\]\n  entries n=1\b')


if __name__ == "__main__":
    unittest.main()
