#!/usr/bin/env python3
"""Self-test for the R26 fixer: each `super::super…` path becomes its `crate::…` path."""

from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


SCRIPTS = Path(__file__).resolve().parent

FILES = {
    "Cargo.toml": '[package]\nname = "demo"\nversion = "0.1.0"\n',
    "src/lib.rs": "mod a;\nmod braces;\n",
    "src/a/mod.rs": "mod b;\n#[path = \"../elsewhere/moved.rs\"]\nmod moved;\n",
    "src/a/b.rs": (
        "use super::super::top::Thing;\n\n"
        "pub(in super::super) fn f() -> super::super::top::Thing {\n"
        "    super::super::top::make()\n}\n\n"
        "mod inline {\n    pub fn g() { super::super::super::top::make(); }\n}\n\n"
        "// super::super::comment stays\n"
        "const S: &str = \"super::super::string stays\";\n"
    ),
    "src/elsewhere/moved.rs": "fn h() { super::super::x(); }\n",
    "src/braces/mod.rs": "mod groups;\n",
    "src/braces/groups.rs": (
        "use super::{x, super::super::y};\n"
        "use super::{super::super::y};\n"
        "use super::super::{x, super::super::y};\n"
        "use super::super::top::Thing;\n"
    ),
    "src/macros.rs": "macro_rules! m { () => { super::super::x() }; }\n",
}


def run(root, *args, cwd=None):
    return subprocess.run(
        [sys.executable, str(root / "scripts/rust-style/fix-super-super.py"), *args],
        cwd=cwd or root, capture_output=True, text=True,
    )


class FixSuperSuper(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.root = Path(self.directory.name)
        (self.root / "scripts/rust-style").mkdir(parents=True)
        for name in ("check-source-style.py", "fix-super-super.py"):
            shutil.copy(SCRIPTS / name, self.root / "scripts/rust-style" / name)
        shutil.copytree(
            SCRIPTS / "source_style",
            self.root / "scripts/rust-style/source_style",
            ignore=shutil.ignore_patterns("__pycache__"),
        )
        for name, text in FILES.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        subprocess.run(["git", "init", "-q"], cwd=self.root, check=True)
        subprocess.run(["git", "add", "-A"], cwd=self.root, check=True)

    def tearDown(self):
        self.directory.cleanup()

    def read(self, name):
        return (self.root / name).read_text()

    def test_rewrites_from_the_module_path_and_leaves_literals(self):
        done = run(self.root, "src/a", "src/elsewhere")
        self.assertEqual(done.returncode, 0, done.stderr)
        text = self.read("src/a/b.rs")
        self.assertIn("use crate::top::Thing;", text)
        self.assertIn("pub(in crate) fn f() -> crate::top::Thing {", text)
        self.assertIn("    crate::top::make()", text)
        # In `mod inline` three levels climb from crate::a::b::inline to the crate root.
        self.assertIn("crate::top::make(); }", text)
        self.assertIn("// super::super::comment stays", text)
        self.assertIn('"super::super::string stays"', text)
        # A #[path] module sits where its declaration puts it: crate::a::moved climbs to the root.
        self.assertEqual(self.read("src/elsewhere/moved.rs"), "fn h() { crate::x(); }\n")

    def test_is_idempotent(self):
        run(self.root, "src/a", "src/elsewhere")
        once = {name: self.read(name) for name in FILES}
        done = run(self.root, "src/a", "src/elsewhere")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual({name: self.read(name) for name in FILES}, once)

    def test_names_what_it_leaves(self):
        done = run(self.root)
        self.assertEqual(done.returncode, 1)
        self.assertIn("src/macros.rs:1: left unchanged: not reached from a crate root", done.stderr)
        self.assertEqual(self.read("src/macros.rs"), FILES["src/macros.rs"])

    def test_brace_groups_holding_super_stay_unchanged(self):
        done = run(self.root, "src/braces")
        self.assertEqual(done.returncode, 1, done.stderr)
        for row in (1, 2, 3):
            self.assertIn(
                f"src/braces/groups.rs:{row}: left unchanged: opens a brace group with `super`",
                done.stderr,
            )
        # The three groups keep every inner `super`; the walk resumes after each group, so the
        # plain path on the last line is still rewritten.
        self.assertEqual(
            self.read("src/braces/groups.rs"),
            "use super::{x, super::super::y};\n"
            "use super::{super::super::y};\n"
            "use super::super::{x, super::super::y};\n"
            "use crate::top::Thing;\n",
        )
        self.assertIn("rewrote 1 path(s) in 1 file(s); left 3", done.stdout)

    def test_only_named_files_change(self):
        run(self.root, "src/elsewhere")
        self.assertEqual(self.read("src/a/b.rs"), FILES["src/a/b.rs"])

    def test_dry_run_writes_nothing(self):
        done = run(self.root, "--dry-run", "src/a")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(self.read("src/a/b.rs"), FILES["src/a/b.rs"])

    def test_dot_selects_the_same_files_as_no_operand(self):
        everything = run(self.root, "--dry-run")
        dotted = run(self.root, "--dry-run", ".")
        self.assertEqual(
            (dotted.returncode, dotted.stdout, dotted.stderr),
            (everything.returncode, everything.stdout, everything.stderr),
        )
        self.assertIn("would rewrite 7 path(s) in 3 file(s); left 4", dotted.stdout)

    def test_absolute_operands_select_like_relative_ones(self):
        relative = run(self.root, "--dry-run", "src/a", "src/elsewhere")
        absolute = run(
            self.root, "--dry-run", str(self.root / "src/a"), str(self.root / "src/elsewhere"),
        )
        self.assertEqual(relative.returncode, 0, relative.stderr)
        self.assertEqual(
            (absolute.returncode, absolute.stdout, absolute.stderr),
            (relative.returncode, relative.stdout, relative.stderr),
        )

    def test_absolute_file_operand_resolves_its_module_path(self):
        done = run(self.root, str(self.root / "src/a/b.rs"))
        self.assertEqual(done.returncode, 0, done.stderr)
        text = self.read("src/a/b.rs")
        self.assertIn("use crate::top::Thing;", text)
        # The inline module climbs three levels to the crate root, as it does from a relative name.
        self.assertIn("crate::top::make(); }", text)
        self.assertEqual(self.read("src/elsewhere/moved.rs"), FILES["src/elsewhere/moved.rs"])

    def test_relative_operands_resolve_from_the_current_directory(self):
        done = run(self.root, "--dry-run", "b.rs", cwd=self.root / "src/a")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("would rewrite 5 path(s) in 1 file(s); left 0", done.stdout)

    def test_refuses_operands_it_cannot_select_before_rewriting(self):
        outside = run(self.root, "src/a", str(self.root.parent))
        self.assertEqual(outside.returncode, 2)
        self.assertIn("outside the repository", outside.stderr)
        self.assertEqual(self.read("src/a/b.rs"), FILES["src/a/b.rs"])
        manifest = run(self.root, "--dry-run", "Cargo.toml")
        self.assertEqual(manifest.returncode, 2)
        self.assertIn("not a Rust source or directory: Cargo.toml", manifest.stderr)


if __name__ == "__main__":
    unittest.main()
