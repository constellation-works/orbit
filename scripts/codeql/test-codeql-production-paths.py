#!/usr/bin/env python3
"""Exercise the CodeQL naming guard in disposable repositories."""

from pathlib import Path
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
from guard_scratch import SCRATCH_ROOT


ROOT = Path(__file__).resolve().parents[2]
GIT_ENV_KEYS = ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE")


def clean_env():
    return {key: value for key, value in os.environ.items() if key not in GIT_ENV_KEYS}


class ProductionPathsTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="codeql-path-fixture-", dir=SCRATCH_ROOT)
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        # The guard and the portability scanner it imports.
        for name in ("scripts/codeql/check-codeql-production-paths.py",
                     "scripts/portability/check-windows-portability.py"):
            self.write(name, "")
            shutil.copy2(ROOT / name, self.root / name)
        self.config('**/*_test.rs', '**/*_tests.rs', '**/test_support.rs',
                    '**/tests/**', 'crates/**/examples/**', '**/benches/**')
        subprocess.run(["git", "init", "-q", str(self.root)], check=True, env=clean_env())

    def write(self, name, content):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)
        return path

    def config(self, *patterns):
        self.write(".github/codeql/codeql-config.yml",
                   "name: fixture\npaths-ignore:\n" +
                   "".join(f'  - "{pattern}"\n' for pattern in patterns))

    def run_guard(self):
        return subprocess.run([sys.executable, str(self.root / "scripts/codeql/check-codeql-production-paths.py")],
                              capture_output=True, text=True, cwd=self.root, env=clean_env())

    def assert_passes(self):
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def assert_excluded(self, path, pattern):
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertTrue(
            any(path in line and pattern in line for line in result.stderr.splitlines()),
            f"no single line names both {path!r} and {pattern!r}: {result.stderr}")

    def assert_uncompiled(self, path):
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(f"{path}: production Rust module is not compiled on Linux", result.stderr)

    def test_item_gates_and_test_only_modules_compile_on_linux_or_need_not(self):
        self.write("crates/demo/Cargo.toml", "[package]\nname = \"demo\"\n")
        self.write("crates/demo/src/spawn.rs",
                   "#[cfg(unix)]\npub fn spawn() {}\n#[cfg(not(unix))]\npub fn spawn() {}\n")
        self.write("crates/demo/src/mac_checks.rs", "fn fixture() {}\n")
        self.write("crates/demo/src/optional.rs", "fn fixture() {}\n")
        self.write("crates/demo/src/lib.rs",
                   'mod spawn;\n#[cfg(all(test, target_os = "macos"))]\nmod mac_checks;\n'
                   '#[cfg(feature = "optional")]\nmod optional;\n')
        self.assert_passes()

    def test_production_module_linux_does_not_compile_fails_with_path(self):
        for crate in ("crates/demo", "desktop"):
            self.write(f"{crate}/Cargo.toml", "[package]\nname = \"demo\"\n")
        for gate in ("#[cfg(not(unix))]", "#[cfg(windows)]", '#[cfg(target_os = "macos")]'):
            for crate in ("crates/demo", "desktop"):
                with self.subTest(gate=gate, crate=crate):
                    path = f"{crate}/src/x.rs"
                    self.write(path, "pub fn child() {}\n")
                    self.write(f"{crate}/src/lib.rs", f"{gate}\nmod x;\n")
                    self.assert_uncompiled(path)
                    self.write(f"{crate}/src/lib.rs", "mod x;\n")
                    self.assert_passes()
        # The gate also counts on the file itself, on a parent module, on an
        # inline module and beside a `#[path]`.
        for files, path in (
            ({"lib.rs": "mod x;", "x.rs": "#![cfg(windows)]"}, "x.rs"),
            ({"lib.rs": "#[cfg(windows)]\nmod os;", "os/mod.rs": "mod x;", "os/x.rs": ""}, "os/x.rs"),
            ({"lib.rs": "#[cfg(windows)]\nmod os {\n    mod x;\n}", "os/x.rs": ""}, "os/x.rs"),
            ({"lib.rs": '#[cfg(windows)]\n#[path = "x_windows.rs"]\nmod x;', "x_windows.rs": ""},
             "x_windows.rs"),
        ):
            with self.subTest(files=files):
                shutil.rmtree(self.root / "crates/demo/src")
                for name, source in files.items():
                    self.write(f"crates/demo/src/{name}", source + "\n")
                self.assert_uncompiled(f"crates/demo/src/{path}")

    def test_tracked_and_new_production_helpers_fail_with_path_and_pattern(self):
        for filename, pattern in (("child_test.rs", "**/*_test.rs"),
                                  ("child_tests.rs", "**/*_tests.rs"),
                                  ("test_support.rs", "**/test_support.rs")):
            for tracked in (False, True):
                with self.subTest(filename=filename, tracked=tracked):
                    path = f"crates/demo/src/test_env/{filename}"
                    self.write(path, "pub fn child() {}\n")
                    self.write("crates/demo/src/test_env/mod.rs", f"mod {Path(filename).stem};\n")
                    if tracked:
                        subprocess.run(["git", "add", path], cwd=self.root, check=True, env=clean_env())
                    self.assert_excluded(path, pattern)

    def test_non_excluded_production_and_cargo_test_targets_pass(self):
        self.write("crates/demo/Cargo.toml", "[package]\nname = \"demo\"\n")
        for path in ("crates/demo/src/child.rs", "crates/demo/tests/child_test.rs",
                     "crates/demo/tests/support/mod.rs", "crates/demo/examples/child_test.rs",
                     "crates/demo/benches/child_test.rs"):
            self.write(path, "fn fixture() {}\n")
        self.assert_passes()

    def test_src_tests_directory_needs_a_test_only_cfg_proof(self):
        self.write("crates/demo/Cargo.toml", "[package]\nname = \"demo\"\n")
        path = "crates/demo/src/tests/child.rs"
        self.write(path, "pub fn child() {}\n")
        self.write("crates/demo/src/tests/mod.rs", "mod child;\n")
        # The directory name alone proves nothing: no cfg, no declaration, a
        # production declaration and a cfg that does not require `test` all fail.
        for source in ("", "mod tests;\n", '#[cfg(not(test))]\nmod tests;\n',
                       '#[cfg(any(test, unix))]\nmod tests;\n',
                       '#[cfg_attr(test, cfg(test))]\nmod tests;\n'):
            with self.subTest(source=source):
                self.write("crates/demo/src/lib.rs", source)
                self.assert_excluded(path, "**/tests/**")
                self.assert_excluded("crates/demo/src/tests/mod.rs", "**/tests/**")
        # The same modules pass once a direct or composite gate requires `test`,
        # and a module declared in a gated module inherits the proof.
        for gate in ("#[cfg(test)]", '#[cfg(feature = "test-support")]', "#[cfg(all(test, unix))]",
                     '#[cfg(all(unix, feature = "test-support"))]', "#[cfg(any(test, test))]"):
            with self.subTest(gate=gate):
                self.write("crates/demo/src/lib.rs", f"{gate}\nmod tests;\n")
                self.assert_passes()

    def test_tests_directory_outside_a_cargo_target_is_not_exempt(self):
        # No Cargo.toml beside the directory, so it is not a Cargo test target.
        self.write("crates/demo/tests/child_test.rs", "fn fixture() {}\n")
        self.assert_excluded("crates/demo/tests/child_test.rs", "**/tests/**")

    def test_direct_gates_and_owners_pass(self):
        owners = ("crates/demo/src/lib.rs", "crates/demo/src/main.rs",
                  "crates/demo/src/helper/mod.rs", "crates/demo/src/helper.rs")
        for number, original_owner in enumerate(owners):
            for variant, gate in enumerate(('#[cfg(test)]', '#[cfg(feature = "test-support")]')):
                owner = original_owner.replace("/demo/", f"/demo{number}_{variant}/")
                with self.subTest(owner=owner, gate=gate):
                    base = Path(owner).parent if Path(owner).stem in ("lib", "main", "mod") else Path(owner).with_suffix("")
                    self.write(str(base / "test_support.rs"), "fn fixture() {}\n")
                    self.write(owner, gate + '\n#[allow(dead_code)]\npub(crate) mod test_support;\n')
                    self.assert_passes()

    def test_path_attribute_and_directory_module_gate_pass(self):
        self.write("crates/demo/src/child_test.rs", "fn fixture() {}\n")
        self.write("crates/demo/src/lib.rs", '#[cfg(test)]\n#[path = "child_test.rs"]\nmod renamed;\n')
        self.assert_passes()
        self.config("**/test_support/**")
        self.write("crates/demo/src/test_support/mod.rs", "fn fixture() {}\n")
        self.write("crates/demo/src/lib.rs", "#[cfg(test)]\nmod test_support;\n")
        self.assert_passes()
        self.write("crates/demo/src/helper.rs", "#[cfg(test)]\nmod test_support;\n")
        self.write("crates/demo/src/helper/test_support/mod.rs", "fn fixture() {}\n")
        self.assert_passes()

    def test_comments_literals_other_items_and_conditional_attributes_cannot_exempt(self):
        path = "crates/demo/src/child_test.rs"
        self.write(path, "pub fn child() {}\n")
        for source in (
            '// #[cfg(test)]\nmod child_test;',
            '/* outer /* #[cfg(test)] */ mod child_test; */\nmod child_test;',
            'const DOC: &str = "#[cfg(test)] mod child_test;";\nmod child_test;',
            'const DOC: &str = r##"#[cfg(test)] mod child_test;"##;\nmod child_test;',
            'const DOC: &[u8] = br##"" #[cfg(test)] mod child_test; ""##;\nmod child_test;',
            '#[cfg(test)] fn test() {}\nmod child_test;',
            '#[cfg(any(test, feature = "production"))]\nmod child_test;',
            '#[cfg_attr(test, cfg(test))]\nmod child_test;',
            '#[cfg(not(test))]\nmod child_test;',
            '#[cfg(test)]\nmod child_test;\nmod child_test;',
        ):
            with self.subTest(source=source):
                self.write("crates/demo/src/lib.rs", source)
                self.assert_excluded(path, "**/*_test.rs")

    def test_patterns_come_from_config_and_match_root_and_nested_paths(self):
        self.config("**/hidden.rs", "crates/*/src/private/**")
        self.write("hidden.rs", "fn fixture() {}")
        self.write("crates/demo/src/private/helper.rs", "fn fixture() {}")
        self.assert_excluded("hidden.rs", "**/hidden.rs")
        self.assert_excluded("crates/demo/src/private/helper.rs", "crates/*/src/private/**")

    def test_named_macos_exclusion_requires_exact_pattern_and_gate(self):
        path = "crates/orbit-common/src/process/identity/darwin.rs"
        owner = "crates/orbit-common/src/process/identity/mod.rs"
        self.write(path, "pub fn platform_specific() {}\n")
        self.config(path)
        self.write(owner, '#[cfg(target_os = "macos")]\nmod darwin;\n')
        self.assert_passes()
        for declaration in ('mod darwin;', '#[cfg(target_os = "linux")]\nmod darwin;',
                            '#[cfg(target_os = "macos")]\nmod darwin;\nmod darwin;'):
            self.write(owner, declaration)
            self.assert_excluded(path, path)
        self.write(owner, '#[cfg(target_os = "macos")]\nmod darwin;\n')
        self.config(path, "**/darwin.rs")
        self.assert_excluded(path, "**/darwin.rs")

    def test_ignored_build_output_is_not_source_but_tracked_output_fails(self):
        self.config("target/**")
        self.write(".gitignore", "/target/\n")
        self.write("target/generated.rs", "fn fixture() {}")
        self.assert_passes()
        subprocess.run(["git", "add", "-f", "target/generated.rs"], cwd=self.root, check=True, env=clean_env())
        self.assert_excluded("target/generated.rs", "target/**")

    def test_malformed_config_fails_closed(self):
        for config in ('paths-ignore: ["**/*_test.rs"]\n',
                       'paths-ignore:\n  - "**/*_test.rs"\npaths-ignore:\n  - "other"\n',
                       'paths-ignore:\n  - "src/**test.rs"\n'):
            with self.subTest(config=config):
                self.write(".github/codeql/codeql-config.yml", config)
                self.assertEqual(self.run_guard().returncode, 1)

    def test_ci_fast_routes_the_real_guard_and_propagates_failure(self):
        shell = (ROOT / "scripts/ci/ci-guardrails.sh").read_text()
        for name in re.findall(r'\$repo_root/scripts/([\w./-]+)', shell):
            if name in {"codeql/check-codeql-production-paths.py", "build-budget.py",
                        "portability/check-windows-portability.py"}:
                continue
            stub = self.write(f"scripts/{name}", "#!/bin/sh\nexit 0\n")
            stub.chmod(0o755)
        # The guard pool sizes itself from the real budget query, so keep the real script.
        shutil.copy2(ROOT / "scripts/build-budget.py", self.root / "scripts/build-budget.py")
        shutil.copy2(ROOT / "scripts/ci/ci-guardrails.sh", self.root / "scripts/ci/ci-guardrails.sh")
        # Both guard lanes take their TMPDIR from the real helper.
        shutil.copy2(ROOT / "scripts/ci/guard_scratch.py", self.root / "scripts/ci/guard_scratch.py")
        # CI guardrails run the task-pilot offline suite, so its isolated copy
        # must include the fixture inputs and imported runner modules.
        shutil.copytree(ROOT / "scripts/pilot-fixtures",
                        self.root / "scripts/pilot-fixtures", dirs_exist_ok=True)
        activity = self.root / "crates/orbit-core/assets/activities/task_pilot.yaml"
        activity.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / "crates/orbit-core/assets/activities/task_pilot.yaml", activity)
        # The shared guard invokes the vendored integrity checker against these real inputs.
        shutil.copytree(ROOT / "docs/standards", self.root / "docs/standards")
        shutil.copy2(ROOT / "AGENTS.md", self.root / "AGENTS.md")
        # STD-11 §R17 requires every path AGENTS.md names to resolve in the checked root.
        shutil.copytree(ROOT / "docs", self.root / "docs", dirs_exist_ok=True)
        shutil.copy2(ROOT / "ARCHITECTURE.md", self.root / "ARCHITECTURE.md")
        shutil.copy2(ROOT / "RELEASING.md", self.root / "RELEASING.md")
        shutil.copy2(ROOT / "scripts/codeql-rust-local.sh", self.root / "scripts/codeql-rust-local.sh")
        # The Node guard runs this module directly, so the fixture needs an
        # empty one for `node` to load and pass.
        self.write("plugin/hooks/mod/tests/linkify.mjs", "")
        cargo = self.write("bin/cargo", "#!/bin/sh\nexit 0\n")
        cargo.chmod(0o755)
        env = dict(clean_env(), PATH=f"{cargo.parent}:{os.environ['PATH']}",
                   ORBIT_BUILD_BUDGET_DIR=str(self.root / "budget"))
        command = ["bash", str(self.root / "scripts/ci/ci-guardrails.sh"), "--fast"]
        self.write("crates/demo/src/child_test.rs", "pub fn child() {}\n")
        self.write("crates/demo/src/lib.rs", "#[cfg(test)]\nmod child_test;\n")
        result = subprocess.run(command, env=env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.write("crates/demo/src/lib.rs", "mod child_test;\n")
        result = subprocess.run(command, env=env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("crates/demo/src/child_test.rs", result.stderr)
        self.assertIn("**/*_test.rs", result.stderr)


if __name__ == "__main__":
    unittest.main()
