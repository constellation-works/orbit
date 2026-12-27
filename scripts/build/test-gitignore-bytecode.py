#!/usr/bin/env python3
"""Guard key rules in the checkout's real .gitignore against regressions.

Each fixture repository copies the checkout's real .gitignore and runs Git with
global/system config and global excludes disabled (`core.excludesFile=/dev/null`).
The dotenv fixture also initializes with `--template=`. It checks that:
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
from unittest import mock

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
    # Disable global/system config and global excludes so the verdict depends only on the checkout.
    env = child_env()
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    return subprocess.run(
        ["git", "-c", "core.excludesFile=/dev/null", *args],
        cwd=repo,
        env=env,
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
        git(self.repo, "init", "-q", "--template=")
        shutil.copyfile(REAL_GITIGNORE, self.repo / ".gitignore")

    def _run_dotenv_case(self, gitignore_path, env):
        result = unittest.TestResult()
        case = GitignoreDotenvTest("test_dotenv_files_are_ignored_and_example_stays_trackable")
        with (
            mock.patch.dict(os.environ, env, clear=True),
            mock.patch.object(sys.modules[__name__], "REAL_GITIGNORE", gitignore_path),
        ):
            case.run(result)
        return result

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

    def test_dotenv_check_ignores_host_git_template(self):
        with tempfile.TemporaryDirectory(prefix="gitignore-dotenv-template-", dir=SCRATCH_ROOT) as d:
            base = Path(d)
            empty_home = base / "empty-home"
            empty_home.mkdir()
            template_dir = base / "template"
            (template_dir / "info").mkdir(parents=True)
            (template_dir / "info" / "exclude").write_text(".env\n.env.local\n.env.production\n")
            excludes_file = base / "host-excludes"
            excludes_file.write_text(".env\n.env.local\n.env.production\n")
            planted_home = base / "planted-home"
            (planted_home / ".config" / "git").mkdir(parents=True)
            git_config = (
                f"[init]\n\ttemplateDir = {template_dir}\n"
                f"[core]\n\texcludesFile = {excludes_file}\n"
            )
            (planted_home / ".gitconfig").write_text(git_config)
            (planted_home / ".config" / "git" / "config").write_text(git_config)

            equivalent_gitignore = base / "equivalent.gitignore"
            equivalent_gitignore.write_text(
                ".en[v]\n.en[v].*\n!.en[v].example\n!.en[v].*.example\n"
            )
            incomplete_gitignore = base / "incomplete.gitignore"
            incomplete_gitignore.write_text(
                ".en[v].*\n!.en[v].example\n!.en[v].*.example\n"
            )

            clean_env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
            default_env = dict(
                clean_env,
                HOME=str(empty_home),
                XDG_CONFIG_HOME=str(empty_home / ".config"),
            )
            planted_env = dict(
                clean_env,
                HOME=str(planted_home),
                XDG_CONFIG_HOME=str(planted_home / ".config"),
                GIT_TEMPLATE_DIR=str(template_dir),
            )

            default_real = self._run_dotenv_case(REAL_GITIGNORE, default_env)
            planted_real = self._run_dotenv_case(REAL_GITIGNORE, planted_env)
            self.assertTrue(default_real.wasSuccessful(), default_real.failures + default_real.errors)
            self.assertTrue(planted_real.wasSuccessful(), planted_real.failures + planted_real.errors)

            default_equivalent = self._run_dotenv_case(equivalent_gitignore, default_env)
            planted_equivalent = self._run_dotenv_case(equivalent_gitignore, planted_env)
            self.assertTrue(
                default_equivalent.wasSuccessful(),
                default_equivalent.failures + default_equivalent.errors,
            )
            self.assertTrue(
                planted_equivalent.wasSuccessful(),
                planted_equivalent.failures + planted_equivalent.errors,
            )

            default_incomplete = self._run_dotenv_case(incomplete_gitignore, default_env)
            planted_incomplete = self._run_dotenv_case(incomplete_gitignore, planted_env)
            self.assertEqual(default_incomplete.errors, [])
            self.assertEqual(planted_incomplete.errors, [])
            self.assertEqual(len(default_incomplete.failures), 1)
            self.assertEqual(len(planted_incomplete.failures), 1)
            self.assertIn(".env", default_incomplete.failures[0][1])
            self.assertIn(".env", planted_incomplete.failures[0][1])


if __name__ == "__main__":
    unittest.main()
