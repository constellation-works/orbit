#!/usr/bin/env python3
"""Regress unnecessary workspace rebuilds and stale restored Cargo inputs."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import unittest


ROOT = Path(__file__).resolve().parents[2]


class WorkspaceCacheTests(unittest.TestCase):
    def test_unchanged_inputs_reuse_outputs_but_older_changed_bytes_rebuild(self):
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch, prefix="workspace-cache-") as directory:
            workspace = Path(directory)
            source = workspace / "src"
            source.mkdir()
            (workspace / ".gitignore").write_text("/target/\n/compile.log\n/rustc-wrapper\n")
            (workspace / "Cargo.toml").write_text(
                '[package]\nname="cache-fixture"\nversion="0.1.0"\nedition="2024"\n[workspace]\n')
            (source / "lib.rs").write_text('pub fn value() -> &\'static str { include_str!("value.txt") }\n')
            (source / "main.rs").write_text('fn main() { println!("{}", cache_fixture::value()); }\n')
            workflow = workspace / ".github/workflows/ci.yml"
            workflow.parent.mkdir(parents=True)
            workflow.write_text("jobs: {}\n")
            asset = source / "value.txt"
            asset.write_text("alpha")
            wrapper = workspace / "rustc-wrapper"
            log = workspace / "compile.log"
            wrapper.write_text(f'''#!{sys.executable}
import json, os, sys
if "--crate-name" in sys.argv:
    with open({str(log)!r}, "a") as stream:
        stream.write(json.dumps(sys.argv[1:]) + "\\n")
os.execv(sys.argv[1], sys.argv[1:])
''')
            wrapper.chmod(0o755)
            environment = {key: value for key, value in os.environ.items()
                           if not key.startswith(("GIT_", "CARGO_", "RUSTC_"))}
            environment.update(
                RUSTUP_HOME=os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
                HOME=str(workspace / "home"), CARGO_HOME=str(workspace / "cargo-home"),
                CARGO_TARGET_DIR=str(workspace / "target"), RUSTC_WRAPPER=str(wrapper),
                GIT_CEILING_DIRECTORIES=str(scratch))

            def command(*arguments):
                result = subprocess.run(arguments, cwd=workspace, env=environment,
                                        capture_output=True, text=True, timeout=60)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                return result.stdout

            def build():
                command(str(ROOT / "scripts/build-budget.py"), "--", "cargo", "build", "--offline", "--quiet")
                return command(str(workspace / "target/debug/cache-fixture")).strip()

            def cache(action):
                return json.loads(command(sys.executable, str(ROOT / "scripts/ci/ci-workspace-cache.py"),
                                          action, "--workspace", str(workspace)))

            command("git", "init", "-q")
            command("git", "add", ".")
            command("git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                    "commit", "-qm", "fixture")
            self.assertEqual(build(), "alpha")
            cache("capture")
            compiled = log.read_text().splitlines()
            self.assertGreaterEqual(len(compiled), 2, "the control must compile both library and binary")
            for path in source.iterdir():
                os.utime(path, ns=(time.time_ns(), time.time_ns()))
            restored = cache("restore")
            self.assertEqual(restored["changed_inputs"], 0)
            self.assertEqual(build(), "alpha")
            self.assertEqual(log.read_text().splitlines(), compiled,
                             "unchanged checkout timestamps must not rebuild workspace units")

            workflow.write_text(workflow.read_text() + "# unrelated job scheduling edit\n")
            self.assertEqual(cache("restore")["changed_inputs"], 1)
            self.assertEqual(build(), "alpha")
            self.assertEqual(log.read_text().splitlines(), compiled,
                             "changed workflow bytes must not rebuild unchanged Rust inputs")
            cache("capture")

            original = asset.stat().st_mtime_ns
            asset.write_text("omega")  # Same length; an old mtime must not hide changed bytes.
            os.utime(asset, ns=(original, original))
            self.assertEqual(cache("restore")["changed_inputs"], 1)
            self.assertEqual(build(), "omega", "F2026-09-081: restored outputs must never hide older changed input")
            self.assertGreater(len(log.read_text().splitlines()), len(compiled))

    def test_pack_omits_third_party_timings_and_excluded_packages_while_reusing_kept_members(self):
        if shutil.which("zstd") is None:
            self.skipTest("zstd is required to test pack")
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch, prefix="workspace-cache-pack-") as directory:
            workspace = Path(directory)
            (workspace / ".gitignore").write_text("/target/\n/compile.log\n/rustc-wrapper\n/cache.tar.zst\n")
            (workspace / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/kept-lib", "crates/always-dirty"]\nresolver = "2"\n'
            )
            for name, body in (
                ("kept-lib", 'pub fn value() -> &\'static str { "kept" }\n'),
                ("always-dirty", 'fn main() { println!("{}", kept_lib::value()); }\n'),
            ):
                crate = workspace / "crates" / name
                (crate / "src").mkdir(parents=True)
                deps = '\n[dependencies]\nkept-lib = { path = "../kept-lib" }\n' if name == "always-dirty" else ""
                (crate / "Cargo.toml").write_text(
                    f'[package]\nname="{name}"\nversion="0.1.0"\nedition="2024"\n{deps}'
                )
                target_file = "main.rs" if name == "always-dirty" else "lib.rs"
                (crate / "src" / target_file).write_text(body)
            wrapper = workspace / "rustc-wrapper"
            log = workspace / "compile.log"
            wrapper.write_text(f'''#!{sys.executable}
import json, os, sys
if "--crate-name" in sys.argv:
    with open({str(log)!r}, "a") as stream:
        stream.write(json.dumps(sys.argv[1:]) + "\\n")
os.execv(sys.argv[1], sys.argv[1:])
''')
            wrapper.chmod(0o755)
            environment = {key: value for key, value in os.environ.items()
                           if not key.startswith(("GIT_", "CARGO_", "RUSTC_"))}
            environment.update(
                RUSTUP_HOME=os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
                HOME=str(workspace / "home"), CARGO_HOME=str(workspace / "cargo-home"),
                CARGO_TARGET_DIR=str(workspace / "target"), RUSTC_WRAPPER=str(wrapper),
                GIT_CEILING_DIRECTORIES=str(scratch),
            )

            def command(*arguments):
                result = subprocess.run(arguments, cwd=workspace, env=environment,
                                        capture_output=True, text=True, timeout=60)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                return result.stdout

            command("git", "init", "-q")
            command("git", "add", ".")
            command("git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                    "commit", "-qm", "fixture")
            command(str(ROOT / "scripts/build-budget.py"), "--", "cargo", "build", "--workspace", "--offline", "--quiet")
            # Plant synthetic third-party dep + cargo-timings files to prove pack omits them.
            dep_dummy = workspace / "target/debug/deps/libthird_party-0123456789abcdef.rlib"
            dep_dummy.write_bytes(b"third-party-dep")
            fp_dummy = workspace / "target/debug/.fingerprint/third_party-0123456789abcdef/invoked.timestamp"
            fp_dummy.parent.mkdir(parents=True)
            fp_dummy.write_text("ts")
            timings_dummy = workspace / "target/cargo-timings/cargo-timing.html"
            timings_dummy.parent.mkdir(parents=True)
            timings_dummy.write_text("<html></html>")

            command(sys.executable, str(ROOT / "scripts/ci/ci-workspace-cache.py"),
                    "capture", "--workspace", str(workspace))
            archive = workspace / "cache.tar.zst"
            packed = json.loads(command(
                sys.executable, str(ROOT / "scripts/ci/ci-workspace-cache.py"),
                "pack", "--workspace", str(workspace), "--output", str(archive),
                "--exclude-package", "always-dirty",
            ))
            self.assertGreater(packed["included_files"], 0)
            self.assertGreater(packed["excluded_files"], 0)
            self.assertEqual(packed["excluded_packages"], ["always-dirty"])

            # Inspect archive members: no third-party, no cargo-timings, no always-dirty.
            listing = subprocess.check_output(
                ["bash", "-euo", "pipefail", "-c", 'zstd -q -dc -M512MB "$1" | tar -tf -', "_", str(archive)],
                text=True,
            ).splitlines()
            self.assertIn("target/.orbit-source-inputs.json", listing)
            self.assertTrue(any("kept_lib" in member for member in listing), listing)
            self.assertFalse(any("third_party" in member for member in listing), listing)
            self.assertFalse(any("cargo-timings" in member for member in listing), listing)
            self.assertFalse(any("always_dirty" in member or "always-dirty" in member for member in listing), listing)

            # Simulate fresh PR runner: wipe target, unpack v3, refresh mtimes, rebuild.
            shutil.rmtree(workspace / "target")
            subprocess.run(
                ["bash", "-euo", "pipefail", "-c", 'zstd -q -dc -M512MB "$1" | tar -xf - -C "$2"',
                 "_", str(archive), str(workspace)],
                check=True,
            )
            for src in workspace.rglob("*.rs"):
                os.utime(src, ns=(time.time_ns(), time.time_ns()))
            restored = json.loads(command(
                sys.executable, str(ROOT / "scripts/ci/ci-workspace-cache.py"),
                "restore", "--workspace", str(workspace),
            ))
            self.assertEqual(restored["changed_inputs"], 0)
            log.write_text("")
            command(str(ROOT / "scripts/build-budget.py"), "--", "cargo", "build", "--workspace", "--offline", "--quiet")
            rebuilt_crates = [
                argv[argv.index("--crate-name") + 1]
                for argv in (json.loads(line) for line in log.read_text().splitlines())
                if "--crate-name" in argv
            ]
            self.assertNotIn("kept_lib", rebuilt_crates, "kept workspace member must stay fresh")
            self.assertIn("always_dirty", rebuilt_crates, "excluded package rebuilds cleanly")

            # Unknown excluded package fails closed without writing output.
            bad_out = workspace / "bad.tar.zst"
            bad = subprocess.run(
                [sys.executable, str(ROOT / "scripts/ci/ci-workspace-cache.py"),
                 "pack", "--workspace", str(workspace), "--output", str(bad_out),
                 "--exclude-package", "no-such-crate"],
                cwd=workspace, env=environment, capture_output=True, text=True,
            )
            self.assertNotEqual(bad.returncode, 0)
            self.assertFalse(bad_out.exists())


if __name__ == "__main__":
    unittest.main()
