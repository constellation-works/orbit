#!/usr/bin/env python3
"""Self-test for check-unused-dependencies.py against synthetic workspaces."""

import importlib.util
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPTS = Path(__file__).resolve().parent
CHECKER = SCRIPTS / "check-unused-dependencies.py"
REPO_ROOT = SCRIPTS.parents[1]


class UnusedDependencyGuardTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        (self.root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/fixture"]\n\n[workspace.dependencies]\nserde = "1"\n')

    def write_crate(self, manifest, sources):
        crate = self.root / "crates" / "fixture"
        (crate / "src").mkdir(parents=True, exist_ok=True)
        (crate / "Cargo.toml").write_text(manifest)
        for relative, text in sources.items():
            path = crate / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)

    def run_checker(self, version_only=()):
        """Check the fixture with `version_only` in place of the repository's lists."""
        spec = importlib.util.spec_from_file_location("unused_dependencies", CHECKER)
        checker = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(checker)
        checker.KEPT = {"VERSION_ONLY": {pair: "fixture" for pair in version_only}}
        problems = checker.check_workspace(self.root)
        return int(bool(problems)), "\n".join(problems)

    def check_version_only(self, declaration, source="pub fn value() -> u8 { 1 }\n"):
        (self.root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/fixture"]\n')
        self.write_crate(f'[package]\nname = "fixture"\n\n[dependencies]\nserde = {declaration}\n',
                         {"src/lib.rs": source})
        return self.run_checker(version_only=[("fixture", "serde")])

    def test_unused_normal_dependency_fails(self):
        self.write_crate('[package]\nname = "fixture"\n\n[dependencies]\nserde = { workspace = true }\n',
                         {"src/lib.rs": "pub fn value() -> u8 { 1 }\n"})
        code, output = self.run_checker()
        self.assertEqual(code, 1, output)
        self.assertIn("dependencies.serde is unused", output)

    def test_normal_dependency_used_only_by_tests_is_misplaced(self):
        self.write_crate('[package]\nname = "fixture"\n\n[dependencies]\nserde = { workspace = true }\n',
                         {"src/lib.rs": "pub fn value() -> u8 { 1 }\n",
                          "tests/serde.rs": "use serde::Serialize;\n"})
        code, output = self.run_checker()
        self.assertEqual(code, 1, output)
        self.assertIn("used only by test targets; move it to [dev-dependencies]", output)

    def test_target_specific_unused_dependency_fails(self):
        self.write_crate('[package]\nname = "fixture"\n\n[target.\'cfg(unix)\'.dependencies]\nserde = { workspace = true }\n',
                         {"src/lib.rs": "pub fn value() -> u8 { 1 }\n"})
        code, output = self.run_checker()
        self.assertEqual(code, 1, output)
        self.assertIn("target.cfg(unix).dependencies.serde is unused", output)

    def test_dev_dependency_referenced_from_tests_passes(self):
        self.write_crate('[package]\nname = "fixture"\n\n[dev-dependencies]\nserde = { workspace = true }\n',
                         {"src/lib.rs": "pub fn value() -> u8 { 1 }\n",
                          "tests/serde.rs": "use serde::Serialize;\n"})
        code, output = self.run_checker()
        self.assertEqual(code, 0, output)

    def test_orphaned_workspace_dependency_fails(self):
        self.write_crate('[package]\nname = "fixture"\n', {"src/lib.rs": "pub fn value() -> u8 { 1 }\n"})
        code, output = self.run_checker()
        self.assertEqual(code, 1, output)
        self.assertIn("[workspace.dependencies] serde is declared by no member", output)

    def test_dependency_kept_to_fix_an_exact_version_passes(self):
        for declaration in ('"=1.2.3"', '{ version = "=1.2.3", default-features = false }'):
            with self.subTest(declaration):
                code, output = self.check_version_only(declaration)
                self.assertEqual(code, 0, output)

    def test_dependency_kept_to_fix_a_version_refuses_a_loose_one(self):
        for declaration in ('"1.2.3"', '"=1.2"', '">=1.2.3"', '"=1.2.3, <2"', "{ workspace = true }",
                            '{ git = "https://example.invalid/serde", rev = "0" }'):
            with self.subTest(declaration):
                code, output = self.check_version_only(declaration)
                self.assertEqual(code, 1, output)
                self.assertIn("declare it here as an exact version", output)

    def test_version_only_entry_that_is_referenced_or_undeclared_fails(self):
        code, output = self.check_version_only('"=1.2.3"', "use serde::Serialize;\n")
        self.assertEqual(code, 1, output)
        self.assertIn("remove its VERSION_ONLY entry", output)

        self.write_crate('[package]\nname = "fixture"\n', {"src/lib.rs": "pub fn value() -> u8 { 1 }\n"})
        code, output = self.run_checker(version_only=[("fixture", "serde")])
        self.assertEqual(code, 1, output)
        self.assertIn("VERSION_ONLY entry fixture/serde matches no declaration", output)

    def test_repository_tree_passes(self):
        result = subprocess.run([sys.executable, str(CHECKER), str(REPO_ROOT)],
                                capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 0, result.stdout)


if __name__ == "__main__":
    unittest.main()
