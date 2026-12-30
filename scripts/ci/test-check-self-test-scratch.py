#!/usr/bin/env python3
"""Exercise check-self-test-scratch.py on small guardrail trees."""

from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

from guard_scratch import SCRATCH_ROOT


CI = Path(__file__).resolve().parent
SHARED = (
    "from pathlib import Path\nimport sys\nimport tempfile\n"
    'sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))\n'
    "from guard_scratch import SCRATCH_ROOT\n"
    "ROOT = Path(__file__).resolve().parents[2]\n"
    "def case():\n"
    "    with tempfile.TemporaryDirectory(dir=SCRATCH_ROOT) as directory:\n"
    '        (Path(directory) / ".orbit/tmp").mkdir(parents=True)\n'
    '        return (ROOT / "Cargo.toml").read_text()\n'
)
HEADER = "import os, shutil, tempfile\nfrom pathlib import Path\nROOT = Path(__file__).resolve().parents[2]\n"


class SelfTestScratchTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="self-test-scratch-", dir=SCRATCH_ROOT)
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.write("scripts/ci/ci-guardrails.sh",
                   '  run_guard "$repo_root/scripts/qa/test-example.py"\n')
        for name in ("check-self-test-scratch.py", "guard_scratch.py"):
            shutil.copy2(CI / name, self.root / "scripts/ci" / name)

    def write(self, relative, text):
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def check(self):
        return subprocess.run([sys.executable, str(self.root / "scripts/ci/check-self-test-scratch.py")],
                              capture_output=True, text=True, timeout=60)

    def assert_accepted(self):
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def assert_refused(self, location):
        result = self.check()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(f"{location}: scratch inside the checkout", result.stderr)
        self.assertIn("scripts/ci/guard_scratch.py", result.stderr)

    def test_shared_helper_and_fixture_scratch_are_accepted(self):
        self.write("scripts/qa/test-example.py", SHARED)
        self.assert_accepted()

    def test_python_checkout_scratch_is_refused_by_file_and_line(self):
        cases = {
            "literal": 'tempfile.mkdtemp(dir=".orbit/tmp")\n',
            "wrapped": 'tempfile.mkdtemp(dir=Path(".orbit/tmp"))\n',
            "joined": 'tempfile.TemporaryDirectory(dir=ROOT / ".orbit/tmp")\n',
            "split": 'SCRATCH = ROOT / ".orbit" / "tmp"\n',
            "own path": 'scratch = Path(__file__).resolve().parents[2] / ".orbit/tmp"\n',
            "imported root": 'from suite import ROOT; tempfile.mkdtemp(dir=ROOT / ".orbit/tmp")\n',
            "managed scratch": 'tempfile.mkdtemp(dir=os.environ["ORBIT_SCRATCH_DIR"])\n',
            "other directory": '(ROOT / "work").mkdir()\n',
            "removal": 'shutil.rmtree(ROOT / "work")\n',
            "parameter": 'case = lambda root: tempfile.mkdtemp(dir=root / ".orbit/tmp")\n',
        }
        for name, line in cases.items():
            with self.subTest(case=name):
                self.write("scripts/qa/test-example.py", HEADER + line)
                self.assert_refused("scripts/qa/test-example.py:4")

    def test_a_name_is_followed_within_its_own_scope(self):
        self.write("scripts/qa/test-example.py", "ROOT: Path = Path(__file__).resolve().parents[2]\nROOT.mkdir()\n")
        self.assert_refused("scripts/qa/test-example.py:2")
        self.write("scripts/qa/test-example.py", HEADER + (
            "def fixture(directory):\n    ROOT = Path(directory)\n    (ROOT / '.orbit/tmp').mkdir()\n"))
        self.assert_accepted()
        self.write("scripts/qa/test-example.py", HEADER + (
            "def fixture():\n    base = ROOT\n    work = base / 'work'\n    work.mkdir()\n"))
        self.assert_refused("scripts/qa/test-example.py:7")

    def test_loaded_modules_and_nested_suites_are_covered(self):
        bad = HEADER + 'SCRATCH = ROOT / ".orbit/tmp"\n'
        self.write("scripts/qa/test-example.py", "from example_tests import *\n")
        self.write("scripts/qa/example_tests.py", bad)
        self.assert_refused("scripts/qa/example_tests.py:4")
        self.write("scripts/ci/ci-guardrails.sh",
                   '  run_exclusive_guard "$repo_root/scripts/qa/test-example.sh"\n')
        self.write("scripts/qa/test-example.sh", 'python3 "$ROOT/scripts/qa/test-nested.py"\n')
        self.write("scripts/qa/test-nested.py", bad)
        self.assert_refused("scripts/qa/test-nested.py:4")

    def test_shell_suites_follow_the_checkout_variable(self):
        self.write("scripts/ci/ci-guardrails.sh",
                   '  start_waiting_guard "$repo_root/scripts/qa/test-example.sh"\n')
        root = 'ROOT="$(cd "$(dirname "$0")/../.." && pwd)"\nTMP="$(mktemp -d)"\n'
        self.write("scripts/qa/test-example.sh",
                   root + 'mkdir -p "$TMP/checkout/.orbit/tmp"\ncp "$ROOT/Cargo.toml" "$TMP"\n')
        self.assert_accepted()
        for line in ('work="$(mktemp -d "$ROOT/.orbit/tmp/case.XXXXXX")"', 'mkdir -p "$ROOT/work"'):
            with self.subTest(line=line):
                self.write("scripts/qa/test-example.sh", root + line + "\n")
                self.assert_refused("scripts/qa/test-example.sh:3")

    def test_workflow_listing_checks_are_scanned_in_both_phases(self):
        self.write("scripts/qa/test-example.py", SHARED)
        self.write("scripts/ci/check-ci-macos.sh",
                   'repo_root="$(cd "$(dirname "$0")/../.." && pwd)"\nmkdir "$repo_root/work"\n')
        for wrapper in ("", "run_lowered "):
            with self.subTest(wrapper=wrapper):
                self.write("scripts/ci/ci-guardrails.sh",
                           '  run_guard "$repo_root/scripts/qa/test-example.py"\n'
                           f'  run_phase workflow-test-list-build {wrapper}'
                           '"$repo_root/scripts/ci/check-ci-macos.sh" --workspace-build\n')
                self.assert_refused("scripts/ci/check-ci-macos.sh:2")

    def test_nothing_to_check_is_an_error(self):
        self.write("scripts/ci/ci-guardrails.sh", '  # run_guard "$repo_root/scripts/qa/test-example.py"\n')
        result = self.check()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("found no self-test", result.stderr)


if __name__ == "__main__":
    unittest.main()
