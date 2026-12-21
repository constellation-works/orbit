#!/usr/bin/env python3
"""Self-test for the R21 fixer: impls move whole to follow their type, in the checker's order."""

from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


SCRIPTS = Path(__file__).resolve().parent

SOURCE = """\
//! Doc.

/// A ledger.
pub struct Ledger;

pub fn between() {}

/// Shown.
impl std::fmt::Display for Ledger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ledger")
    }
}

#[cfg(unix)]
impl Ledger {
    /// Opens it.
    pub fn open(&self) {}
}

impl From<Ledger> for String {
    fn from(_: Ledger) -> String {
        String::new()
    }
}

impl crate::Other for Ledger {}

mod inner {
    struct Entry;

    fn gap() {}

    impl Default for Entry {
        fn default() -> Self {
            Entry
        }
    }

    impl Entry {
        fn new() -> Self {
            Entry
        }
    }
}
"""

FIXED = """\
//! Doc.

/// A ledger.
pub struct Ledger;

#[cfg(unix)]
impl Ledger {
    /// Opens it.
    pub fn open(&self) {}
}

/// Shown.
impl std::fmt::Display for Ledger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ledger")
    }
}

impl From<Ledger> for String {
    fn from(_: Ledger) -> String {
        String::new()
    }
}

impl crate::Other for Ledger {}

pub fn between() {}

mod inner {
    struct Entry;

    impl Entry {
        fn new() -> Self {
            Entry
        }
    }

    impl Default for Entry {
        fn default() -> Self {
            Entry
        }
    }

    fn gap() {}
}
"""

MACRO = """\
struct Loud;

macro_rules! shout {
    () => {};
}

impl Loud {
    fn go(&self) {
        shout!();
    }
}
"""

MACRO_SHADOWED = """\
struct Loud;

macro_rules! shout {
    () => {};
}

impl Loud {
    fn go(&self) {
        shout!();
    }
}

macro_rules! shout {
    () => {};
}
"""

HOIST = """\
fn helper() {}

struct Late;

fn other() {}

impl Late {
    fn go(&self) {}
}
"""

HOISTED = """\
struct Late;

impl Late {
    fn go(&self) {}
}

fn helper() {}

fn other() {}
"""

VARIANTS = """\
#[cfg(unix)]
struct Watch;

#[cfg(unix)]
impl Watch {
    fn arm() {}
}

#[cfg(not(unix))]
struct Watch;

#[cfg(not(unix))]
impl Watch {
    fn arm() {}
}
"""

MULTI_OWNER_UNCHANGED = """\
trait Combine<L, R> {}

struct Left;

impl Combine<Left, Right> for String {}

struct Right;
"""

MULTI_OWNER_DETACHED = """\
trait Combine<L, R> {}

struct Left;

struct Right;

fn between() {}

impl Combine<Left, Right> for String {}
"""

MACRO_WITH_MOVABLE = """\
struct Loud;

macro_rules! shout {
    () => {};
}

impl Loud {
    fn a(&self) {
        shout!();
    }
}

impl Loud {
    fn b(&self) {}
}
"""

MACRO_WITH_MOVABLE_FIXED = """\
struct Loud;

impl Loud {
    fn b(&self) {}
}

macro_rules! shout {
    () => {};
}

impl Loud {
    fn a(&self) {
        shout!();
    }
}
"""


class FixImplOrder(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.root = Path(self.directory.name)
        (self.root / "scripts/rust-style").mkdir(parents=True)
        for name in ("check-source-style.py", "fix-impl-order.py"):
            shutil.copy(SCRIPTS / name, self.root / "scripts/rust-style" / name)
        shutil.copytree(
            SCRIPTS / "source_style",
            self.root / "scripts/rust-style/source_style",
            ignore=shutil.ignore_patterns("__pycache__"),
        )
        for name, text in {
            "src/moved.rs": SOURCE,
            "src/macro_use.rs": MACRO,
            "src/macro_shadowed.rs": MACRO_SHADOWED,
            "src/variants.rs": VARIANTS,
            "src/hoist.rs": HOIST,
        }.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        subprocess.run(["git", "init", "-q"], cwd=self.root, check=True)
        subprocess.run(["git", "add", "-A"], cwd=self.root, check=True)

    def tearDown(self):
        self.directory.cleanup()

    def run_fixer(self, *args, cwd=None):
        return subprocess.run(
            [sys.executable, str(self.root / "scripts/rust-style/fix-impl-order.py"), *args],
            cwd=cwd or self.root, capture_output=True, text=True,
        )

    def read(self, name):
        return (self.root / name).read_text()

    def test_impls_follow_their_type_in_order(self):
        result = self.run_fixer("src/moved.rs")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.read("src/moved.rs"), FIXED)

    def test_second_run_changes_nothing(self):
        self.run_fixer("src/moved.rs")
        result = self.run_fixer("src/moved.rs")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("rewrote 0 file(s)", result.stdout)
        self.assertEqual(self.read("src/moved.rs"), FIXED)

    def test_dry_run_rewrites_nothing(self):
        result = self.run_fixer("--dry-run", "src/moved.rs")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("would rewrite 1 file(s)", result.stdout)
        self.assertEqual(self.read("src/moved.rs"), SOURCE)

    def test_impl_using_a_macro_defined_above_it_stays_put(self):
        result = self.run_fixer("src/macro_use.rs")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("src/macro_use.rs:7: left in place", result.stderr)
        self.assertEqual(self.read("src/macro_use.rs"), MACRO)

    def test_impl_between_two_same_named_macros_stays_put(self):
        result = self.run_fixer("src/macro_shadowed.rs")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("src/macro_shadowed.rs:7: left in place", result.stderr)
        self.assertEqual(self.read("src/macro_shadowed.rs"), MACRO_SHADOWED)

    def test_a_type_group_goes_above_the_functions_before_it(self):
        result = self.run_fixer("src/hoist.rs")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.read("src/hoist.rs"), HOISTED)

    def test_cfg_variants_keep_their_impls(self):
        result = self.run_fixer("src/variants.rs")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.read("src/variants.rs"), VARIANTS)

    def test_operand_outside_the_repository_exits_2(self):
        result = self.run_fixer("/nonexistent/file.rs")
        self.assertEqual(result.returncode, 2)
        self.assertEqual(self.read("src/moved.rs"), SOURCE)

    def test_operand_outside_the_repository_exits_2_from_a_subdirectory(self):
        sub = self.root / "src/sub"
        sub.mkdir()
        result = self.run_fixer("../../../outside.rs", cwd=sub)
        self.assertEqual(result.returncode, 2)
        self.assertEqual(self.read("src/moved.rs"), SOURCE)

    def test_parent_operand_from_a_subdirectory_rewrites_the_named_file(self):
        sub = self.root / "src/sub"
        sub.mkdir()
        result = self.run_fixer("../moved.rs", cwd=sub)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.read("src/moved.rs"), FIXED)

    def test_subdirectory_operands_select_the_same_sources_as_absolute_paths(self):
        sub = self.root / "src/sub"
        sub.mkdir()
        (sub / "sample.rs").write_text(SOURCE)
        for operand, absolute in (
            ("../moved.rs", self.root / "src/moved.rs"),
            ("..", self.root / "src"),
            (".", sub),
        ):
            with self.subTest(operand=operand):
                relative = self.run_fixer("--dry-run", operand, cwd=sub)
                expected = self.run_fixer("--dry-run", str(absolute), cwd=sub)
                self.assertEqual(relative.returncode, expected.returncode, relative.stderr)
                self.assertEqual(relative.stdout, expected.stdout)
                self.assertEqual(relative.stderr, expected.stderr)
        result = self.run_fixer("--dry-run", "..", cwd=sub)
        self.assertIn("would rewrite 3 file(s); 2 impl(s) or file(s) left in place", result.stdout)

    def test_operand_never_rewrites_a_different_file_in_the_repository(self):
        sub = self.root / "src/sub"
        sub.mkdir()
        (self.root / "sample.rs").write_text(SOURCE)
        (sub / "sample.rs").write_text(SOURCE)
        result = self.run_fixer("sample.rs", cwd=sub)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((sub / "sample.rs").read_text(), FIXED)
        self.assertEqual((self.root / "sample.rs").read_text(), SOURCE)

    def test_unchanged_multi_owner_impl_reports_remaining_r21_finding(self):
        (self.root / "src/multi_owner.rs").write_text(MULTI_OWNER_UNCHANGED)
        for flags, verb in ((("--dry-run",), "would rewrite"), ((), "rewrote")):
            with self.subTest(flags=flags):
                result = self.run_fixer(*flags, "src/multi_owner.rs")
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("src/multi_owner.rs:5: left in place: R21:", result.stderr)
                self.assertIn("Right", result.stderr)
                self.assertIn(f"{verb} 0 file(s); 1 impl(s) or file(s) left in place", result.stdout)
                self.assertEqual(self.read("src/multi_owner.rs"), MULTI_OWNER_UNCHANGED)

    def test_rewritten_multi_owner_impl_refuses_write_and_reports_r21_finding(self):
        (self.root / "src/multi_owner_detached.rs").write_text(MULTI_OWNER_DETACHED)
        result = self.run_fixer("src/multi_owner_detached.rs")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("src/multi_owner_detached.rs: not fixed: an R21 finding remains after the rewrite", result.stderr)
        self.assertIn("Right", result.stderr)
        self.assertIn("rewrote 0 file(s); 1 impl(s) or file(s) left in place", result.stdout)
        self.assertEqual(self.read("src/multi_owner_detached.rs"), MULTI_OWNER_DETACHED)

    def test_unchanged_file_with_macro_pinned_and_remaining_r21_reports_both(self):
        mixed = MACRO + "\n" + MULTI_OWNER_UNCHANGED
        (self.root / "src/mixed.rs").write_text(mixed)
        result = self.run_fixer("src/mixed.rs")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("src/mixed.rs:7: left in place: uses a macro_rules! macro defined above it", result.stderr)
        self.assertIn("src/mixed.rs:17: left in place: R21:", result.stderr)
        self.assertIn("Right", result.stderr)
        self.assertIn("rewrote 0 file(s); 2 impl(s) or file(s) left in place", result.stdout)
        self.assertEqual(self.read("src/mixed.rs"), mixed)

    def test_macro_pinned_impl_allows_rewriting_unpinned_impl_in_same_file(self):
        (self.root / "src/macro_movable.rs").write_text(MACRO_WITH_MOVABLE)
        result = self.run_fixer("src/macro_movable.rs")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("src/macro_movable.rs:7: left in place: uses a macro_rules! macro defined above it", result.stderr)
        self.assertNotIn("R21:", result.stderr)
        self.assertIn("rewrote 1 file(s); 1 impl(s) or file(s) left in place", result.stdout)
        self.assertEqual(self.read("src/macro_movable.rs"), MACRO_WITH_MOVABLE_FIXED)


if __name__ == "__main__":
    unittest.main()
