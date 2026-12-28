#!/usr/bin/env python3
"""Self-test for check-sandbox-test-support.py against synthetic workspaces."""

from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


CHECKER = Path(__file__).resolve().parent / "check-sandbox-test-support.py"

RUNTIME = """[package]
name = "runtime"

[features]
{features}
[dependencies]
cw-sandbox = {sandbox}
{more}"""


class SandboxTestSupportGuardTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.lock = '[[package]]\nname = "runtime"\ndependencies = ["cw-sandbox"]\n'
        self.shared = ""

    def run_checker(self, *, sandbox='"=0.2.0"', features="", more="", app=""):
        crates = {"runtime": RUNTIME.format(features=features, sandbox=sandbox, more=more)}
        if app:
            crates["app"] = f'[package]\nname = "app"\n\n{app}'
        for name, manifest in crates.items():
            (self.root / "crates" / name).mkdir(parents=True, exist_ok=True)
            (self.root / "crates" / name / "Cargo.toml").write_text(manifest)
        (self.root / "Cargo.toml").write_text(
            f'[workspace]\nmembers = ["crates/*"]\n\n[workspace.dependencies]\n{self.shared}')
        (self.root / "Cargo.lock").write_text(self.lock)
        result = subprocess.run([sys.executable, str(CHECKER), str(self.root)],
                                capture_output=True, text=True, check=False)
        return result.returncode, result.stdout + result.stderr

    def refused(self, *expected, **workspace):
        code, output = self.run_checker(**workspace)
        self.assertEqual(code, 1, output)
        for text in expected:
            self.assertIn(text, output)

    def passed(self, **workspace):
        code, output = self.run_checker(**workspace)
        self.assertEqual(code, 0, output)

    FORWARD = 'test-support = ["cw-sandbox/test-support"]\n'

    def test_a_dev_dependency_and_an_unused_forward_pass(self):
        self.passed(
            features=self.FORWARD,
            more='\n[dev-dependencies]\ncw-sandbox = { version = "=0.2.0", features = ["test-support"] }\n',
            app='[dependencies]\nruntime = { path = "../runtime" }\n\n[dev-dependencies]\n'
                'runtime = { path = "../runtime", features = ["test-support"] }\n')

    def test_a_direct_dependency_that_turns_it_on_is_refused(self):
        self.refused("without dev-dependencies", "runtime [its dependencies]",
                     sandbox='{ version = "=0.2.0", features = ["test-support"] }')

    def test_a_default_feature_that_forwards_it_is_refused(self):
        self.refused("runtime [default] -> runtime [test-support]",
                     features='default = ["test-support"]\n' + self.FORWARD)

    def test_another_crates_shipped_dependency_that_forwards_it_is_refused(self):
        for table in ("dependencies", "build-dependencies", "target.'cfg(unix)'.dependencies"):
            with self.subTest(table=table):
                self.refused(
                    "app [its dependencies] -> runtime [test-support]", features=self.FORWARD,
                    app=f'[{table}]\nruntime = {{ path = "../runtime", features = ["test-support"] }}\n')

    def test_a_renamed_or_optional_dependency_is_followed(self):
        self.refused(
            "runtime [default] -> cw-sandbox [test-support]",
            features='default = ["sandbox?/test-support"]\n',
            more='sandbox = { package = "cw-sandbox", version = "=0.2.0", optional = true }\n')

    def test_a_shared_declaration_that_turns_it_on_is_refused(self):
        self.shared = 'cw-sandbox = { version = "=0.2.0", features = ["test-support"] }\n'
        self.refused("without dev-dependencies", sandbox="{ workspace = true }")

    def test_a_dependent_outside_the_workspace_is_refused(self):
        self.lock += '\n[[package]]\nname = "outsider"\ndependencies = ["cw-sandbox 0.2.0"]\n'
        self.refused("outsider is not a workspace crate")

    def test_a_workspace_without_the_crate_is_refused(self):
        self.lock = ""
        (self.root / "crates").mkdir()
        manifest = '[package]\nname = "runtime"\n'
        (self.root / "crates/runtime").mkdir()
        (self.root / "crates/runtime/Cargo.toml").write_text(manifest)
        (self.root / "Cargo.toml").write_text("[workspace]\n")
        (self.root / "Cargo.lock").write_text("")
        result = subprocess.run([sys.executable, str(CHECKER), str(self.root)],
                                capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("remove this check", result.stdout)


if __name__ == "__main__":
    unittest.main()
