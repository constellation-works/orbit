#!/usr/bin/env python3
"""Run the orbit filing skill's parent-declaration check as a filer would.

A column-zero text match once read a commented-out or redirected `mod` line as
live wiring, so a new child file was filed without its parent and left unwired.
Expected paths here are the files rustc loads for the same source. A failed Git
lookup once exited like an unwired parent, so the command runs against a real
repository.
"""

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
REFERENCE = ROOT / "crates/orbit-core/assets/skills/orbit/references/task-authoring-new-files-rust.md"

BLOCK_COMMENT = """\
/*
mod ledger;
*/
pub fn label() {}
"""
REDIRECTED = """\
#[cfg(test)]
#[path = "../tests/support/git.rs"]
mod git_test_support;
"""
LIVE = """\
pub(crate) mod ledger;
"""

WIRED, UNWIRED, FAILED, UNRESOLVED, ABSENT = 0, 1, 2, 3, 4

# No host configuration, and no repository inherited from a calling Git hook.
GIT_ENV = {name: value for name, value in os.environ.items() if not name.startswith("GIT_")}
GIT_ENV.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")


def child(*attributes):
    """Return a `mod child;` declaration under `attributes`."""
    return "".join(f"{line}\n" for line in (*attributes, "mod child;"))


def documented_check():
    """Return the published parent-declaration command, unindented."""
    text = REFERENCE.read_text(encoding="utf-8")
    command = re.search(r"^   (\(\n     entry=.*?\n   \))\n   ```$", text, re.MULTILINE | re.DOTALL)
    return re.sub(r"^   ", "", command[1], flags=re.MULTILINE)


def git(repo, *args):
    """Run Git in the fixture repository and return its trimmed output."""
    return subprocess.run(["git", *args], cwd=repo, env=GIT_ENV, check=True, text=True,
                          capture_output=True, timeout=30).stdout.strip()


def commit_tree(repo, parent, source):
    """Stage `source` at `parent` and return the tree to use as the pinned revision."""
    path = repo / parent
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(source, encoding="utf-8")
    git(repo, "add", "--", parent)
    return git(repo, "write-tree")


def run_check(cwd, rev, target, parent="src/lib.rs", root=False):
    """Run the published command as written, with its placeholders filled in."""
    command = documented_check().replace("<rev>", rev)
    command = command.replace("<parent-path>", parent).replace("<child-path>", target)
    if root:
        command = command.replace("-v root=0", "-v root=1")
    return subprocess.run(["sh", "-c", command], cwd=cwd, env=GIT_ENV, text=True,
                          capture_output=True, timeout=30)


def fixture_repository(test):
    """Create an empty repository that is removed after `test`, a case or a class."""
    scratch = tempfile.TemporaryDirectory()
    cleanup = test.addClassCleanup if isinstance(test, type) else test.addCleanup
    cleanup(scratch.cleanup)
    repo = Path(scratch.name)
    git(repo, "init", "--quiet")
    return repo


class ParentDeclarationCheck(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.repo = fixture_repository(cls)

    def assert_status(self, expected, source, target, parent="src/lib.rs", **options):
        rev = commit_tree(self.repo, parent, source)
        result = run_check(self.repo, rev, target, parent=parent, **options)
        with self.subTest(source=source, target=target, parent=parent, **options):
            self.assertEqual((result.returncode, result.stderr), (expected, ""))
            self.assertEqual(result.stdout.startswith("unresolved: "), expected == UNRESOLVED)

    def assert_wired(self, expected, source, target):
        self.assert_status(WIRED if expected else UNWIRED, source, target)

    def assert_selects(self, source, selected, others, **options):
        """Only `selected` is the file the declaration loads."""
        self.assert_status(WIRED, source, selected, **options)
        for other in others:
            self.assert_status(UNWIRED, source, other, **options)

    def test_block_comment_is_not_a_declaration(self):
        self.assert_wired(False, BLOCK_COMMENT, "src/ledger.rs")

    def test_redirected_declaration_wires_only_its_own_path(self):
        self.assert_wired(False, REDIRECTED, "src/git_test_support.rs")
        self.assert_wired(True, REDIRECTED, "tests/support/git.rs")

    def test_live_direct_declaration_is_wired(self):
        self.assert_wired(True, LIVE, "src/ledger.rs")

    def test_inactive_cfg_attr_path_is_ignored(self):
        for predicate in ("any()", "false", "not(all())", "all(unix, any())"):
            source = child(f'#[cfg_attr({predicate}, path = "alternate.rs")]')
            self.assert_selects(source, "src/child.rs", ["src/alternate.rs"])

    def test_active_cfg_attr_path_replaces_the_default(self):
        for attribute in (
            '#[cfg_attr(all(), path = "alternate.rs")]',
            '#[cfg_attr(any(unix, not(any())), allow(dead_code), path = "alternate.rs")]',
            '#[cfg_attr(all(), cfg_attr(true, path = "alternate.rs"))]',
            '#[cfg_attr(\n    all(),\n    doc = "a ] bracket",\n    path = "alternate.rs"\n)]',
        ):
            self.assert_selects(child(attribute), "src/alternate.rs", ["src/child.rs"])

    def test_configuration_dependent_path_is_unresolved(self):
        source = child('#[cfg_attr(unix, path = "unix.rs")]', '#[cfg_attr(windows, path = "windows.rs")]')
        for target in ("src/unix.rs", "src/windows.rs", "src/child.rs"):
            self.assert_status(UNRESOLVED, source, target)
        self.assert_status(UNWIRED, source, "src/other.rs")

    def test_unreadable_path_is_unresolved(self):
        source = child(r'#[path = "alt\u{65}rnate.rs"]')
        self.assert_status(UNRESOLVED, source, "src/alternate.rs")

    def test_cfg_removes_a_declaration_only_when_always_false(self):
        self.assert_status(UNWIRED, child("#[cfg(any())]"), "src/child.rs")
        self.assert_status(WIRED, child("#[cfg(unix)]"), "src/child.rs")

    def test_path_text_inside_a_doc_string_is_not_a_path(self):
        for attribute in (
            '#[doc = r#"path = "alternate.rs""#]',
            '#[doc = "x, path = \\"alternate.rs\\""]',
            '#[doc = r#"\n#[path = "alternate.rs"]\n"#]',
        ):
            self.assert_selects(child(attribute), "src/child.rs", ["src/alternate.rs"])

    def test_raw_path_literal_is_read(self):
        for literal in ('r"alternate.rs"', 'r#"alternate.rs"#'):
            self.assert_selects(child(f"#[path = {literal}]"), "src/alternate.rs", ["src/child.rs"])

    def test_nested_main_is_an_ordinary_module(self):
        self.assert_selects(child(), "src/outer/main/child.rs", ["src/outer/child.rs"], parent="src/outer/main.rs")

    def test_children_live_beside_a_crate_root(self):
        for parent in ("src/main.rs", "src/bin/tool/main.rs", "tests/suite/main.rs", "src/outer/mod.rs"):
            folder = parent.rpartition("/")[0]
            self.assert_selects(child(), f"{folder}/child.rs", [f"{parent[:-3]}/child.rs"], parent=parent)
        self.assert_selects(child(), "src/outer/child.rs", ["src/outer/main/child.rs"],
                            parent="src/outer/main.rs", root=True)


class ParentLookup(unittest.TestCase):
    def setUp(self):
        self.repo = fixture_repository(self)
        self.rev = commit_tree(self.repo, "src/lib.rs", LIVE)

    def assert_failed(self, rev):
        result = run_check(self.repo, rev, "src/ledger.rs")
        self.assertEqual((result.returncode, result.stdout), (FAILED, ""))
        self.assertIn("fatal:", result.stderr)

    def test_a_readable_tree_is_classified_from_any_directory(self):
        for cwd in (self.repo, self.repo / "src"):
            for expected, target, parent in (
                (WIRED, "src/ledger.rs", "src/lib.rs"),
                (UNWIRED, "src/other.rs", "src/lib.rs"),
                (ABSENT, "src/outer/child.rs", "src/outer/mod.rs"),
            ):
                with self.subTest(cwd=cwd, parent=parent, target=target):
                    result = run_check(cwd, self.rev, target, parent=parent)
                    self.assertEqual((result.returncode, result.stdout, result.stderr), (expected, "", ""))

    def test_parent_absent_at_an_older_pin_is_present_at_a_newer_one(self):
        # A predecessor's change shows only at a pin that contains it, never at an older one.
        older = self.rev
        newer = commit_tree(self.repo, "src/outer/mod.rs", "// Created by the predecessor.\n")
        for rev, expected in ((older, ABSENT), (newer, UNWIRED)):
            with self.subTest(rev=rev):
                result = run_check(self.repo, rev, "src/outer/child.rs", parent="src/outer/mod.rs")
                self.assertEqual((result.returncode, result.stdout, result.stderr), (expected, "", ""))

    def test_invalid_revision_is_a_failed_check(self):
        self.assert_failed("no-such-revision")

    def test_unreadable_parent_is_a_failed_check(self):
        blob = git(self.repo, "rev-parse", f"{self.rev}:src/lib.rs")
        (self.repo / ".git/objects" / blob[:2] / blob[2:]).unlink()
        self.assert_failed(self.rev)


if __name__ == "__main__":
    unittest.main()
