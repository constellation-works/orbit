#!/usr/bin/env python3
"""Run the portability guard against small Rust module trees."""

from pathlib import Path
import sys
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
import self_test_hang
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parent
IMPORT = "use std::os::unix::fs::PermissionsExt;"
INCIDENTS = (
    '#[test]\nfn replay() {\n    ' + IMPORT + '\n    std::fs::Permissions::from_mode(0o755);\n}',
    'fn provider_reports_pr_17() {\n    ' + IMPORT + '\n    std::fs::Permissions::from_mode(0o755);\n}',
)


class PortabilityTests(unittest.TestCase):
    def test_raw_cfg_and_cfg_attr_reachability(self):
        for literal in ('"windows"', 'r"windows"', 'r#"windows"#'):
            for attr in (f'#[cfg(target_os = {literal})]',
                         f'#[cfg_attr(target_os = {literal}, cfg(windows))]'):
                with self.subTest(attr=attr):
                    self.check_tree({"src/lib.rs": attr + '\n' + INCIDENTS[1]}, 1)

    def setUp(self):
        scratch = SCRIPTS.parents[1] / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(prefix="windows-portability-", dir=scratch)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)

    def check_tree(self, files, expected):
        # Each invocation is a fresh tree: absent files must not affect module
        # reachability from another fixture in the same test.
        with tempfile.TemporaryDirectory(dir=self.root) as directory:
            root = Path(directory)
            for name, source in files.items():
                path = root / "crates/example" / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(source)
            result = self_test_hang.run(
                [sys.executable, str(SCRIPTS / "check-windows-portability.py"), "--root", str(root)],
                step="windows portability",
                capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
            if expected:
                self.assertIn("crates/example/", result.stderr)
            return result

    def test_precise_capture_syntax_does_not_start_an_import(self):
        self.check_tree({"src/lib.rs": "fn capture<'a>(s: &'a str) -> impl Copy + use<'a> { s }"}, 0)
        result = self.check_tree({"src/lib.rs": (
            "fn capture<'a>(s: &'a str) -> impl Copy + use<'a> { s }\n" + IMPORT
        )}, 1)
        self.assertNotIn("src/lib.rs:1:", result.stderr)
        self.assertIn("src/lib.rs:2:", result.stderr)

    def test_both_windows_compile_incidents_require_a_gate(self):
        for source in INCIDENTS:
            with self.subTest(source=source):
                result = self.check_tree({"src/lib.rs": source}, 1)
                self.assertIn("src/lib.rs:3:", result.stderr)
                self.check_tree({"src/lib.rs": "#[cfg(unix)]\n" + source}, 0)
                self.check_tree({"src/lib.rs": "#![cfg(unix)]\n" + source}, 0)
                self.check_tree({"src/lib.rs": "#[cfg(unix)] mod tests {" + source + "}"}, 0)

    def test_external_module_gates_propagate_through_both_layouts(self):
        for child in ("src/helper.rs", "src/helper/mod.rs"):
            for gate in ("#[cfg(unix)]", '#[cfg(target_os = "linux")]', "#[cfg(not(windows))]"):
                with self.subTest(child=child, gate=gate):
                    files = {"src/lib.rs": gate + " mod helper;", child: INCIDENTS[1]}
                    self.check_tree(files, 0)
                    files["src/lib.rs"] = "mod helper;"
                    self.check_tree(files, 1)

    def test_nested_and_path_modules_and_file_gates(self):
        trees = (
            {"src/lib.rs": "#[cfg(unix)] mod platform;", "src/platform.rs": "mod helper;",
             "src/platform/helper.rs": INCIDENTS[1]},
            {"src/lib.rs": "mod platform;", "src/platform.rs": "#![cfg(unix)]\nmod helper;",
             "src/platform/helper.rs": INCIDENTS[1]},
            {"src/lib.rs": '#[cfg(unix)] #[path = "helpers/provider.rs"] mod helper;',
             "src/helpers/provider.rs": INCIDENTS[1]},
            {"src/lib.rs": "#[cfg(unix)] mod platform { mod helper; }",
             "src/platform/helper.rs": INCIDENTS[1]},
            {"src/lib.rs": 'mod platform { #[cfg(unix)] #[path = "custom.rs"] mod helper; }',
             "src/platform/custom.rs": INCIDENTS[1]},
        )
        for tree in trees:
            with self.subTest(tree=tree):
                self.check_tree(tree, 0)

    def test_inline_and_raw_path_attributes_follow_the_module_gate(self):
        """Unix-gated external, inline #[path], and raw #[path] trees are the
        same edge. The same trees without the gate stay rejected."""
        helper = "src/platform/helper.rs"
        declarations = (
            '#[path = "platform/helper.rs"] mod helper;',
            '#[path = r"platform/helper.rs"] mod helper;',
            '#[path = r#"platform/helper.rs"#] mod helper;',
            '#[path = "platform\\u{2f}helper.rs"] mod helper;',
            '#[path = "platform"] mod renamed { mod helper; }',
        )
        for declaration in declarations:
            with self.subTest(declaration=declaration):
                gated = {"src/lib.rs": "#[cfg(unix)] " + declaration, helper: IMPORT}
                self.check_tree(gated, 0)
                self.check_tree({"src/lib.rs": declaration, helper: IMPORT}, 1)

    def test_cargo_test_and_custom_library_roots_resolve_sibling_modules(self):
        for root in ("tests/suite.rs", "src/custom.rs"):
            with self.subTest(root=root):
                manifest = '[package]\nname = "fixture"\nversion = "0.1.0"\n'
                if root.startswith("src/"):
                    manifest += '[lib]\npath = "src/custom.rs"\n'
                helper = str(Path(root).parent / "support/helper.rs")
                files = {"Cargo.toml": manifest, root: "#[cfg(unix)] mod support;",
                         str(Path(root).parent / "support/mod.rs"): "mod helper;",
                         helper: INCIDENTS[1]}
                self.check_tree(files, 0)
                files[root] = "mod support;"
                self.check_tree(files, 1)

    def test_one_ungated_importing_module_or_cargo_target_still_fails(self):
        self.check_tree({
            "src/lib.rs": '#[cfg(unix)] #[path = "helper.rs"] mod a;\n#[path = "helper.rs"] mod b;',
            "src/helper.rs": INCIDENTS[1],
        }, 1)
        self.check_tree({
            "Cargo.toml": '[package]\nname = "fixture"\nversion = "0.1.0"\n',
            "src/lib.rs": '#[cfg(unix)] #[path = "../tests/helper.rs"] mod helper;',
            "tests/helper.rs": INCIDENTS[1],
        }, 1)
        self.check_tree({
            "Cargo.toml": '[package]\nname = "fixture"\nversion = "0.1.0"\n'
                          '[[test]]\nname = "helper"\npath = "fixtures/helper.rs"\n',
            "src/lib.rs": '#[cfg(unix)] #[path = "../fixtures/helper.rs"] mod helper;',
            "fixtures/helper.rs": INCIDENTS[1],
        }, 1)
        for kind, folder in (("tests", "tests"), ("benches", "benches")):
            with self.subTest(disabled_auto_target=kind):
                self.check_tree({
                    "Cargo.toml": '[package]\nname = "fixture"\nversion = "0.1.0"\n'
                                  f'auto{kind} = false\n',
                    "src/lib.rs": f'#[cfg(unix)] #[path = "../{folder}/helper.rs"] mod helper;',
                    f"{folder}/helper.rs": INCIDENTS[1],
                }, 0)

    def test_redirected_module_children_inherit_the_gate(self):
        for declaration, child in (("mod child;", "src/helpers/child.rs"),
                                   ("mod nested { mod child; }", "src/helpers/nested/child.rs")):
            with self.subTest(declaration=declaration):
                files = {"src/lib.rs": '#[cfg(unix)] #[path = "helpers/provider.rs"] mod helper;',
                         "src/helpers/provider.rs": declaration, child: INCIDENTS[1]}
                self.check_tree(files, 0)
                files["src/lib.rs"] = files["src/lib.rs"].replace("#[cfg(unix)] ", "")
                self.check_tree(files, 1)

    def test_ordinary_and_redirected_contexts_keep_their_own_children(self):
        files = {"src/lib.rs": '#[cfg(unix)] mod provider;\n#[path = "provider.rs"] mod redirected;',
                 "src/provider.rs": "mod child;", "src/provider/child.rs": INCIDENTS[1],
                 "src/child.rs": "pub fn portable() {}"}
        self.check_tree(files, 0)
        files["src/lib.rs"] = 'mod provider;\n#[cfg(unix)] #[path = "provider.rs"] mod redirected;'
        self.check_tree(files, 1)
        files["src/provider/child.rs"], files["src/child.rs"] = files["src/child.rs"], INCIDENTS[1]
        self.check_tree(files, 0)
        files["src/lib.rs"] = files["src/lib.rs"].replace("#[cfg(unix)] ", "")
        self.check_tree(files, 1)

    def test_redirected_module_does_not_claim_an_ordinary_context_orphan(self):
        self.check_tree({
            "src/lib.rs": '#[cfg(unix)] #[path = "helpers/provider.rs"] mod helper;',
            "src/helpers/provider.rs": "mod child;",
            "src/helpers/child.rs": "pub fn portable() {}",
            "src/helpers/provider/child.rs": INCIDENTS[1],
        }, 1)

    def test_redirected_child_can_also_be_an_independent_cargo_target(self):
        files = {"Cargo.toml": '[package]\nname = "fixture"\nversion = "0.1.0"\n'
                              '[[test]]\nname = "child"\npath = "src/helpers/child.rs"\n',
                 "src/lib.rs": '#[cfg(unix)] #[path = "helpers/provider.rs"] mod helper;',
                 "src/helpers/provider.rs": "mod child;",
                 "src/helpers/child.rs": "mod nested;", "src/helpers/nested.rs": INCIDENTS[1],
                 "src/helpers/child/nested.rs": INCIDENTS[1]}
        self.check_tree(files, 1)
        files["Cargo.toml"] = files["Cargo.toml"].split("[[test]]")[0]
        # Without the target, the now-unreferenced sibling is still checked.
        self.check_tree(files, 1)
        files.pop("src/helpers/nested.rs")
        self.check_tree(files, 0)

    def test_cfg_logic_and_cfg_attr_do_not_confuse_runtime_conditions(self):
        allowed = (
            "unix", "not(windows)", 'target_os = "macos"', 'target_family = "unix"',
            'any(target_os = "linux", target_os = "macos")',
            'all(test, unix)', 'all(feature = "fixture", not(windows))',
            'not(any(windows, feature = "fixture"))',
        )
        refused = (
            "test", 'feature = "fixture"', "windows", "any(unix, test)",
            'any(unix, target_os = "windows")', "not(unix)",
        )
        for condition in allowed + refused:
            with self.subTest(condition=condition):
                self.check_tree({"src/lib.rs": f"#[cfg({condition})]\n" + INCIDENTS[1]},
                                0 if condition in allowed else 1)
        for attr, expected in (
            ("#[cfg_attr(windows, cfg(unix))]", 0),
            ("#[cfg_attr(not(unix), cfg(not(windows)))]", 0),
            ("#[cfg_attr(unix, cfg(unix))]", 1),
            ('#[cfg_attr(feature = "fixture", cfg(unix))]', 1),
        ):
            with self.subTest(attr=attr):
                self.check_tree({"src/lib.rs": attr + "\n" + INCIDENTS[1]}, expected)
        self.check_tree({"src/lib.rs": "fn helper() { if cfg!(unix) {" + IMPORT + "} }"}, 1)

    def test_gates_do_not_leak_to_sibling_items_or_imports(self):
        self.check_tree({"src/lib.rs": "#[cfg(unix)] fn gated() {}\n" + INCIDENTS[1]}, 1)
        self.check_tree({"src/lib.rs": "#[cfg(unix)] " + IMPORT + "\n" + INCIDENTS[1]}, 1)
        self.check_tree({"src/lib.rs": "#[cfg(unix)] mod gated {}\n" + INCIDENTS[1]}, 1)
        self.check_tree({"src/lib.rs": "fn helper() { #[cfg(unix)] {" + IMPORT + "} }"}, 0)
        # An item with a const qualifier ends its gate at its body brace, as a plain fn does.
        for item in ("const unsafe fn gated() {}", 'const extern "C" fn gated() {}'):
            with self.subTest(item=item):
                self.check_tree({"src/lib.rs": "#[cfg(unix)] " + item + "\n" + INCIDENTS[1]}, 1)
        for source in (
            "struct Data { #[cfg(unix)] platform: (), on_windows: std::os::unix::net::UnixStream }",
            "struct Data(#[cfg(unix)] (), std::os::unix::net::UnixStream);",
            "enum Data { #[cfg(unix)] Platform, OnWindows(std::os::unix::net::UnixStream) }",
        ):
            with self.subTest(source=source):
                self.check_tree({"src/lib.rs": source}, 1)
                self.check_tree({"src/lib.rs": "#[cfg(unix)] " + source}, 0)

    def test_cfg_covers_every_brace_of_a_statement(self):
        # A statement cfg applies through every top-level brace, then stops.
        gated = (
            "fn helper() {\n"
            "    #[cfg(unix)]\n"
            "    let value = if ready { 1 } else { std::os::unix::fs::symlink(a, b); };\n"
            "}\n"
        )
        self.check_tree({"src/lib.rs": gated}, 0)
        leaked = (
            "fn helper() {\n"
            "    #[cfg(unix)]\n"
            "    let value = if ready { 1 } else { 2 };\n"
            "    std::os::unix::fs::symlink(a, b);\n"
            "}\n"
        )
        self.check_tree({"src/lib.rs": leaked}, 1)
        if_stmt = (
            "fn helper() {\n"
            "    #[cfg(unix)]\n"
            "    if ready { 1 } else { std::os::unix::fs::symlink(a, b); }\n"
            "    std::os::unix::fs::symlink(a, b);\n"
            "}\n"
        )
        result = self.check_tree({"src/lib.rs": if_stmt}, 1)
        self.assertNotIn("src/lib.rs:3:", result.stderr)
        self.assertIn("src/lib.rs:4:", result.stderr)
        const_value = (
            "#[cfg(unix)]\n"
            "const VALUE: fn() = if ready { std::os::unix::fs::symlink }\n"
            "    else { std::os::unix::fs::symlink };\n"
        )
        self.check_tree({"src/lib.rs": const_value}, 0)

    def test_grouped_aliased_and_fully_qualified_imports_and_calls(self):
        sources = (
            "use std::os::{unix::fs::PermissionsExt, windows::fs::MetadataExt};",
            "use std::{os::{unix::fs::PermissionsExt as Ext}};",
            "use ::std::os::unix::process::CommandExt as Ext;",
            "use std::os::fd::AsRawFd;",
            "use std::os::{fd::{AsRawFd, OwnedFd}, windows::io::AsRawHandle};",
            "fn helper() { let _: std::os::fd::RawFd = 0; }",
            "fn helper() { ::std::os::unix::fs::symlink(a, b); }",
            "fn helper() { std::fs::Permissions::from_mode(0o755); }",
            "fn helper() { command.pre_exec(|| Ok(())); }",
            "fn helper() { metadata.ino(); metadata.uid(); }",
            "fn helper() { MetadataExt::blocks(&metadata); }",
            "fn helper() { fs::metadata(path)?.permissions().mode(); }",
        )
        for source in sources:
            with self.subTest(source=source):
                self.check_tree({"src/lib.rs": source}, 1)
                self.check_tree({"src/lib.rs": "#[cfg(unix)]\n" + source}, 0)

    def test_comments_literals_lifetimes_and_application_methods_are_ignored(self):
        self.check_tree({"src/lib.rs": r'''// use std::os::unix::fs::PermissionsExt;
/* nested /* comment */ std::os::unix::fs::symlink(a, b); */
fn helper<'a>(value: &'a str) {
    let a = "std::os::unix::fs::PermissionsExt; }";
    let b = br###"#[cfg(unix)] { command.pre_exec(); }"###;
    let c = b'}'; let d = '\'';
    output.mode(); failure.blocks(); header.set_mode(0o755);
    std::os::windows::fs::MetadataExt::file_attributes(&metadata);
}
'''}, 0)

    def test_windows_looking_or_unix_looking_filenames_do_not_exempt_code(self):
        self.check_tree({"src/unix.rs": INCIDENTS[1]}, 1)


if __name__ == "__main__":
    unittest.main()
