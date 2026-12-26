#!/usr/bin/env python3
"""Regression tests for scripts/architecture/report-runtime-layers.py --narrowable.

Each case is one function or struct in a fixture crate, so the expected flag and the
rule it follows are both visible here: a node is narrowable only when it declares a
higher layer than it reaches, through a plain `&` runtime parameter or field.
"""

import json
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
from guard_scratch import SCRATCH_ROOT

SCRIPTS = Path(__file__).resolve().parent
REPORT = SCRIPTS / "report-runtime-layers.py"

FIXTURE = textwrap.dedent("""\
    pub fn base_only(rt: &Host) -> u32 {
        rt.base().count()
    }

    pub fn stored_only(rt: &OrbitRuntime) -> u32 {
        rt.stored().count()
    }

    pub fn host_reach(rt: &Host) -> u32 {
        rt.host().count()
    }

    pub fn by_value(rt: OrbitRuntime) -> u32 {
        rt.stored().count()
    }

    pub fn mut_ref(rt: &mut Host) -> u32 {
        rt.base().count()
    }

    impl RuntimeKernel {
        pub fn base_via_self(&self) -> u32 {
            self.base().count()
        }
    }

    pub struct BorrowedStored<'a> {
        rt: &'a Stored,
    }

    impl<'a> BorrowedStored<'a> {
        pub fn base_name(&self) -> u32 {
            self.rt.base().count()
        }
    }

    pub struct StoredAtStored<'a> {
        rt: &'a Stored,
    }

    impl<'a> StoredAtStored<'a> {
        pub fn stored_name(&self) -> u32 {
            self.rt.stored().count()
        }
    }

    pub struct OwnedHost {
        rt: Host,
    }

    impl OwnedHost {
        pub fn base_name(&self) -> u32 {
            self.rt.base().count()
        }
    }
    """)

EXPECTED_FUNCTIONS = {
    "base_only": True,                       # plain &Host, reaches Base
    "stored_only": True,                     # plain &OrbitRuntime, reaches Stored
    "host_reach": False,                     # reaches the layer it declares
    "by_value": False,                       # runtime taken by value
    "mut_ref": False,                        # runtime taken as &mut
    "RuntimeKernel::base_via_self": False,   # &self method on the runtime
}
EXPECTED_STRUCTS = {
    "BorrowedStored": True,   # plain &'a Stored field, reaches Base
    "StoredAtStored": False,  # reaches the layer it declares
    "OwnedHost": False,       # owns the runtime field by value
}

# A trait method whose default body is the only runtime-taking member of its
# trait group: no overriding implementation takes the runtime, so the group
# contributes no callee edges and the method must keep the layer its own body
# reaches (Stored, through `rt.stored()`), not crash the scan.
SINGLE_IMPL_FIXTURE = textwrap.dedent("""\
    pub trait SingleImpl {
        fn single_impl_check(&self, rt: &OrbitRuntime) -> u32 {
            rt.stored().count()
        }
    }
    """)


def listed(stdout):
    """Map each `# heading` of the text report to the labels listed under it."""
    result = {}
    heading = None
    for line in stdout.splitlines():
        if line.startswith("# "):
            heading = line[2:]
            result[heading] = []
        elif not line.strip():
            heading = None
        elif heading is not None:
            result[heading].append(line.split()[1])
    return result


class NarrowableFilterTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="runtime-layers-", dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        source = self.root / "crates/orbit-runtime/src/cases.rs"
        source.parent.mkdir(parents=True, exist_ok=True)
        source.write_text(FIXTURE, encoding="utf-8")

    def run_at_root(self, root, *args):
        return subprocess.run(
            [sys.executable, str(REPORT), "--root", str(root), *args],
            capture_output=True,
            text=True,
            check=False,
        )

    def run_report(self, *args):
        result = self.run_at_root(self.root, *args)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("Traceback", result.stderr)
        return result.stdout

    def test_flag_is_set_only_for_nodes_declared_above_their_reach(self):
        report = json.loads(self.run_report("--json"))
        functions = {record["name"]: record["narrowable"] for record in report["functions"]}
        structs = {record["name"]: record["narrowable"] for record in report["structs"]}
        self.assertEqual(functions, EXPECTED_FUNCTIONS)
        self.assertEqual(structs, EXPECTED_STRUCTS)

    def test_narrowable_lists_functions_and_structs_in_json(self):
        report = json.loads(self.run_report("--narrowable", "--json"))
        self.assertEqual({record["name"] for record in report["functions"]},
                         {"base_only", "stored_only"})
        self.assertEqual({record["name"] for record in report["structs"]}, {"BorrowedStored"})

    def test_narrowable_text_report_lists_structs_under_their_own_heading(self):
        self.assertEqual(
            listed(self.run_report("--narrowable")),
            {"functions": ["base_only", "stored_only"], "structs": ["BorrowedStored"]},
        )

    def test_default_text_report_lists_every_node(self):
        listed_all = listed(self.run_report())
        self.assertEqual(set(listed_all["functions"]), set(EXPECTED_FUNCTIONS))
        self.assertEqual(set(listed_all["structs"]), set(EXPECTED_STRUCTS))

    def test_single_runtime_taking_trait_implementation_reports_its_own_reach(self):
        source = self.root / "crates/orbit-runtime/src/single_impl.rs"
        source.write_text(SINGLE_IMPL_FIXTURE, encoding="utf-8")
        report = json.loads(self.run_report("--json"))
        matches = [record for record in report["functions"]
                   if record["name"] == "SingleImpl::single_impl_check"]
        self.assertEqual(len(matches), 1, report["functions"])
        self.assertEqual(matches[0]["declares"], "OrbitRuntime")
        self.assertEqual(matches[0]["reaches"], "Stored")

    def test_invalid_root_is_refused_rather_than_reported_empty(self):
        a_file = self.root / "a-file"
        a_file.write_text("", encoding="utf-8")
        for root in (self.root / "missing", a_file):
            with self.subTest(root=root):
                result = self.run_at_root(root, "--json")
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("cannot scan", result.stderr)
                self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main()
