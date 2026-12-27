#!/usr/bin/env python3
"""Exercise the unit-test ratchet on synthetic crate trees."""

import json
import os
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
from guard_scratch import SCRATCH_ROOT


SCRIPTS = Path(__file__).resolve().parent
INVENTORY = SCRIPTS / "unit-test-inventory.py"


class UnitTestRatchetTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.baseline = self.root / "baseline.json"

    def write(self, relative, text):
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def run_inventory(self, *args):
        return subprocess.run(
            [sys.executable, str(INVENTORY), "--root", str(self.root), *args],
            capture_output=True, text=True, check=False,
        )

    def git(self, *args, check=True):
        environment = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        for name in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"):
            environment.pop(name, None)
        return subprocess.run(
            ["git", "-C", str(self.root), "-c", "user.name=Ratchet fixture",
             "-c", "user.email=ratchet@example.invalid", "-c", "commit.gpgsign=false",
             "-c", f"core.hooksPath={os.devnull}", "-c", "rerere.enabled=false", *args],
            env=environment, capture_output=True, text=True, check=check,
        )

    def test_write_baseline_failures_are_named_and_leave_existing_bytes(self):
        self.write("crates/alpha/src/lib.rs", "pub fn fixture() {}\n")
        directory = self.run_inventory("--write-baseline", str(self.root))
        self.assertEqual(directory.returncode, 2, directory.stderr)
        self.assertIn("cannot write baseline", directory.stderr)
        self.assertNotIn("Traceback", directory.stderr)
        self.baseline.write_text("old baseline\n")
        self.baseline.chmod(0o640)
        self.assertEqual(self.run_inventory("--write-baseline", str(self.baseline)).returncode, 0)
        self.assertEqual(self.baseline.stat().st_mode & 0o777, 0o640)
        self.baseline.write_text("old baseline\n")
        # Fail the atomic rename after the temporary file was fully written.
        code = ("import runpy,os,sys; "
                "os.replace=lambda *a: (_ for _ in ()).throw(OSError('injected rename failure')); "
                "sys.argv=[sys.argv[1], '--root', sys.argv[2], '--write-baseline', sys.argv[3]]; "
                "runpy.run_path(sys.argv[0],run_name='__main__')")
        result = subprocess.run([sys.executable, "-c", code, str(INVENTORY), str(self.root), str(self.baseline)],
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("injected rename failure", result.stderr)
        self.assertEqual(self.baseline.read_text(), "old baseline\n")
        self.assertEqual(list(self.root.glob(".baseline.json.*")), [])

    def test_baseline_replacement_syncs_the_temporary_file_before_rename(self):
        self.write("crates/alpha/src/lib.rs", "#[test]\nfn fixture() {}\n")
        self.baseline.write_text("old baseline\n", encoding="utf-8")
        events = self.root / "events.log"
        # Record each fsync (with the synced file's size) and each rename, in call order.
        code = textwrap.dedent("""\
            import os, runpy, stat, sys
            script, root, baseline, events = sys.argv[1:5]
            real_fsync, real_replace = os.fsync, os.replace
            def record(line):
                with open(events, "a", encoding="utf-8") as handle:
                    handle.write(line + "\\n")
            def fsync(fd):
                info = os.fstat(fd)
                record(f"fsync regular={stat.S_ISREG(info.st_mode)} size={info.st_size}")
                real_fsync(fd)
            def replace(source, destination, *args, **kwargs):
                record(f"replace {os.path.basename(os.fspath(source))}")
                return real_replace(source, destination, *args, **kwargs)
            os.fsync, os.replace = fsync, replace
            sys.argv = [script, "--root", root, "--write-baseline", baseline]
            runpy.run_path(script, run_name="__main__")
            """)
        result = subprocess.run(
            [sys.executable, "-c", code, str(INVENTORY), str(self.root), str(self.baseline), str(events)],
            capture_output=True, text=True, check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        published = self.baseline.read_bytes()
        lines = events.read_text(encoding="utf-8").splitlines()
        # The whole temporary file is synced before the rename, then the parent directory after it.
        self.assertEqual(len(lines), 3, lines)
        self.assertEqual(lines[0], f"fsync regular=True size={len(published)}")
        self.assertTrue(lines[1].startswith("replace .baseline.json."), lines)
        self.assertTrue(lines[2].startswith("fsync regular=False "), lines)
        self.assertEqual(json.loads(published)["crates"]["alpha"]["test_function_paths"], ["lib.rs::fixture"])

    def test_failed_temporary_sync_names_the_error_and_keeps_existing_baseline(self):
        self.write("crates/alpha/src/lib.rs", "#[test]\nfn fixture() {}\n")
        self.baseline.write_text("old baseline\n", encoding="utf-8")
        # Fail the first fsync, which is the temporary file's, before any rename can run.
        code = textwrap.dedent("""\
            import os, runpy, sys
            script, root, baseline = sys.argv[1:4]
            def fsync(fd):
                raise OSError("injected sync failure")
            def replace(*args, **kwargs):
                raise AssertionError("baseline replaced before its temporary file synced")
            os.fsync, os.replace = fsync, replace
            sys.argv = [script, "--root", root, "--write-baseline", baseline]
            runpy.run_path(script, run_name="__main__")
            """)
        result = subprocess.run(
            [sys.executable, "-c", code, str(INVENTORY), str(self.root), str(self.baseline)],
            capture_output=True, text=True, check=False,
        )
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("cannot write baseline", result.stderr)
        self.assertIn("injected sync failure", result.stderr)
        self.assertNotIn("Traceback", result.stderr)
        self.assertNotIn("baseline replaced", result.stderr)
        self.assertEqual(self.baseline.read_text(encoding="utf-8"), "old baseline\n")
        self.assertEqual(list(self.root.glob(".baseline.json.*")), [])

    def test_write_baseline_through_symlink_updates_referent(self):
        self.write("crates/alpha/src/lib.rs", "#[test]\nfn fixture() {}\n")
        referent = self.root / "physical.json"
        referent.write_text("old baseline\n", encoding="utf-8")
        link = self.root / "requested.json"
        link.symlink_to(referent.name)

        result = self.run_inventory("--write-baseline", str(link))

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(link.is_symlink())
        self.assertEqual(os.readlink(link), referent.name)
        self.assertEqual(json.loads(referent.read_text(encoding="utf-8")), {
            "schema_version": 2,
            "crates": {"alpha": {"test_function_paths": ["lib.rs::fixture"]}},
        })

    def test_write_baseline_through_symlink_refuses_non_regular_referent(self):
        self.write("crates/alpha/src/lib.rs", "#[test]\nfn fixture() {}\n")
        referent = self.root / "physical.fifo"
        os.mkfifo(referent)
        link = self.root / "requested.json"
        link.symlink_to(referent.name)

        result = self.run_inventory("--write-baseline", str(link))

        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("cannot write baseline", result.stderr)
        self.assertIn("is not a regular file", result.stderr)
        self.assertNotIn("Traceback", result.stderr)
        self.assertTrue(link.is_symlink())
        self.assertEqual(os.readlink(link), referent.name)
        self.assertTrue(referent.is_fifo())
        self.assertEqual(list(self.root.glob(".physical.fifo.*")), [])
        self.assertEqual(list(self.root.glob(".requested.json.*")), [])

        direct = self.run_inventory("--write-baseline", str(referent))

        self.assertEqual(direct.returncode, 2, direct.stderr)
        self.assertIn("is not a regular file", direct.stderr)
        self.assertTrue(referent.is_fifo())
        self.assertEqual(list(self.root.glob(".physical.fifo.*")), [])

    def test_counts_inline_and_sibling_tests_per_crate(self):
        self.write("crates/alpha/src/lib.rs", (
            "#[cfg(test)]\nmod tests;\n"
            "#[test]\nfn one() {}\n"
            "#[tokio::test(flavor = \"multi_thread\")]\nasync fn two() {}\n"
            "#[test_case]\nfn not_a_test_attribute() {}\n"
        ))
        self.write("crates/alpha/src/tests/mod.rs", "mod extra;\n")
        self.write("crates/alpha/src/tests/extra.rs", "#[test]\nfn three() {}\n#[test]\nfn four() {}\n")
        self.write("crates/beta/src/lib.rs", "pub fn no_tests() {}\n")

        result = self.run_inventory()

        self.assertEqual(result.returncode, 0, result.stderr)
        inventory = json.loads(result.stdout)
        self.assertEqual(inventory["crates"]["alpha"]["test_functions"], 4)
        self.assertEqual(inventory["crates"]["alpha"]["test_file_lines"], 5)
        self.assertEqual(inventory["crates"]["beta"]["test_functions"], 0)
        self.assertEqual(inventory["crates"]["alpha"]["test_function_paths"], [
            "lib.rs::one", "lib.rs::two", "tests/extra.rs::four", "tests/extra.rs::three",
        ])

    def test_check_rejects_unadmitted_tests_and_passes_once_recorded(self):
        self.write("crates/alpha/src/lib.rs", "#[test]\nfn one() {}\n")
        self.assertEqual(self.run_inventory("--write-baseline", str(self.baseline)).returncode, 0)
        self.assertEqual(self.run_inventory("--check", str(self.baseline)).returncode, 0)

        # A new test in a crate at its baseline is growth the ratchet must catch.
        self.write("crates/alpha/src/more.rs", "#[test]\nfn two() {}\n")
        grown = self.run_inventory("--check", str(self.baseline))
        self.assertEqual(grown.returncode, 1, "ratchet must fail for an unadmitted test")
        self.assertIn("more.rs::two", grown.stderr)

        # Raising the baseline in the same change makes the growth an explicit, reviewed diff.
        self.assertEqual(self.run_inventory("--write-baseline", str(self.baseline)).returncode, 0)
        self.assertEqual(self.run_inventory("--check", str(self.baseline)).returncode, 0)

    def test_const_and_duplicate_test_attributes_are_inventoried(self):
        self.write("crates/alpha/src/lib.rs", (
            "#[test]\nconst fn const_test() {}\n"
            "#[test]\n#[test]\nfn duplicated() {}\n"
            "#[test] #[test] fn same_line_duplicate() {}\n"
            "#[tokio::test]\npub unsafe fn qualified() {}\n"
        ))
        result = self.run_inventory()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["crates"]["alpha"]["test_function_paths"], [
            "lib.rs::const_test", "lib.rs::duplicated", "lib.rs::qualified",
            "lib.rs::same_line_duplicate",
        ])

    def test_separated_test_attribute_fails_with_first_location(self):
        self.write("crates/alpha/src/lib.rs", (
            "#[test]\nmake_test!();\n"
            "#[test]\nfn real() {}\n"
        ))
        result = self.run_inventory()
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("lib.rs:1: test attribute has no function name", result.stderr)
        self.assertNotIn("real", result.stdout)

    def test_extern_test_function_is_inventoried(self):
        self.write("crates/alpha/src/lib.rs", (
            "#[test]\nextern \"C\" fn ext_test() {}\n"
            "#[test]\nconst fn ok() {}\n"
        ))
        result = self.run_inventory()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["crates"]["alpha"]["test_function_paths"], [
            "lib.rs::ext_test", "lib.rs::ok",
        ])
        self.write("crates/alpha/src/lib.rs", (
            "#[test]\nfn ok() {}\n"
            "#[test]\nextern \"C\" fn ext_test() {}\n"
        ))
        swapped = self.run_inventory()
        self.assertEqual(swapped.returncode, 0, swapped.stderr)
        self.assertEqual(json.loads(swapped.stdout)["crates"]["alpha"]["test_function_paths"], [
            "lib.rs::ext_test", "lib.rs::ok",
        ])

    def test_raw_test_attribute_survives_print_check_and_baseline(self):
        self.write("crates/alpha/src/lib.rs", "#[r#test]\nfn real_test() {}\n")
        source = self.root / "crates/alpha/src/lib.rs"
        formatted = subprocess.run(["rustfmt", str(source)], capture_output=True, text=True)
        self.assertEqual(formatted.returncode, 0, formatted.stderr)
        printed = self.run_inventory()
        self.assertEqual(printed.returncode, 0, printed.stderr)
        self.assertEqual(json.loads(printed.stdout)["crates"]["alpha"]["test_functions"], 1)
        expected = {"test_function_paths": ["lib.rs::real_test"]}
        self.assertEqual(json.loads(printed.stdout)["crates"]["alpha"]["test_function_paths"],
                         expected["test_function_paths"])
        self.baseline.write_text(json.dumps({"schema_version": 2, "crates": {"alpha": {
            "test_function_paths": [],
        }}}))
        refused = self.run_inventory("--check", str(self.baseline))
        self.assertEqual(refused.returncode, 1, refused.stderr)
        self.assertIn("lib.rs::real_test", refused.stderr)
        written = self.run_inventory("--write-baseline", str(self.baseline))
        self.assertEqual(written.returncode, 0, written.stderr)
        self.assertEqual(json.loads(self.baseline.read_text())["crates"]["alpha"], expected)
        self.assertEqual(self.run_inventory("--check", str(self.baseline)).returncode, 0)

    def test_absolute_test_attribute_matches_relative_identity(self):
        # Leading `::` paths are valid in rustc and must match the equivalent
        # relative spelling across print, --check, and --write-baseline.
        self.write("crates/alpha/src/lib.rs", "#[::core::prelude::v1::test]\nfn absolute_path() {}\n")
        printed_abs = self.run_inventory()
        self.assertEqual(printed_abs.returncode, 0, printed_abs.stderr)
        abs_paths = json.loads(printed_abs.stdout)["crates"]["alpha"]["test_function_paths"]
        self.assertEqual(abs_paths, ["lib.rs::absolute_path"])

        self.write("crates/alpha/src/lib.rs", "#[core::prelude::v1::test]\nfn absolute_path() {}\n")
        printed_rel = self.run_inventory()
        self.assertEqual(printed_rel.returncode, 0, printed_rel.stderr)
        self.assertEqual(json.loads(printed_rel.stdout)["crates"]["alpha"]["test_function_paths"], abs_paths)

        source = (
            "#[::core::prelude::v1::test]\nfn absolute_path() {}\n"
            "#[cfg(test)] #[::core::prelude::v1::test] fn same_line_abs() {}\n"
            "#[::core::prelude::v1::r#test]\nfn raw_abs() {}\n"
            "#[::tokio::test(flavor = \"multi_thread\")]\nasync fn flavored_abs() {}\n"
        )
        expected = [
            "lib.rs::absolute_path",
            "lib.rs::flavored_abs",
            "lib.rs::raw_abs",
            "lib.rs::same_line_abs",
        ]
        self.write("crates/alpha/src/lib.rs", source)
        empty = {"schema_version": 2, "crates": {"alpha": {"test_function_paths": []}}}
        self.baseline.write_text(json.dumps(empty), encoding="utf-8")
        refused = self.run_inventory("--check", str(self.baseline))
        self.assertEqual(refused.returncode, 1, refused.stderr)
        for identity in expected:
            self.assertIn(identity, refused.stderr)
        written = self.run_inventory("--write-baseline", str(self.baseline))
        self.assertEqual(written.returncode, 0, written.stderr)
        self.assertEqual(json.loads(self.baseline.read_text())["crates"]["alpha"]["test_function_paths"], expected)
        self.assertEqual(self.run_inventory("--check", str(self.baseline)).returncode, 0)

        # Masked occurrences inside literals or nested comments still do not consume admissions.
        masked_source = (
            'pub const FIXTURE: &str = r#"#[::core::prelude::v1::test]\nfn fake() {}"#;\n'
            "/* outer /* inner */ #[::core::prelude::v1::test]\nfn commented() {} */\n"
        )
        self.write("crates/alpha/src/lib.rs", masked_source)
        self.baseline.write_text(json.dumps(empty), encoding="utf-8")
        self.assertEqual(self.run_inventory("--check", str(self.baseline)).returncode, 0)

    def test_fixture_literals_and_comments_do_not_consume_admissions(self):
        phantom = "\n#[test]\nfn fixture_only() {}\n"
        fixtures = [
            f'pub const FIXTURE: &str = r#"{phantom}"#;\n',
            f'pub const FIXTURE: &str = r###"quote: "## {phantom}"###;\n',
            f'pub const FIXTURE: &str = r"{phantom}";\n',
            f'pub const FIXTURE: &[u8] = br#"{phantom}"#;\n',
            f'pub const FIXTURE: &CStr = cr#"{phantom}"#;\n',
            r'pub const FIXTURE: &str = "escaped: \" ' + phantom + '";\n',
            f'pub const FIXTURE: &[u8] = b"{phantom}";\n',
            f'pub const FIXTURE: &CStr = c"{phantom}";\n',
            f'/* outer /* nested */ {phantom} */\n',
            f'/* // neither a line comment nor a string: r#" {phantom} */\n',
            '// /* a block comment does not start here\n'
            '// #[test]\n// fn fixture_only() {}\n',
            '// A character quote must not start a multiline string.\n'
            'const QUOTE: char = \'"\';\n'
            "fn borrow<'a>(value: &'a str) -> &'a str { value }\n",
        ]
        for fixture in fixtures:
            with self.subTest(fixture=fixture):
                self.write("crates/alpha/src/lib.rs", fixture)
                empty = {"test_function_paths": []}
                self.baseline.write_text(json.dumps({"schema_version": 2, "crates": {"alpha": empty}}))
                printed = self.run_inventory()
                self.assertEqual(printed.returncode, 0, printed.stderr)
                self.assertEqual(json.loads(printed.stdout)["crates"]["alpha"]["test_function_paths"], [])
                checked = self.run_inventory("--check", str(self.baseline))
                self.assertEqual(checked.returncode, 0, checked.stderr)
                written = self.run_inventory("--write-baseline", str(self.baseline))
                self.assertEqual(written.returncode, 0, written.stderr)
                self.assertEqual(json.loads(self.baseline.read_text())["crates"]["alpha"], empty)

                self.write("crates/alpha/src/lib.rs", fixture + '#[test] #[ignore = "a ] quote"] fn actual() {}\n')
                self.assertEqual(self.run_inventory("--check", str(self.baseline)).returncode, 1)
                self.assertEqual(self.run_inventory("--write-baseline", str(self.baseline)).returncode, 0)
                self.assertEqual(json.loads(self.baseline.read_text())["crates"]["alpha"], {
                    "test_function_paths": ["lib.rs::actual"],
                })

    def test_names_functions_after_stacked_attributes_and_comments(self):
        self.write("crates/alpha/src/lib.rs", (
            "#[test]\n#[ignore = \"child fixture\"]\n#[cfg(unix)]\n"
            "/// A fixture with several intervening attributes.\n"
            "// Another comment.\n#[allow(\n    dead_code\n)]\n"
            "pub(super) fn one() {}\n"
            "#[tokio::test]\n#[cfg(unix)]\npub async fn two() {}\n"
            "#[test] #[ignore] fn r#type() { let _ = [1]; }\n"
        ))
        result = self.run_inventory()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["crates"]["alpha"]["test_function_paths"], [
            "lib.rs::one", "lib.rs::r#type", "lib.rs::two",
        ])

    def test_unicode_test_identity_precedes_unannotated_function(self):
        for name in ("café", "e\u0301"):
            for suffix in ("", "fn unrelated() {}\n"):
                self.write("crates/alpha/src/lib.rs", f"#[test]\nfn {name}() {{}}\n" + suffix)
                result = self.run_inventory()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout)["crates"]["alpha"]["test_function_paths"],
                                 [f"lib.rs::{name}"])

    def test_same_line_attributes_before_test_fail_an_empty_baseline(self):
        # A test attribute later on the line is still a unit test. An empty
        # schema-v2 baseline must refuse it; literals and comments must not.
        source = (
            "#[cfg(test)]\nfn not_counted() {}\n"
            "#[cfg(test)] #[test] fn cfg_hidden() {}\n"
            "#[allow(dead_code)] #[test] fn allow_hidden() {}\n"
            "#[cfg(test)] #[tokio::test] async fn namespaced_hidden() {}\n"
            "#[cfg(test)] #[tokio::test(flavor = \"multi_thread\")] async fn flavored() {}\n"
            "#[cfg(test)] #[r#test] fn raw_hidden() {}\n"
            "#[allow(dead_code)] #[r#tokio::r#test] fn raw_path_hidden() {}\n"
            "#[allow(dead_code)] #[test]\nfn split_hidden() {}\n"
            "#[test]\nfn ordinary() {}\n"
        )
        expected = [
            "lib.rs::allow_hidden",
            "lib.rs::cfg_hidden",
            "lib.rs::flavored",
            "lib.rs::namespaced_hidden",
            "lib.rs::ordinary",
            "lib.rs::raw_hidden",
            "lib.rs::raw_path_hidden",
            "lib.rs::split_hidden",
        ]
        self.write("crates/alpha/src/lib.rs", source)
        printed = self.run_inventory()
        self.assertEqual(printed.returncode, 0, printed.stderr)
        self.assertEqual(json.loads(printed.stdout)["crates"]["alpha"]["test_function_paths"], expected)
        empty = {"schema_version": 2, "crates": {"alpha": {"test_function_paths": []}}}
        self.baseline.write_text(json.dumps(empty), encoding="utf-8")
        refused = self.run_inventory("--check", str(self.baseline))
        self.assertEqual(refused.returncode, 1, refused.stderr)
        for identity in expected:
            self.assertIn(identity, refused.stderr)
        self.assertNotIn("not_counted", refused.stderr)
        written = self.run_inventory("--write-baseline", str(self.baseline))
        self.assertEqual(written.returncode, 0, written.stderr)
        self.assertEqual(json.loads(self.baseline.read_text())["crates"]["alpha"]["test_function_paths"], expected)
        self.assertEqual(self.run_inventory("--check", str(self.baseline)).returncode, 0)
        again = self.run_inventory("--write-baseline", str(self.baseline))
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertEqual(json.loads(self.baseline.read_text())["crates"]["alpha"]["test_function_paths"], expected)

        hidden = "#[cfg(test)] #[test] fn cfg_hidden() {}\n"
        self.write("crates/alpha/src/lib.rs", f'pub const FIXTURE: &str = r#"{hidden}"#;\n')
        self.baseline.write_text(json.dumps(empty), encoding="utf-8")
        masked = self.run_inventory("--check", str(self.baseline))
        self.assertEqual(masked.returncode, 0, masked.stderr)
        self.write("crates/alpha/src/lib.rs", "// #[allow(dead_code)] #[test] fn allow_hidden() {}\n")
        commented = self.run_inventory("--check", str(self.baseline))
        self.assertEqual(commented.returncode, 0, commented.stderr)

    def test_removal_passes_but_replacement_cannot_reuse_an_admission(self):
        self.write("crates/alpha/src/lib.rs", "#[test]\nfn one() {}\n#[test]\nfn two() {}\n")
        self.assertEqual(self.run_inventory("--write-baseline", str(self.baseline)).returncode, 0)
        self.write("crates/alpha/src/lib.rs", "#[test]\nfn one() {}\n")
        self.assertEqual(self.run_inventory("--check", str(self.baseline)).returncode, 0)

        # The old count gate would let this replacement use the retired test's slot.
        self.write("crates/alpha/src/lib.rs", "#[test]\nfn one() {}\n#[test]\nfn three() {}\n")
        replaced = self.run_inventory("--check", str(self.baseline))
        self.assertEqual(replaced.returncode, 1)
        self.assertIn("lib.rs::three", replaced.stderr)

        self.write("crates/alpha/src/lib.rs", "#[test]\nfn one() {}\n")
        self.assertEqual(self.run_inventory("--write-baseline", str(self.baseline)).returncode, 0)
        self.assertEqual(json.loads(self.baseline.read_text())["crates"]["alpha"], {
            "test_function_paths": ["lib.rs::one"],
        })

    def test_repeated_inline_names_consume_separate_admissions(self):
        first = "mod a {\n#[test]\nfn same() {}\n}\n"
        self.write("crates/alpha/src/lib.rs", first)
        self.assertEqual(self.run_inventory("--write-baseline", str(self.baseline)).returncode, 0)
        self.write("crates/alpha/src/lib.rs", first + "mod b {\n#[test]\nfn same() {}\n}\n")
        self.assertEqual(self.run_inventory("--check", str(self.baseline)).returncode, 1,
                         "a set comparison would lose the second inline test with the same name")
        self.assertEqual(self.run_inventory("--write-baseline", str(self.baseline)).returncode, 0)
        self.assertEqual(json.loads(self.baseline.read_text())["crates"]["alpha"]["test_function_paths"],
                         ["lib.rs::same", "lib.rs::same"])
        self.assertEqual(self.run_inventory("--check", str(self.baseline)).returncode, 0)

    def test_rejects_legacy_or_malformed_baselines(self):
        self.write("crates/alpha/src/lib.rs", "#[test]\nfn one() {}\n")
        for baseline in (
            {"schema_version": 1, "crates": {"alpha": {"test_functions": 1}}},
            {"schema_version": 2, "crates": {"alpha": {"test_function_paths": 1}}},
            {"schema_version": 2, "crates": {"alpha": {"test_function_paths": [None]}}},
        ):
            with self.subTest(baseline=baseline):
                self.baseline.write_text(json.dumps(baseline), encoding="utf-8")
                self.assertEqual(self.run_inventory("--check", str(self.baseline)).returncode, 2)

    def test_unnameable_test_attribute_fails_instead_of_disappearing(self):
        self.write("crates/alpha/src/lib.rs", "#[test]\nmake_test!();\n")
        self.assertEqual(self.run_inventory("--write-baseline", str(self.baseline)).returncode, 2)
        self.assertFalse(self.baseline.exists())

    def test_independent_admissions_merge_completely_or_conflict(self):
        # The concurrent count bumps in the 2026-10-09 incident must never merge
        # cleanly into a stale baseline (ORB-15108). Exercise real Git merging.
        self.write("crates/alpha/src/lib.rs", "#[test]\nfn original() {}\n")
        self.assertEqual(self.run_inventory("--write-baseline", str(self.baseline)).returncode, 0)
        self.git("init", "--initial-branch=base")
        self.git("add", ".")
        self.git("commit", "-m", "Base admission")

        self.git("checkout", "-b", "first")
        self.write("crates/alpha/src/first.rs", "#[test]\nfn first() {}\n")
        self.assertEqual(self.run_inventory("--write-baseline", str(self.baseline)).returncode, 0)
        first_baseline = self.baseline.read_text(encoding="utf-8")
        self.git("add", ".")
        self.git("commit", "-m", "First independent admission")

        self.git("checkout", "-b", "second", "base")
        self.write("crates/alpha/src/second.rs", "#[test]\nfn second() {}\n")
        self.assertEqual(self.run_inventory("--write-baseline", str(self.baseline)).returncode, 0)
        self.git("add", ".")
        self.git("commit", "-m", "Second independent admission")

        merged = self.git("merge", "--no-edit", "first", check=False)
        expected = ["first.rs::first", "lib.rs::original", "second.rs::second"]
        if merged.returncode == 0:
            checked = self.run_inventory("--check", str(self.baseline))
            self.assertEqual(checked.returncode, 0, checked.stderr)
            self.assertEqual(json.loads(self.baseline.read_text())["crates"]["alpha"]["test_function_paths"],
                             expected, "a clean merge must retain both independent admissions")
        else:
            self.assertEqual(merged.returncode, 1, merged.stdout + merged.stderr)
            self.assertEqual(self.git("diff", "--name-only", "--diff-filter=U").stdout.splitlines(),
                             ["baseline.json"], "concurrent admissions must conflict in their baseline")
            self.assertEqual(self.run_inventory("--check", str(self.baseline)).returncode, 2)

        # Both source additions survived the merge. Recreate the old silent-loss
        # outcome explicitly and prove that a stale admission now fails.
        self.baseline.write_text(first_baseline, encoding="utf-8")
        stale = self.run_inventory("--check", str(self.baseline))
        self.assertEqual(stale.returncode, 1, "a merged tree cannot spend one admission twice")
        self.assertIn("second.rs::second", stale.stderr)
        self.assertEqual(self.run_inventory("--write-baseline", str(self.baseline)).returncode, 0)
        self.assertEqual(json.loads(self.baseline.read_text())["crates"]["alpha"]["test_function_paths"], expected)
        self.assertEqual(self.run_inventory("--check", str(self.baseline)).returncode, 0)

    def test_crate_missing_from_baseline_has_zero_allowance(self):
        self.write("crates/alpha/src/lib.rs", "#[test]\nfn one() {}\n")
        self.write("crates/gamma/src/lib.rs", "pub fn no_tests() {}\n")
        self.assertEqual(self.run_inventory("--write-baseline", str(self.baseline)).returncode, 0)

        self.write("crates/new_crate/src/lib.rs", "#[test]\nfn fresh() {}\n")
        result = self.run_inventory("--check", str(self.baseline))

        self.assertEqual(result.returncode, 1, "a new crate with tests must not slip past the ratchet")
        self.assertIn("new_crate", result.stderr)


if __name__ == "__main__":
    unittest.main()
