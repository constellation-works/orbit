#!/usr/bin/env python3
"""Run the orbit filing skill's parent-declaration check as a filer would.

A column-zero text match once read a commented-out or redirected `mod` line as
live wiring, so a new child file was filed without its parent and left unwired.
"""

import re
import subprocess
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


def documented_check():
    """Return the published `git show ... | awk` command, unindented."""
    text = REFERENCE.read_text(encoding="utf-8")
    command = re.search(r"^   (git show <rev>:.*?)\n   ```$", text, re.MULTILINE | re.DOTALL)
    return re.sub(r"^   ", "", command[1], flags=re.MULTILINE)


def check(source, target, parent="src/lib.rs"):
    """Run the command with `source` standing in for the parent at the pinned revision."""
    command = documented_check()
    command = command.replace("git show <rev>:<parent-path>", "cat")
    command = command.replace("<parent-path>", parent).replace("<child-path>", target)
    return subprocess.run(["sh", "-c", command], input=source, text=True,
                          capture_output=True, timeout=30)


class ParentDeclarationCheck(unittest.TestCase):
    def assert_wired(self, expected, source, target):
        result = check(source, target)
        self.assertEqual((result.returncode, result.stderr), (0 if expected else 1, ""))

    def test_block_comment_is_not_a_declaration(self):
        self.assert_wired(False, BLOCK_COMMENT, "src/ledger.rs")

    def test_redirected_declaration_wires_only_its_own_path(self):
        self.assert_wired(False, REDIRECTED, "src/git_test_support.rs")
        self.assert_wired(True, REDIRECTED, "tests/support/git.rs")

    def test_live_direct_declaration_is_wired(self):
        self.assert_wired(True, LIVE, "src/ledger.rs")


if __name__ == "__main__":
    unittest.main()
