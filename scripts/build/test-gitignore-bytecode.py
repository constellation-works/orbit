#!/usr/bin/env python3
"""Guard key rules in the checkout's real .gitignore against regressions.

Each fixture repository copies the checkout's real .gitignore and runs Git with
global excludes disabled (`core.excludesFile=/dev/null`). It checks that:
- Python bytecode beside scripts/build helpers stays ignored while helper
  source stays visible;
- `.env`, `.env.local`, and `.env.production` are ignored at the repository
  root and under a nested directory, while `.env.example` stays trackable.
"""

import os
from pathlib import Path
import py_compile
import shutil
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
from guard_scratch import SCRATCH_ROOT


ROOT = Path(__file__).resolve().parents[2]
REAL_GITIGNORE = ROOT / ".gitignore"
# Host bytecode settings and git environment must not change what the fixture writes or lists.
DROPPED_ENV = ("PYTHONDONTWRITEBYTECODE", "PYTHONPYCACHEPREFIX")
SOURCES = {
    ".gitignore",
    "scripts/build/helper_fixture.py",
    "scripts/build/pkg/__init__.py",
    "scripts/build/pkg/sub.py",
}


def child_env():
    return {
        key: value
        for key, value in os.environ.items()
        if key not in DROPPED_ENV and not key.startswith("GIT_")
    }


def git(repo, *args, check=True):
    # An empty global excludes file keeps the verdict to the checkout's own .gitignore.
    return subprocess.run(
        ["git", "-c", "core.excludesFile=/dev/null", *args],
        cwd=repo,
        env=child_env(),
        check=check,
        text=True,
        capture_output=True,
    )


class GitignoreBytecodeTest(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="gitignore-bytecode-", dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.repo = Path(self.temporary.name)
        git(self.repo, "init", "-q")
        shutil.copyfile(REAL_GITIGNORE, self.repo / ".gitignore")
        self.build = self.repo / "scripts" / "build"
        (self.build / "pkg").mkdir(parents=True)
        (self.build / "helper_fixture.py").write_text("VALUE = 1\n")
        (self.build / "pkg" / "__init__.py").write_text("")
        (self.build / "pkg" / "sub.py").write_text("NAME = 'sub'\n")

    def untracked(self):
        listed = git(self.repo, "ls-files", "--others", "--exclude-standard", "-z").stdout
        return {path for path in listed.split("\0") if path}

    def assert_ignored(self, *paths):
        for path in paths:
            result = git(self.repo, "check-ignore", "-q", "--", path, check=False)
            self.assertEqual(result.returncode, 0, f"{path} should be ignored by Git")

    def test_import_bytecode_is_ignored_and_helper_source_stays_visible(self):
        # A normal import, with the host's bytecode settings removed, writes __pycache__ beside the helpers.
        subprocess.run(
            [sys.executable, "-c",
             "import sys; sys.path.insert(0, sys.argv[1]); import helper_fixture, pkg.sub",
             str(self.build)],
            cwd=self.repo,
            env=child_env(),
            check=True,
            text=True,
            capture_output=True,
        )
        generated = sorted(
            path.relative_to(self.repo).as_posix() for path in self.build.rglob("*.pyc")
        )
        # Non-vacuous: the import really produced bytecode in both directories.
        self.assertTrue(
            any(p.startswith("scripts/build/__pycache__/helper_fixture.") for p in generated),
            generated,
        )
        self.assertTrue(
            any(p.startswith("scripts/build/pkg/__pycache__/sub.") for p in generated),
            generated,
        )
        self.assertEqual(self.untracked(), SOURCES)
        self.assert_ignored(*generated)

    def test_compiled_file_written_beside_helpers_is_ignored(self):
        legacy = self.build / "legacy_fixture.pyc"
        py_compile.compile(
            str(self.build / "helper_fixture.py"), cfile=str(legacy), doraise=True
        )
        self.assertTrue(legacy.is_file())
        self.assertEqual(self.untracked(), SOURCES)
        self.assert_ignored("scripts/build/legacy_fixture.pyc", "scripts/build/legacy_fixture.pyo")


class GitignoreDotenvTest(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="gitignore-dotenv-", dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.repo = Path(self.temporary.name)
        git(self.repo, "init", "-q")
        shutil.copyfile(REAL_GITIGNORE, self.repo / ".gitignore")

    def test_dotenv_files_are_ignored_and_example_stays_trackable(self):
        (self.repo / "nested").mkdir()
        ignored = (
            ".env",
            ".env.local",
            ".env.production",
            "nested/.env",
            "nested/.env.local",
            "nested/.env.production",
        )
        trackable = (".env.example", "nested/.env.example")
        for path in (*ignored, *trackable):
            (self.repo / path).write_text("KEY=value\n")

        listed = git(self.repo, "ls-files", "--others", "--exclude-standard", "-z").stdout
        untracked = {path for path in listed.split("\0") if path}
        self.assertEqual(untracked, {".gitignore", *trackable})

        for path in ignored:
            result = git(self.repo, "check-ignore", "-q", "--", path, check=False)
            self.assertEqual(result.returncode, 0, f"{path} should be ignored by Git")
        for path in trackable:
            result = git(self.repo, "check-ignore", "-q", "--", path, check=False)
            self.assertEqual(result.returncode, 1, f"{path} should stay trackable by Git")


if __name__ == "__main__":
    unittest.main()
