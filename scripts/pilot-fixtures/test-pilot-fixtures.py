#!/usr/bin/env python3
"""Offline checks for the task-pilot origin fixtures and runner."""

import json
import os
import re
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from contextlib import closing
from pathlib import Path
from unittest.mock import patch

import run
from suite import HERE, ROOT, comparison, expand, load_cases, majority, materialize, score

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
from guard_scratch import SCRATCH_ROOT


def verdict(task_id, **fields):
    return {
        "partition_index": 0, "observed_revision": "commit", "observed_tree": "tree",
        "task_ids": [task_id], "tasks": [{
            "task_id": task_id, "disposition": "selectors", "recommended_complexity": "low",
            "context_files_after": ["file:src/lib.rs"], **fields,
        }],
    }


def backticked_tags_after_tagged(line):
    """Mirror guide_trigger_tags: backticked tags after "tagged", joined by or, and or commas."""
    tags = []
    for match in re.finditer(r"\btagged\b", line, re.IGNORECASE):
        for word in line[match.end():].split():
            word = word.rstrip(",.;")
            if word.lower() in {"or", "and"}:
                continue
            if not re.fullmatch(r"`[^`]+`", word):
                break
            tags.append(word.strip("`").lower())
    return tags


class OriginFixtures(unittest.TestCase):
    def setUp(self):
        self.cases, self.exclusions = load_cases()

    def test_every_spec_origin_is_covered_or_explained(self):
        spec = ROOT / "docs/design/task-pilot/specs/instruction-core.md"
        origins = set(re.findall(r"ORB-\d+|#\d{4,}|5cdbd62a0", spec.read_text(encoding="utf-8")))
        self.assertEqual(origins - {"ORB-33786"}, self.cases.keys() | self.exclusions.keys())

    def test_codeql_guide_rules_backtick_the_trigger_tag(self):
        # task_pilot.yaml and admit_guide_gate read only backticked tags after "tagged".
        checked = []
        for origin, case in self.cases.items():
            for path, text in case["tree"].items():
                if Path(path).name not in {"AGENTS.md", "CLAUDE.md"}:
                    continue
                for line in text.splitlines():
                    if "CodeQL" not in line or not re.search(r"\btagged\b", line, re.IGNORECASE):
                        continue
                    checked.append(origin)
                    with self.subTest(origin=origin, line=line):
                        triggers = backticked_tags_after_tagged(line)
                        self.assertTrue(triggers, "CodeQL trigger tag must be backticked after tagged")
                        tags = {tag.lower() for tag in case["task"].get("tags", [])}
                        self.assertLessEqual(tags, set(triggers))
        self.assertTrue(checked, "expected CodeQL guide-rule fixtures")

    def test_case_trees_are_pinnable_and_a_repeat_reuses_identical_source(self):
        with tempfile.TemporaryDirectory(dir=SCRATCH_ROOT) as directory:
            for index, (origin, case) in enumerate(self.cases.items()):
                with self.subTest(origin=origin):
                    path = Path(directory) / str(index)
                    revision, tree = materialize(path, case["tree"])
                    self.assertRegex(revision, r"^[0-9a-f]{40}$")
                    self.assertRegex(tree, r"^[0-9a-f]{40}$")
            path = Path(directory) / "repeat"
            self.assertEqual((revision, tree), materialize(path, case["tree"]))

    def test_dry_run_needs_no_orbit_or_model(self):
        # Only the Python executable is needed, even though this covers the matrix.
        command = [sys.executable, "-B", str(HERE / "run.py"), "--dry-run",
                   "--crew", "haiku@high", "--crew", "luna@high"]
        response = subprocess.run(command, check=True, capture_output=True, text=True,
                                  env=dict(os.environ, PATH="", CI="true"))
        plan = json.loads(response.stdout)
        self.assertEqual(plan["repeats"], 3)
        self.assertEqual(plan["cases"], list(self.cases))
        self.assertEqual(plan["attempts_per_crew"], 3 * len(self.cases))
        self.assertEqual(plan["crews"], ["haiku@high", "luna@high"])
        self.assertRegex(plan["runs"]["baseline"]["sha256"], r"^[a-f0-9]{64}$")


class Scoring(unittest.TestCase):
    def test_fields_and_hold_severity_ignore_explanation_wording(self):
        expected = {
            "holds": True, "equals": {"disposition": "selectors"},
            "contains": {"contract_conflicts": [{"criterion": 1}]},
            "absent": ["required_os"],
        }
        output = verdict("task", contract_conflicts=[{"criterion": 1, "evidence": "any text"}])
        self.assertEqual([], score(output, expected, "task", "commit", "tree", {}))
        output["tasks"][0]["contract_conflicts"][0]["criterion"] = 2
        self.assertEqual(["contains:contract_conflicts"],
                         score(output, expected, "task", "commit", "tree", {}))
        self.assertEqual(["pinned_source"], score(output, expected, "task", "commit", "old", {}))

    def test_action_candidate_requires_classified_subject_and_reason(self):
        candidate = {"criterion": 1, "tool": "orbit.decision.submit"}
        partition = {"operator_tool_candidates": {"task": [candidate]}}
        advisory = [{"text": "Optional note", "holds_promotion": False}]
        output = verdict("task", utility_warnings=advisory)
        self.assertEqual(["holds"], score(output, {"holds": False}, "task", "commit", "tree", partition))
        output["tasks"][0]["operator_tool_classifications"] = [
            candidate | {"classification": "subject", "reason": "Schema only"}
        ]
        self.assertEqual([], score(output, {"holds": False}, "task", "commit", "tree", partition))

    def test_majority_and_comparison_are_per_crew(self):
        def votes(*values):
            return {"outcome": majority([{"outcome": value} for value in values])}

        old = {"case": {"first": votes("pass", "fail", "pass"), "second": votes("fail", "fail", "pass")}}
        new = {"case": {"first": votes("fail", "pass", "fail"), "second": votes("fail", "pass", "inconclusive")}}
        self.assertEqual(comparison(old, new), {
            "regressions": [{"origin": "case", "crew": "first"}],
            "prior_failures": [{"origin": "case", "crew": "second"}],
            "inconclusive": [{"origin": "case", "crew": "second"}],
        })


class OperatorRunner(unittest.TestCase):
    def test_corpus_origin_prepared_input_matches_host_mapping(self):
        cases, _ = load_cases()
        case = cases["ORB-30104"]
        inputs = run.job_input(case, {"task": "task", "revision": "commit"}, ROOT, "pilot@high")
        self.assertEqual(inputs["partition"]["agent_corpus_mappings"], {
            "task": {"set": True, "index": "corpus/INDEX.md",
                     "activities": {"task_pilot": "corpus/INDEX.md"}},
        })
        self.assertIn("[pilot.md](pilot.md)", case["tree"]["corpus/INDEX.md"])
        self.assertIn("corpus/pilot.md", case["tree"])
        self.assertFalse(case["expect"]["holds"])
        self.assertEqual(case["expect"]["contains"]["context_files_after"],
                         ["file:corpus/INDEX.md", "file:corpus/pilot.md"])

    def test_crew_pool_includes_each_reference_only_once(self):
        settings = {"workflow.purpose_crews.task_pilot": ["a@high:200", "b@auto:1", "a@high:1"],
                    "workflow.low_complexity_crews": ["c:10"], "workflow.default_crew": "d"}
        self.assertEqual(run.crew_pool(settings, None), ["a@high", "b@auto"])
        del settings["workflow.purpose_crews.task_pilot"]
        self.assertEqual(run.crew_pool(settings, None), ["c"])
        del settings["workflow.low_complexity_crews"]
        self.assertEqual(run.crew_pool(settings, None), ["d"])

    def test_job_passes_prepared_evidence_and_uses_read_only_activity(self):
        cases, _ = load_cases()
        case = cases["ORB-29756"]
        bindings = {"task": "task", "revision": "commit"}
        inputs = run.job_input(case, bindings, ROOT, "pilot@auto")
        self.assertEqual(inputs["inspection_revision"], "commit")
        self.assertIn("orbit.task.add", inputs["implementation_lane"]["tools"])
        self.assertNotIn("orbit.decision.submit", inputs["implementation_lane"]["tools"])
        self.assertEqual(inputs["crew_config_key"], "workflow.purpose_crews.task_pilot")
        self.assertEqual(inputs["partition"]["context_creation_selectors"]["task"],
                         ["file:docs/reference/label.md"])
        with tempfile.TemporaryDirectory(dir=SCRATCH_ROOT) as directory:
            job = Path(directory) / "job.yaml"
            run.write_job(job, inputs)
            document = run.yaml.safe_load(job.read_text(encoding="utf-8"))
        self.assertEqual(document["spec"]["steps"], [
            {"id": "pilot", "target": "activity:task_pilot", "default_input": inputs},
        ])

    def test_completed_run_uses_real_receipt_shape_and_counts_audit_evidence(self):
        with tempfile.TemporaryDirectory(dir=SCRATCH_ROOT) as directory:
            root = Path(directory)
            ref = "a" * 64
            blob = root / "state/audit/blobs/aa" / ref
            blob.parent.mkdir(parents=True)
            blob.write_text("fixture prompt", encoding="utf-8")
            with closing(sqlite3.connect(root / "orbit.db")) as connection, connection:
                connection.execute("""CREATE TABLE invocations
                    (id INTEGER PRIMARY KEY, job_run_id, activity_id, input_tokens, cache_read_tokens,
                     cache_create_tokens, cache_create_1h_tokens)""")
                connection.execute("INSERT INTO invocations VALUES (1, 'run', 'pilot', 20, 3, 2, 1)")
            responses = [
                {"run_id": "run", "state": "success", "wait_timeout": False},
                {"events": [{"stdin_blob_ref": ref, "provider": "codex", "model": "model"}]},
                {"run": {"agent_executions": [{"activity_id": "pilot", "crew": "pilot@high"}]}},
                {"step_output": verdict("task")},
            ]
            inputs = {"task_ids": ["task"], "partition": {}}
            expected = expand({"holds": False}, {})
            with patch.object(run, "orbit", side_effect=responses) as cli:
                result = run.pilot(root, root, root / "job.yaml", inputs, expected,
                                   "commit", "tree", "pilot@high", 3600)
            self.assertEqual(cli.call_count, 4)
        self.assertEqual(result["outcome"], "pass")
        self.assertEqual(result["prompt_bytes"], 14)
        self.assertEqual(result["prompt_tokens"], 26)


if __name__ == "__main__":
    unittest.main()
