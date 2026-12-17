#!/usr/bin/env python3
"""Regression tests for the dashboard free-name guard."""

from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
CHECKER = ROOT / "scripts/dashboard/check-dashboard-free-names.py"
DASHBOARD = Path("crates/orbit-web/assets/dashboard")


class FreeNamesTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        (self.root / DASHBOARD).mkdir(parents=True)
        self.app = self.root / DASHBOARD / "app.js"

    def run_guard(self):
        return subprocess.run(
            [sys.executable, str(CHECKER), "--root", str(self.root)],
            text=True, capture_output=True, check=False,
        )

    def test_missing_real_import_reports_use_line(self):
        source = (ROOT / DASHBOARD / "app.js").read_text(encoding="utf-8")
        self.assertEqual(source.count("  renderRunSteps,\n"), 1)
        source = source.replace("  renderRunSteps,\n", "", 1)
        self.app.write_text(source, encoding="utf-8")
        line = next(i for i, text in enumerate(source.splitlines(), 1)
                    if "renderRunSteps();" in text)
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(f"{DASHBOARD}/app.js:{line}: renderRunSteps", result.stderr)

    def test_bindings_globals_properties_and_scopes(self):
        self.app.write_text(
            "import { helper as imported } from './other.js';\n"
            "const local = 1;\n"
            "function f({item}, ...rest) { let x = item; return {x, local, rest}; }\n"
            "document.querySelector('x'); fetch('/'); imported(f({item: local}));\n"
            "const label = `value ${local}`;\n",
            encoding="utf-8",
        )
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stderr)
        with self.app.open("a", encoding="utf-8") as out:
            out.write("{ let hidden = 1; }\nhidden(); missingName();\n")
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(f"{DASHBOARD}/app.js:7: hidden", result.stderr)
        self.assertIn(f"{DASHBOARD}/app.js:7: missingName", result.stderr)

    def test_switch_discriminant_uses_enclosing_scope_not_case_block(self):
        self.app.write_text(
            "switch (value) { case 1: let value = 1; break; }\n",
            encoding="utf-8",
        )
        unresolved = self.run_guard()
        self.assertEqual(unresolved.returncode, 1, unresolved.stdout + unresolved.stderr)
        self.assertIn(f"{DASHBOARD}/app.js:1: value", unresolved.stderr)

        self.app.write_text(
            "let value = 1;\n"
            "switch (value) { case 1: let caseLocal = 2; break; }\n",
            encoding="utf-8",
        )
        declared = self.run_guard()
        self.assertEqual(declared.returncode, 0, declared.stdout + declared.stderr)

        with self.app.open("a", encoding="utf-8") as out:
            out.write("caseLocal;\n")
        leaked = self.run_guard()
        self.assertEqual(leaked.returncode, 1, leaked.stdout + leaked.stderr)
        self.assertIn(f"{DASHBOARD}/app.js:3: caseLocal", leaked.stderr)

    def test_parse_failure_is_not_silent(self):
        self.app.write_text("const = ;\n", encoding="utf-8")
        self.assertNotEqual(self.run_guard().returncode, 0)


if __name__ == "__main__":
    unittest.main()
