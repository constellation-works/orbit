#!/usr/bin/env python3
"""Fixture checks for the activity instruction and auto-task word budget."""

import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import yaml


SCRIPTS = Path(__file__).resolve().parent
CHECKER = SCRIPTS / "check-instruction-size.py"
CHECKER_SPEC = importlib.util.spec_from_file_location("instruction_size", CHECKER)
CHECKER_MODULE = importlib.util.module_from_spec(CHECKER_SPEC)
sys.modules[CHECKER_SPEC.name] = CHECKER_MODULE
CHECKER_SPEC.loader.exec_module(CHECKER_MODULE)

ACTIVITY = CHECKER_MODULE.ACTIVITY_DIR
AUTO_TASK = CHECKER_MODULE.AUTO_TASK_DIR
RETIRED = CHECKER_MODULE.RETIRED_SOURCE
BUDGET = CHECKER_MODULE.BUDGET


class InstructionSizeTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.retire()

    def write(self, relative, text):
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def activity(self, name, instruction):
        self.write(f"{ACTIVITY}/{name}.yaml", yaml.safe_dump({
            "schemaVersion": 2,
            "kind": "Activity",
            "metadata": {"name": name},
            "spec": {"type": "agent_loop", "instruction": instruction},
        }))

    def auto_task(self, name, description, criteria):
        self.write(f"{AUTO_TASK}/{name}.yaml", yaml.safe_dump({
            "schemaVersion": 1,
            "name": name,
            "template": {"title": name, "description": description, "acceptance_criteria": criteria},
        }))

    def retire(self, *names):
        entries = "".join(
            f'    RetiredAutoTask {{\n        name: "{name}",\n'
            f'        template: include_str!("../../../assets/auto_tasks/{name}.yaml"),\n    }},\n'
            for name in names
        )
        self.write(RETIRED, "pub(crate) struct RetiredAutoTask {\n    pub name: &'static str,\n}\n"
                   "pub(crate) const RETIRED_AUTO_TASK_FILES: &[RetiredAutoTask] = &[\n"
                   f"{entries}];\n")

    def budget(self, default, files):
        self.write(BUDGET, json.dumps({"default": default, "files": files}, indent=2, sort_keys=True) + "\n")

    def errors(self):
        return CHECKER_MODULE.check(self.root)

    def test_word_is_a_whitespace_token_across_yaml_folded_lines(self):
        self.activity("alpha", "one two\nthree   four\n")
        self.budget(10, {f"{ACTIVITY}/alpha.yaml": 4})
        self.assertEqual(self.errors(), [])
        self.budget(10, {f"{ACTIVITY}/alpha.yaml": 3})
        self.assertEqual(len(self.errors()), 1)
        self.assertIn("4 words, limit 3", self.errors()[0])

    def test_limit_is_inclusive_and_names_file_count_and_limit(self):
        self.activity("alpha", "one two three four five")
        self.budget(10, {f"{ACTIVITY}/alpha.yaml": 5})
        self.assertEqual(self.errors(), [])
        self.budget(10, {f"{ACTIVITY}/alpha.yaml": 4})
        [error] = self.errors()
        self.assertIn(f"{ACTIVITY}/alpha.yaml", error)
        self.assertIn("5 words, limit 4", error)
        self.assertIn(BUDGET, error)

    def test_auto_task_body_counts_description_and_acceptance_criteria(self):
        self.auto_task("beta", "alpha beta", ["gamma delta epsilon"])
        self.budget(10, {f"{AUTO_TASK}/beta.yaml": 5})
        self.assertEqual(self.errors(), [])
        self.budget(10, {f"{AUTO_TASK}/beta.yaml": 4})
        [error] = self.errors()
        self.assertIn(f"{AUTO_TASK}/beta.yaml", error)
        self.assertIn("5 words, limit 4", error)

    def test_unbudgeted_file_takes_the_default(self):
        self.activity("fresh", "one two three four")
        self.budget(4, {})
        self.assertEqual(self.errors(), [])
        self.budget(3, {})
        [error] = self.errors()
        self.assertIn(f"{ACTIVITY}/fresh.yaml", error)
        self.assertIn("4 words, limit 3", error)
        self.assertIn("the default", error)

    def test_retired_template_is_not_measured(self):
        self.retire("beta")
        self.auto_task("beta", "one two three four five six", [])
        self.budget(1, {})
        self.assertEqual(self.errors(), [])

    def test_activity_without_instruction_is_not_measured(self):
        self.write(f"{ACTIVITY}/bare.yaml", yaml.safe_dump({"spec": {"type": "sleep"}}))
        self.budget(1, {})
        self.assertEqual(self.errors(), [])

    def test_budget_entry_for_an_unmeasured_file_fails(self):
        self.budget(10, {f"{ACTIVITY}/gone.yaml": 5})
        [error] = self.errors()
        self.assertIn(f"{ACTIVITY}/gone.yaml", error)
        self.assertIn("remove it", error)

    def test_non_positive_or_non_integer_limit_is_rejected(self):
        self.activity("alpha", "one")
        for bad in (0, -1, 1.5, True, "5"):
            with self.subTest(limit=bad):
                self.budget(10, {f"{ACTIVITY}/alpha.yaml": bad})
                with self.assertRaises(ValueError):
                    self.errors()

    def test_missing_retired_list_fails_closed(self):
        self.activity("alpha", "one")
        self.budget(10, {})
        (self.root / RETIRED).write_text("pub(crate) const OTHER: u8 = 1;\n")
        with self.assertRaises(ValueError):
            self.errors()

    def test_cli_exits_one_on_violation_and_zero_when_within_budget(self):
        self.activity("alpha", "one two three")
        self.budget(10, {f"{ACTIVITY}/alpha.yaml": 2})
        failing = subprocess.run(
            [sys.executable, str(CHECKER), "--root", str(self.root)],
            capture_output=True, text=True,
        )
        self.assertEqual(failing.returncode, 1)
        self.assertIn(f"{ACTIVITY}/alpha.yaml: 3 words, limit 2", failing.stderr)
        self.budget(10, {f"{ACTIVITY}/alpha.yaml": 3})
        passing = subprocess.run(
            [sys.executable, str(CHECKER), "--root", str(self.root)],
            capture_output=True, text=True,
        )
        self.assertEqual(passing.returncode, 0, passing.stderr)

    def test_cli_rejects_unknown_arguments(self):
        result = subprocess.run([sys.executable, str(CHECKER), "--bogus"], capture_output=True, text=True)
        self.assertEqual(result.returncode, 2)


if __name__ == "__main__":
    unittest.main()
