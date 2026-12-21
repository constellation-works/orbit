#!/usr/bin/env python3
"""Run security-review-trial.py against recorded pull requests through a stub `gh`."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/ci/security-review-trial.py"
CONTEXT = "Security review (trial)"
HEAD, NEXT_HEAD = "a" * 40, "b" * 40
VCS = "crates/orbit-engine/src/executor/automation/vcs"
PASS = "Would pass (agent-main): no listed path or label"
LABEL_HOLD = "Would hold (agent-main): label security"

# Answers `gh api` from state.json and keeps what is posted there. Reads leave
# the file alone, because `compare` runs several at once.
STUB = """#!{python}
import json, sys
state_path = {state!r}
state, before = (json.load(open(state_path)) for _ in range(2))
args = sys.argv[2:]
path = args[-1] if "--input" not in args else args[2]
if args[0] == "graphql":
    nodes = state.pop("merged", [])
    answer = {{"data": {{"search": {{"issueCount": len(nodes), "nodes": nodes,
              "pageInfo": {{"hasNextPage": False, "endCursor": None}}}}}}}}
elif "--input" in args:
    sha = path.rsplit("/", 1)[1]
    state["statuses"].setdefault(sha, []).insert(0, json.load(sys.stdin))
    answer = {{}}
elif "/statuses" in path:
    answer = [state["statuses"].get(path.split("/commits/")[1].split("/")[0], [])]
elif "/files" in path:
    if state["files"] is None:
        sys.exit("HTTP 502")
    answer = [state["files"][:100], state["files"][100:]]
else:
    pulls = state["pulls"]
    answer = pulls.pop(0) if len(pulls) > 1 else pulls[0]
if state != before:
    json.dump(state, open(state_path, "w"))
print(json.dumps(answer))
"""


def file(name, previous=None):
    return {"filename": name, **({"previous_filename": previous} if previous else {})}


class SecurityReviewTrialTests(unittest.TestCase):
    def setUp(self):
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        temporary = tempfile.TemporaryDirectory(dir=scratch, prefix="security-review-trial-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.state = self.root / "state.json"
        gh = self.root / "gh"
        gh.write_text(STUB.format(python=sys.executable, state=str(self.state)))
        gh.chmod(0o755)
        self.statuses = {}

    def pull(self, files, labels=(), base="agent-main", head=HEAD, count=None):
        return {"head": {"sha": head}, "base": {"ref": base},
                "labels": [{"name": label} for label in labels],
                "changed_files": count if count is not None else len(files or [])}

    def record(self, files, *, pulls=None, exit_code=0, **pull):
        """One workflow run. Returns the record now shown on the live head."""
        pulls = pulls or [self.pull(files, **pull)]
        self.state.write_text(json.dumps(
            {"pulls": pulls, "files": files, "statuses": self.statuses}))
        summary = self.root / "summary.md"
        result = subprocess.run(
            [sys.executable, "-I", str(SCRIPT), "record", "--repo", "o/r", "--pr", "7",
             "--run-url", "https://example.invalid/run"],
            capture_output=True, text=True, check=False,
            env={"PATH": f"{self.root}:/usr/bin:/bin", "GITHUB_STEP_SUMMARY": str(summary)})
        self.assertEqual(result.returncode, exit_code, result.stderr)
        self.statuses = json.loads(self.state.read_text())["statuses"]
        # Whatever the decision, nothing but a success is ever posted.
        for posted in self.statuses.values():
            for status in posted:
                self.assertEqual((status["state"], status["context"]), ("success", CONTEXT))
                self.assertLessEqual(len(status["description"]), 140)
        if exit_code:
            return None
        latest = self.statuses[pulls[-1]["head"]["sha"]][0]["description"]
        self.assertIn(latest, summary.read_text())
        return latest

    def test_recorded_pull_requests_by_path(self):
        cases = {
            "#15548": ([file("crates/orbit-runtime/src/host/forge/merged_check/history.rs")],
                       "Would hold (agent-main): path "
                       "crates/orbit-runtime/src/host/forge/merged_check/history.rs"),
            "#15554": ([file("crates/orbit-core/src/app/task/external_merge/auto_land.rs")],
                       "Would hold (agent-main): path "
                       "crates/orbit-core/src/app/task/external_merge/auto_land.rs"),
            "#15717, moved out of a listed directory": (
                [file(f"{VCS}/candidate/source_identity.rs",
                      previous=f"{VCS}/delivery/source_identity.rs")],
                f"Would hold (agent-main): path {VCS}/delivery/source_identity.rs"),
            "#15721, documentation": (
                [file("website/src/content/docs/how-to/dashboard/tasks.md")], PASS),
            "an exact entry": ([file("install.sh")], "Would hold (agent-main): path install.sh"),
            "names that only start like an entry": (
                [file("install.sh.md"), file("crates/orbit-exec/src/linux_sandbox_notes.rs"),
                 file("docs/.github/workflows/ci.yml")], PASS),
        }
        for name, (files, expected) in cases.items():
            with self.subTest(name):
                self.statuses = {}
                self.assertEqual(self.record(files), expected)

    def test_a_label_hold_outlives_the_label_until_the_next_push(self):
        files = [file("README.md")]
        self.assertEqual(self.record(files), PASS)
        self.assertEqual(self.record(files, labels=["docs"]), PASS)
        self.assertEqual(self.record(files, labels=["security"]), LABEL_HOLD)
        self.assertEqual(self.record(files), LABEL_HOLD)
        self.assertEqual(len(self.statuses[HEAD]), 2, "an unchanged decision is not posted again")
        self.assertEqual(self.record(files, head=NEXT_HEAD), PASS)

    def test_a_new_target_branch_is_decided_again_and_the_old_hold_returns(self):
        files = [file("README.md")]
        self.assertEqual(self.record(files, labels=["security"]), LABEL_HOLD)
        self.assertEqual(self.record(files, base="main"),
                         "Would pass (main): no listed path or label")
        self.assertEqual(self.record(files), LABEL_HOLD)

    def test_a_file_list_not_read_in_full_holds_and_is_read_again(self):
        many = [file(f"docs/{n}.md") for n in range(101)]
        self.assertEqual(self.record(many, count=3500),
                         "Would hold (agent-main): file list incomplete, 101 of 3500 read")
        self.assertEqual(self.record(many), PASS)
        self.statuses = {}
        self.assertEqual(self.record(None, count=4),
                         "Would hold (agent-main): file list incomplete, 0 of 4 read")

    def test_a_push_while_reading_is_decided_for_the_new_head_only(self):
        files = [file("README.md")]
        old, new = self.pull(files), self.pull(files, head=NEXT_HEAD)
        self.assertEqual(self.record(files, pulls=[old, new]), PASS)
        self.assertNotIn(HEAD, self.statuses)
        moving = [old, new] * 3
        self.record(files, pulls=moving, exit_code=3)

    def test_untrusted_names_stay_on_one_short_line(self):
        long = "crates/orbit-exec/src/linux_sandbox/`\n::error::" + "x" * 200
        shown = self.record([file(long)], base="feature/" + "y" * 200)
        self.assertEqual(shown.count("\n") + shown.count("`"), 0)
        self.assertTrue(shown.startswith("Would hold (feature/"), shown)
        # The branch is shortened, not lost, so the hold still stays.
        self.assertEqual(self.record([file("README.md")], base="feature/" + "y" * 200), shown)

    def test_compare_sets_merges_beside_the_answer_on_the_merged_commit(self):
        def merged(number, description, *, oid=HEAD, at="2026-12-22T00:10:00Z"):
            contexts = [{"context": CONTEXT, "description": description,
                         "createdAt": "2026-12-22T00:20:00Z"}] if description else []
            return {"number": number, "title": "t", "mergedAt": at, "baseRefName": "agent-main",
                    "headRefOid": HEAD, "changedFiles": 1, "labels": {"nodes": []},
                    "commits": {"nodes": [{"commit": {
                        "oid": oid, "status": {"contexts": contexts} if contexts else None}}]}}

        self.state.write_text(json.dumps({"pulls": [], "statuses": {}, "files": [file("a.md")],
                                          "merged": [
            merged(1, PASS), merged(2, LABEL_HOLD, at="2026-12-22T00:30:00Z"), merged(3, None),
            merged(4, "Would pass (main): no listed path or label"),
            merged(5, PASS, oid=NEXT_HEAD)]}))
        result = subprocess.run(
            [sys.executable, "-I", str(SCRIPT), "compare", "--json", "--since", "2026-12-22T00:00",
             "--until", "2026-12-22T01:00"], capture_output=True, text=True, check=False,
            env={"PATH": f"{self.root}:/usr/bin:/bin"})
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = [json.loads(line) for line in result.stdout.splitlines()]
        self.assertEqual(
            {row["number"]: (row["trial"], row["late"], row["agrees"]) for row in rows},
            {1: ("pass", True, True), 2: ("hold", False, False), 3: ("none", False, False),
             4: ("other base", True, False), 5: ("none", False, False)})

    def test_the_workflow_cannot_fail_block_or_run_pull_request_code(self):
        try:
            import yaml
        except ImportError:
            if os.environ.get("GITHUB_ACTIONS") == "true":
                raise
            self.skipTest("PyYAML is not installed")
        text = (ROOT / ".github/workflows/security-review-record.yml").read_text()
        workflow = yaml.safe_load(text)
        # PyYAML reads the key `on` as true.
        self.assertEqual(list(workflow[True]), ["pull_request"])
        self.assertEqual(workflow["permissions"], {})
        self.assertEqual(list(workflow["jobs"]), ["pr-state", "record"])
        steps = [step for job in workflow["jobs"].values() for step in job["steps"]]
        self.assertTrue(all(step["continue-on-error"] is True for step in steps))
        for job in workflow["jobs"].values():
            # Each step gives up before its job's limit would cancel the job.
            self.assertLess(sum(step["timeout-minutes"] for step in job["steps"]),
                            job["timeout-minutes"])
        job = workflow["jobs"]["record"]
        self.assertEqual(job["permissions"],
                         {"contents": "read", "pull-requests": "read", "statuses": "write"})
        self.assertNotIn(job["name"], ("Security review", CONTEXT))
        self.assertEqual((job["concurrency"]["cancel-in-progress"], job["concurrency"]["queue"]),
                         (False, "max"))
        checkout = next(step for step in job["steps"] if "uses" in step)["with"]
        self.assertEqual(checkout["ref"], "${{ github.event.repository.default_branch }}")
        self.assertIs(checkout["persist-credentials"], False)
        self.assertNotIn("pull_request.head.sha", text)
        self.assertNotIn("pull_request.head.ref", text)


if __name__ == "__main__":
    unittest.main()
