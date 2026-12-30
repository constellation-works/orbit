#!/usr/bin/env python3
"""Exercise guardrail routing, source registration and dependency policy."""

from concurrent.futures import ThreadPoolExecutor
import fnmatch
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "architecture"))
# The removed-label checks load the docs guards in-process; they import a docs sibling.
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "docs"))
import dependency_guard_fixture
from guard_scratch import SCRATCH_ROOT
import rust_source
import self_test_inventory


SCRIPTS = Path(__file__).resolve().parent
SCRIPTS_ROOT = SCRIPTS.parent
CHECKOUT = SCRIPTS_ROOT.parent
SCRIPT_GROUPS = sorted(path.name for path in SCRIPTS_ROOT.iterdir() if path.is_dir())


def script_path(name):
    """Return a script's path relative to `scripts/`."""
    (found,) = [*SCRIPTS_ROOT.glob(name), *SCRIPTS_ROOT.glob(f"*/{name}")]
    return found.relative_to(SCRIPTS_ROOT)


def make_script_groups(scripts):
    """Create a fixture `scripts/` tree with one directory per script group."""
    for group in SCRIPT_GROUPS:
        (scripts / group).mkdir(parents=True, exist_ok=True)


def native_nice_ceiling():
    """Return the highest nice value this host lets a process lower itself to.

    The ceiling is native: Linux stops at 19 and Darwin at 20, so a caller
    already there cannot be observed running any lower. Probe it in a child
    instead of guessing."""
    probe = ("import os\n"
             "try:\n    os.setpriority(os.PRIO_PROCESS, 0, 40)\n"
             "except OSError:\n    pass\n"
             "print(os.getpriority(os.PRIO_PROCESS, 0))\n")
    return int(subprocess.run([sys.executable, "-c", probe], check=True,
                              text=True, capture_output=True).stdout)


# Replaces the script's `read` with Bash 3.2 timed-read semantics, on any Bash.
# Bash 3.2 returns 1 on timeout and keeps no partial input: the bytes are
# consumed from the fifo and the variable keeps its prior value. Bash 4.0+
# returns >128 and assigns the partial input. The shim consumes the bytes as
# the real read did, then restores the prior value, so a multi-byte timed read
# loses a split signal's prefix exactly as Bash 3.2 does.
BASH32_READ_SHIM = r'''
read() {
  local result=0 index timeout_at=-1 variable prior
  local args=("$@")
  for ((index = 0; index < ${#args[@]}; index++)); do
    if [[ "${args[index]}" == -t ]]; then timeout_at=$((index + 1)); fi
  done
  if ((timeout_at < 0)); then
    builtin read "$@"
    return
  fi
  variable="${args[${#args[@]} - 1]}"
  prior="${!variable}"
  # The first grace read follows the first wait timeout, so the log holds just
  # that line. `grace` fixes how it ends, with no dependence on the 1 s clock:
  # "completes" lets the read outlast a peer released by the wait timeout, which
  # signals inside it; "expires" ends it at once as a timeout, as when a peer
  # resumes only after grace, and the test then releases that peer.
  if [[ -n "${GUARD_TEST_GRACE:-}" && "${args[timeout_at]}" == 1 && -f "$GUARD_TEST_TIMEOUTS" &&
        "$(<"$GUARD_TEST_TIMEOUTS")" == "timeout 2" ]]; then
    if [[ "$GUARD_TEST_GRACE" == expires ]]; then
      printf 'timeout 1\n' >> "$GUARD_TEST_TIMEOUTS"
      return 1
    fi
    args[timeout_at]=30
  fi
  builtin read "${args[@]}" || result=$?
  if ((result > 128 || result == 1)); then
    printf 'timeout %s\n' "${args[timeout_at]}" >> "$GUARD_TEST_TIMEOUTS"
    printf -v "$variable" '%s' "$prior"
    return 1
  fi
  return "$result"
}
'''


def bash32_reads(source):
    """Return a guard script whose timed reads follow Bash 3.2 semantics."""
    return source.replace('set -euo pipefail\n', 'set -euo pipefail\n' + BASH32_READ_SHIM, 1)


class GuardrailTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="ci-fast-guards-", dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.guard_calls = self.root / "guard-calls"
        self.guard_calls.mkdir()
        self.guard_counts = self.root / "guard-counts"
        self.guard_counts.mkdir()
        self.scripts = self.root / "scripts"
        make_script_groups(self.scripts)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.log = self.root / "cargo.log"
        self.metadata = self.root / "metadata.json"
        self.env = dict(os.environ, PATH=f"{self.bin}:{os.environ['PATH']}",
                        GIT_CEILING_DIRECTORIES=str(SCRATCH_ROOT),
                        GUARD_TEST_LOG=str(self.log), GUARD_TEST_METADATA=str(self.metadata),
                        GUARD_TEST_BIN=str(self.bin / "fixture-test-bin"),
                        GUARD_TEST_CALLS=str(self.guard_calls), GUARD_TEST_COUNTS=str(self.guard_counts))
        for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR",
                    "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                    "NEXTEST_SHARDS", "NEXTEST_PARTITIONS", "GUARD_TEST_NICE_ATTEMPTED",
                    "CI_SELF_TESTS", "CI_TEST_SCOPE", "CI_TEST_BASE", "GITHUB_BASE_REF",
                    "RUSTC_WORKSPACE_WRAPPER", "ORBIT_COMMAND_EVIDENCE_DIR",
                    "ORBIT_COMMAND_EVIDENCE_INVOCATION"):
            self.env.pop(key, None)
        # A caller already at the host's nice ceiling cannot be observed running
        # lower, so the fallback `nice` marks the processes it lowered. It runs
        # the real `nice`, so a refusal still fails visibly.
        self.nice_ceiling = native_nice_ceiling()
        real_nice = shutil.which("nice")
        self.assertIsNotNone(real_nice, "the priority fixtures need the host's nice")
        self.write_executable(self.bin / "nice",
                              "#!/bin/sh\nGUARD_TEST_NICE_ATTEMPTED=1\nexport GUARD_TEST_NICE_ATTEMPTED\n"
                              f"exec {shlex.quote(real_nice)} \"$@\"\n")
        # Pin the guard pool's width and ignore any host build-budget file.
        self.env.update(ORBIT_CARGO_JOBS="4", ORBIT_BUILD_BUDGET_DIR=str(self.root / "budget"))
        self.targets = self.root / "targets.json"
        self.env["GUARD_TEST_TARGETS"] = str(self.targets)
        # A miniature libtest. Without a targets file every listing reports one
        # `fixture_test`. With one (see `set_targets`) it honours target
        # selection, the positional filter and `--exact`, so a guard that drops
        # any of them lists different tests than the workflow would run.
        self.write_executable(self.bin / "fixture_libtest.py", '''import json, os

def load_targets():
    path = os.environ["GUARD_TEST_TARGETS"]
    return json.load(open(path)) if os.path.exists(path) else None

def matches(test, filters, libtest_args):
    if not filters:
        return True
    return test == filters[0] if "--exact" in libtest_args else filters[0] in test

def list_target(target, filters, libtest_args):
    return [test + ": test" for test in target["tests"] if matches(test, filters, libtest_args)]

def cargo_listing(targets, cargo_args, libtest_args):
    if targets is None:
        return ["fixture_test: test"]
    selectors, filters, index = [], [], 0
    while index < len(cargo_args):
        token = cargo_args[index]
        if token in ("--test", "--bin"):
            selectors.append((token[2:], cargo_args[index + 1]))
            index += 1
        elif token in ("--lib", "--bins"):
            selectors.append((token[2:].rstrip("s"), None))
        elif token == "-p":
            index += 1
        elif not token.startswith("-"):
            filters.append(token)
        index += 1
    lines = []
    for target in targets:
        if selectors and not any(kind == target["kind"] and name in (None, target["name"])
                                 for kind, name in selectors):
            continue
        lines += list_target(target, filters, libtest_args)
    return lines
''')
        self.write_executable(self.bin / "cargo", '''#!/usr/bin/env python3
import json, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fixture_libtest
with open(os.environ["GUARD_TEST_LOG"], "a") as log:
    log.write(json.dumps(sys.argv[1:]) + "\\n")
env_log = os.environ.get("GUARD_TEST_ENV_LOG")
if env_log:
    # Linux uses the idle class; elsewhere nice -n 19 lowers inherited priority.
    idle = getattr(os, "SCHED_IDLE", None)
    with open(env_log, "a") as log:
        log.write(json.dumps({"argv": sys.argv[1:],
                              "RUSTC_WORKSPACE_WRAPPER": os.environ.get("RUSTC_WORKSPACE_WRAPPER"),
                              "CLIPPY_ARGS": os.environ.get("CLIPPY_ARGS"),
                              "idle": idle is not None and os.sched_getscheduler(0) == idle,
                              "nice": os.getpriority(os.PRIO_PROCESS, 0),
                              "nice_attempted": os.environ.get("GUARD_TEST_NICE_ATTEMPTED") == "1"}) + "\\n")
if sys.argv[1] == "metadata":
    print(open(os.environ["GUARD_TEST_METADATA"]).read())
elif sys.argv[1] == "test" and "--message-format" in sys.argv:
    # `--no-run --message-format json`: report the test binaries of every
    # package named in the fixture metadata, the way a workspace build does.
    targets = fixture_libtest.load_targets()
    if targets is None:
        targets = [dict(name="fixture", kind="lib", binary=os.environ["GUARD_TEST_BIN"])]
    for package in json.load(open(os.environ["GUARD_TEST_METADATA"]))["packages"]:
        for target in targets:
            print(json.dumps({"reason": "compiler-artifact", "package_id": package["id"],
                              "profile": {"test": True}, "executable": target["binary"],
                              "target": {"name": target["name"], "kind": [target["kind"]]}}))
elif sys.argv[1] == "test":
    if "--doc" in sys.argv:
        raise SystemExit(int(os.environ.get("GUARD_TEST_DOC_EXIT", "0")))
    args = sys.argv[2:]
    split = args.index("--") if "--" in args else len(args)
    lines = fixture_libtest.cargo_listing(fixture_libtest.load_targets(), args[:split], args[split:])
    for line in lines:
        print(line)
    if "--list" not in sys.argv:
        print(f"test result: ok. {len(lines)} passed; 0 failed; 0 ignored; "
              "0 measured; 0 filtered out; finished in 0.00s")
''')
        # Stands in for a compiled test binary: logs its argv like the cargo
        # stub and lists the tests of the target it was built for.
        self.write_executable(self.bin / "fixture-test-bin", '''#!/usr/bin/env python3
import json, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fixture_libtest
with open(os.environ["GUARD_TEST_LOG"], "a") as log:
    log.write(json.dumps([os.path.basename(sys.argv[0])] + sys.argv[1:]) + "\\n")
targets = fixture_libtest.load_targets()
if targets is None:
    print("fixture_test: test")
else:
    target = next(t for t in targets if t["binary"].endswith(os.path.basename(sys.argv[0])))
    args = sys.argv[1:]
    filters = [a for a in args if not a.startswith("-")]
    for line in fixture_libtest.list_target(target, filters, args):
        print(line)
''')
        self.write_executable(self.bin / "rg", "#!/bin/bash\nexit 1\n")

    def write_executable(self, path, content):
        path.write_text(content)
        path.chmod(0o755)

    def set_targets(self, *targets):
        """Give the fixture package these (name, kind, tests) test targets."""
        entries = []
        for name, kind, tests in targets:
            binary = self.bin / f"fixture-test-bin-{name}"
            shutil.copy2(self.bin / "fixture-test-bin", binary)
            entries.append(dict(name=name, kind=kind, tests=tests, binary=str(binary)))
        self.targets.write_text(json.dumps(entries))

    def set_macos_step(self, command):
        workflow = self.root / ".github/workflows/ci-macos.yml"
        workflow.write_text(workflow.read_text().replace(
            "cargo test -p orbit-types fixture_test", command))

    def run_guard(self, name, *arguments, env_overrides=None, bash32_timeouts=False, grace=None):
        for call in self.guard_calls.iterdir():
            call.unlink()
        for call in self.guard_counts.iterdir():
            call.unlink()
        shutil.copy2(SCRIPTS_ROOT / script_path(name), self.scripts / script_path(name))
        if bash32_timeouts:
            script = self.scripts / script_path(name)
            script.write_text(bash32_reads(script.read_text()))
        interpreter = "python3" if name.endswith(".py") else "/bin/bash"
        overrides = dict(env_overrides or {})
        if bash32_timeouts:
            overrides["GUARD_TEST_TIMEOUTS"] = str(self.root / "timeouts")
            if grace:
                overrides["GUARD_TEST_GRACE"] = grace
        return subprocess.run([interpreter, str(self.scripts / script_path(name)), *arguments],
                              env=dict(self.env, **overrides),
                              text=True, capture_output=True)

    def partition_listing(self, archive):
        """Return the listing the partition guard proves after its one extraction.

        The guard extracts the archive once (the last cargo call logged) and
        lists every selection from that extraction's metadata."""
        *_, extract = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertEqual(extract[:-1], ["nextest", "list", "--archive-file", archive,
                                        "--workspace-remap", str(self.root), "--extract-to"])
        extracted = extract[-1]
        self.assertTrue(extracted.startswith(f"{self.root}/.orbit/tmp/"), "the guard extracts inside the checkout")
        return ["--", "cargo", "nextest", "list",
                "--binaries-metadata", f"{extracted}/target/nextest/binaries-metadata.json",
                "--cargo-metadata", f"{extracted}/target/nextest/cargo-metadata.json",
                "--workspace-remap", str(self.root), "--target-dir-remap", f"{extracted}/target"]

    def prepare_ci(self):
        source = (SCRIPTS_ROOT / "ci/ci-guardrails.sh").read_text()
        guard_dirs = "scripts|docs/standards"
        for relative in re.findall(rf'\$repo_root/((?:{guard_dirs})/[\w./-]+)', source):
            path = self.root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            self.write_executable(path,
                                  f'#!/bin/bash\nprintf "%s\\n" "$@" > "$GUARD_TEST_CALLS/{path.name}"\nprintf "call\n" >> "$GUARD_TEST_COUNTS/{path.name}.count"\n')
        # The Node guard runs this module directly, so the fixture needs an
        # empty one for `node` to load and pass.
        linkify = self.root / "plugin/hooks/mod/tests/linkify.mjs"
        linkify.parent.mkdir(parents=True, exist_ok=True)
        linkify.touch()
        shutil.copy2(SCRIPTS_ROOT / "ci/ci-guardrails.sh", self.scripts / "ci/ci-guardrails.sh")
        shutil.copy2(SCRIPTS / "ci-self-test-inputs.sh", self.scripts / "ci")
        # The hosted core route selects self-tests with the real declarations.
        shutil.copy2(SCRIPTS / "self_test_inventory.py", self.scripts / "ci")
        # The lanes take their TMPDIR from the real helper.
        shutil.copy2(SCRIPTS / "guard_scratch.py", self.scripts / "ci")
        shutil.copy2(SCRIPTS_ROOT / "ci/check-ci-macos.sh", self.scripts / "ci/check-ci-macos.sh")
        # The lint wrapper is the environment under test, not a guard.
        shutil.copy2(SCRIPTS_ROOT / "ci/with-test-build-lint.sh", self.scripts / "ci/with-test-build-lint.sh")
        source_order = self.scripts / "rust-style/check-rust-source-order.py"
        shutil.copy2(SCRIPTS_ROOT / script_path(source_order.name), source_order.with_name("source_order_under_test.py"))
        self.write_executable(source_order, '''#!/usr/bin/env python3
import os, runpy, sys
from pathlib import Path
script = Path(__file__)
if sys.argv[1:] == ["--check-baseline"]:
    (Path(os.environ["GUARD_TEST_CALLS"]) / script.name).write_text("--check-baseline\\n")
    with (Path(os.environ["GUARD_TEST_COUNTS"]) / (script.name + ".count")).open("a") as log:
        log.write("call\\n")
    raise SystemExit(0)
runpy.run_path(str(script.with_name("source_order_under_test.py")), run_name="__main__")
''')
        (self.scripts / "rust-style/rust-source-order-baseline.tsv").touch()
        # The pool sizes itself from the real budget query, so keep the real script.
        shutil.copy2(SCRIPTS_ROOT / "build-budget.py", self.scripts / "build-budget.py")
        # The full run wraps nextest in the real sampler. A stub would swallow
        # the cargo invocation the assertions below observe.
        shutil.copy2(SCRIPTS_ROOT / "build/cpu-utilisation.sh", self.scripts / "build/cpu-utilisation.sh")
        workflows = self.root / ".github/workflows"
        workflows.mkdir(parents=True, exist_ok=True)
        (self.root / "Cargo.toml").touch()
        self.metadata.write_text(json.dumps(dict(
            packages=[dict(id="path+file:///fixture/orbit-types#0.1.0", name="orbit-types",
                           targets=[dict(name="orbit_types", kind=["lib"])])])))
        (workflows / "ci-macos.yml").write_text('''on:
  workflow_dispatch:
jobs:
  test:
    steps:
      - run: cargo test -p orbit-types fixture_test
''')

    def init_ci_git(self):
        self.env.pop("CI_TEST_BASE", None)
        self.env["GIT_CEILING_DIRECTORIES"] = str(self.root.parent)
        self.git("init", "-q", "-b", "agent-main")
        self.git("config", "user.name", "Guard fixture")
        self.git("config", "user.email", "guard@example.invalid")
        (self.root / ".gitignore").write_text(".orbit/\nbin/\nguard-calls/\n*.log\n")
        self.git("add", ".")
        self.git("commit", "-qm", "fixture base")
        self.base = self.git("rev-parse", "HEAD").stdout.strip()
        self.env["CI_TEST_BASE"] = self.base
        self.git("checkout", "-q", "--detach")
        # A committed crates-only change still belongs to the candidate diff.
        self.crate_input = self.root / "crates/example/Cargo.toml"
        self.crate_input.parent.mkdir(parents=True)
        self.crate_input.write_text("# crates-only change\n")
        self.git("add", "crates")
        self.git("commit", "-qm", "crate candidate")

    def git(self, *arguments):
        result = subprocess.run(["git", "-C", str(self.root), *arguments],
                                env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result

    # Real test-* files that ci-guardrails.sh does not run as self-tests
    # (bench/manual fixtures and a data allowlist), shared with
    # check-self-test-registration.py so a dropped run_guard line cannot shrink
    # the expected set together with the actual set.
    NON_GUARD_TEST_FILES = self_test_inventory.NON_GUARD_TEST_FILES

    def assert_self_tests(self, ran, mode="--guards", changed=None):
        """Assert which self-tests ran. `changed` names the candidate's self-test
        inputs; the hosted core route runs only the suites whose declared
        inputs match them, every other route runs all of them. The static lane
        always runs offline pilot-fixture, .gitignore and Rust parser checks."""
        everything = {path.name for path in SCRIPTS_ROOT.glob("*/test-*")
                      if path.is_file() and path.suffix in (".py", ".sh")
                      and path.relative_to(SCRIPTS_ROOT).as_posix() not in self.NON_GUARD_TEST_FILES
                      and path.name != "test-qa-full-sweep.py"}
        expected = everything if ran and mode != "--guards-qa" else set()
        if ran and mode == "--guards-core" and changed is not None:
            selected = self_test_inventory.select_self_tests(changed)
            if selected is not None:
                expected = {Path(relative).name for relative in selected} & everything
        if mode == "--static":
            expected = {"test-pilot-fixtures.py", "test-gitignore-bytecode.py",
                        "test-check-source-style-diff.py"}
        actual = {path.name for path in self.guard_calls.iterdir()} & everything
        self.assertEqual(actual, expected)
        self.assertEqual((self.guard_calls / "test-qa-full-sweep.py").exists(),
                         mode != "--guards-core",
                         "the live inventory runs locally or in the dedicated QA job")
        if mode != "--guards-core":
            self.assertEqual((self.guard_calls / "test-qa-full-sweep.py").read_text().split(),
                             ["--check"] if ran else ["--check", "--static"],
                             "input selection must govern the QA fixture as well as other self-tests")

    def prepare_python_prerequisite(self):
        self.prepare_ci()
        shutil.copy2(SCRIPTS_ROOT / "ci/require-python.sh", self.scripts / "ci")
        shutil.copy2(SCRIPTS.parents[1] / "Makefile", self.root)
        # Only version/module probes are stubbed. Other Python consumers
        # (including the Cargo stub and runner cleanup) use the real interpreter.
        self.yaml_probe = self.root / "yaml-probe.log"
        self.env["GUARD_TEST_YAML_PROBE"] = str(self.yaml_probe)
        self.write_executable(self.bin / "python3", f'''#!/bin/sh
if [ "$1" = -c ]; then
  case "$2" in
    *sys.version_info*) echo 3.14.7; exit 0 ;;
    'import yaml')
      echo probe >> "$GUARD_TEST_YAML_PROBE"
      exit "$GUARD_TEST_YAML_STATUS" ;;
  esac
fi
exec {shlex.quote(sys.executable)} "$@"
''')
        self.write_executable(self.bin / "budget", '#!/bin/sh\nshift\nexec "$@"\n')
        self.init_ci_git()

    def test_fixture_trees_are_built_outside_the_checkout(self):
        """docs/standards/check.sh walks the checkout while this suite runs beside it."""
        self.assertFalse(SCRATCH_ROOT.is_relative_to(CHECKOUT), SCRATCH_ROOT)
        self.assertFalse(self.root.resolve().is_relative_to(CHECKOUT), self.root)

    def test_temporary_directory_inside_the_checkout_is_not_used_for_fixtures(self):
        """TMPDIR=$PWD/.orbit/tmp is a supported layout; it must not move the fixtures into the checkout."""
        probe = ("import importlib.util, sys\n"
                 "spec = importlib.util.spec_from_file_location('suite', sys.argv[1])\n"
                 "suite = importlib.util.module_from_spec(spec)\n"
                 "spec.loader.exec_module(suite)\n"
                 "print(suite.SCRATCH_ROOT)\n")
        result = subprocess.run(
            [sys.executable, "-c", probe, str(Path(__file__).resolve())], cwd=SCRIPTS,
            env=dict(os.environ, TMPDIR=str(CHECKOUT)), capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(Path(result.stdout.strip()).is_relative_to(CHECKOUT), result.stdout)

    def test_guard_lanes_get_a_temporary_directory_outside_the_checkout(self):
        """docs/standards/check.sh walks the checkout beside every lane, so TMPDIR must not point into it."""
        self.prepare_ci()
        inside = self.root / ".orbit/tmp"
        inside.mkdir(parents=True)
        # One guard from the pool, one from the exclusive lane, and the waiting one.
        members = ("architecture/check-stability.sh", "ci/test-ci-await-jobs.py", "ci/test-ci-download-verified.py")
        for member in members:
            self.write_executable(self.scripts / member,
                                  '#!/bin/sh\nprintf "%s" "$TMPDIR" > "$GUARD_TEST_CALLS/${0##*/}"\n')
        result = self.run_guard("ci-guardrails.sh", "--guards", env_overrides={"TMPDIR": str(inside)})
        self.assertEqual(result.returncode, 0, result.stderr)
        for member in members:
            with self.subTest(member=member):
                used = Path((self.guard_calls / Path(member).name).read_text())
                self.assertTrue(used.is_absolute(), used)
                self.assertFalse(used.is_relative_to(self.root.resolve()), used)

    def test_selected_yaml_prerequisite_stops_before_cargo_and_guards(self):
        """Missing PyYAML must refuse before work, not skip mandatory fixtures."""
        self.prepare_python_prerequisite()
        (self.scripts / "changed-input.sh").touch()
        commands = (("make", "ci-fast", f"BUILD_BUDGET={self.bin / 'budget'}"),
                    ("/bin/bash", str(self.scripts / "ci/ci-guardrails.sh"), "--fast"),
                    ("/bin/bash", str(self.scripts / "ci/ci-guardrails.sh")))
        for command in commands:
            for available in (False, True):
                with self.subTest(command=command, yaml=available):
                    self.log.unlink(missing_ok=True)
                    self.yaml_probe.unlink(missing_ok=True)
                    for call in self.guard_calls.iterdir():
                        call.unlink()
                    result = subprocess.run(
                        command, cwd=self.root, text=True, capture_output=True,
                        env=dict(self.env, GUARD_TEST_YAML_STATUS="0" if available else "1"))
                    self.assertEqual(result.returncode == 0, available, result.stderr)
                    if available:
                        self.assertTrue(self.yaml_probe.exists())
                        self.assert_self_tests(True)
                        self.assertTrue((self.guard_calls / "test-ci-download-verified.py").exists())
                    else:
                        self.assertIn("PyYAML", result.stderr)
                        self.assertIn(f"python3 3.14.7 at {self.bin}/python3", result.stderr)
                        self.assertIn("-m pip install PyYAML", result.stderr)
                        self.assertIn("venv", result.stderr)
                        self.assertFalse(self.log.exists(), "Cargo ran before YAML preflight")
                        self.assertEqual(list(self.guard_calls.iterdir()), [],
                                         "a guard/fixture ran before YAML preflight")
                        self.assertNotIn("SKIPPED", result.stdout)

    def test_crates_only_guard_modes_check_yaml_before_the_body_history_generator(self):
        """The body-history generator runs for crates-only changes, so every guard
        mode checks PyYAML before Cargo or any guard starts. The static lane still
        runs the pilot-fixture and .gitignore checks; other self-tests stay unselected.
        --guards-core is the hosted CI guardrails route."""
        self.prepare_python_prerequisite()
        invocations = (
            ("--fast", {}),
            ("--static", {}),
            ("--guards-core", {"CI_SELF_TESTS": "changed"}),
        )
        history_check = self.guard_calls / "update-auto-task-body-history.py"
        for mode, overrides in invocations:
            for available in (False, True):
                with self.subTest(mode=mode, yaml=available):
                    self.log.unlink(missing_ok=True)
                    self.yaml_probe.unlink(missing_ok=True)
                    yaml_status = "0" if available else "1"
                    result = self.run_guard(
                        "ci-guardrails.sh", mode,
                        env_overrides=dict(overrides, GUARD_TEST_YAML_STATUS=yaml_status))
                    self.assertTrue(self.yaml_probe.exists(), "the YAML preflight did not run")
                    if available:
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertEqual(history_check.read_text().split(), ["--check"],
                                         "the body-history check did not run")
                        self.assert_self_tests(False, mode=mode)
                        if mode == "--static":
                            self.assertEqual(
                                [line for line in result.stdout.splitlines()
                                 if "other self-tests were not run" in line],
                                ["ci-guardrails: other self-tests were not run; "
                                 "they run in make ci-fast and full CI"])
                            self.assertNotIn("SKIPPED ", result.stdout)
                        else:
                            self.assertNotIn("other self-tests were not run", result.stdout)
                    else:
                        self.assertNotEqual(result.returncode, 0, result.stdout)
                        self.assertIn("PyYAML", result.stderr)
                        self.assertIn(f"python3 3.14.7 at {self.bin}/python3", result.stderr)
                        self.assertIn("-m pip install PyYAML", result.stderr)
                        self.assertFalse(self.log.exists(), "Cargo ran before YAML preflight")
                        self.assertEqual(list(self.guard_calls.iterdir()), [],
                                         "a guard ran before YAML preflight")

    def test_fast_crates_only_skips_self_tests_for_explicit_and_merge_bases(self):
        self.prepare_ci()
        self.init_ci_git()
        # Include unstaged and untracked crates paths as well as the commit.
        self.crate_input.write_text("# unstaged\n")
        (self.crate_input.parent / "untracked.rs").touch()
        for explicit in (True, False):
            with self.subTest(explicit=explicit):
                if not explicit:
                    self.env.pop("CI_TEST_BASE")
                result = self.run_guard("ci-guardrails.sh", "--fast")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assert_self_tests(False)

    def test_fast_selects_from_the_fork_point_when_the_base_moved(self):
        """The delivery base can advance past the fork point while a pull request
        is open. Commits that landed on it after the fork are not this change's
        inputs: a change that touches no self-test input runs none, and a
        self-test input the change touches itself still runs every one."""
        self.prepare_ci()
        self.init_ci_git()
        candidate = self.git("rev-parse", "HEAD").stdout.strip()
        # A self-test input lands on the base after the fork point.
        self.git("checkout", "-q", self.base)
        (self.scripts / "new-guard.sh").write_text("# landed on the base after the fork\n")
        self.git("add", "scripts")
        self.git("commit", "-qm", "landed on the base")
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        self.git("checkout", "-q", candidate)
        self.assertFalse((self.scripts / "new-guard.sh").exists())
        for mode, overrides in (("--fast", {}), ("--guards", {"CI_SELF_TESTS": "changed"}),
                                ("--guards-core", {"CI_SELF_TESTS": "changed"})):
            with self.subTest(mode=mode):
                result = self.run_guard("ci-guardrails.sh", mode, env_overrides=overrides)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assert_self_tests(False, mode)
        # The change's own self-test input is selected from the fork point.
        (self.scripts / "own-guard.sh").write_text("# this change's own self-test input\n")
        result = self.run_guard("ci-guardrails.sh", "--fast")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(True)

    def test_base_without_a_merge_base_runs_every_self_test(self):
        self.prepare_ci()
        self.init_ci_git()
        empty_tree = self.git("hash-object", "-w", "-t", "tree", os.devnull).stdout.strip()
        self.env["CI_TEST_BASE"] = self.git("commit-tree", empty_tree, "-m", "unrelated history").stdout.strip()
        result = self.run_guard("ci-guardrails.sh", "--fast")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(True)
        self.assertIn("cannot resolve changed inputs; running all self-tests", result.stderr)

    def test_fast_changed_inputs_run_every_self_test(self):
        paths = (
            "scripts/new-guard.sh", ".github/new.yml", "Makefile",
            "rust-toolchain.toml", "rustfmt.toml", "desktop/rustfmt.toml", "clippy.toml",
            ".config/nextest.toml",
            "crates/orbit-engine/tests/engine/pr_landing/infrastructure/fixtures/legacy-codeql.yml",
            "install.sh", "RELEASING.md",
            "plugin/new.json", ".cargo/config.toml", "scripts/pilot-fixtures/cases.yaml",
            "crates/orbit-core/assets/activities/task_pilot.yaml",
            "docs/design/task-pilot/specs/instruction-core.md",
        )
        # Classify every path independently in one shell, then use the full
        # guard to prove each Git input source reaches the same selection.
        classify = """source "$1"
shift
for path do
    if is_self_test_input "$path"; then
        printf 'selected\n'
    else
        printf 'ignored\n'
    fi
done
"""
        result = subprocess.run(
            ["/bin/bash", "-ec", classify, "classify",
             str(SCRIPTS / "ci-self-test-inputs.sh"), *paths],
            env=self.env, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        selections = result.stdout.splitlines()
        self.assertEqual(len(selections), len(paths), result.stdout)
        for path, selection in zip(paths, selections, strict=True):
            with self.subTest(path=path):
                self.assertEqual(selection, "selected")

        self.prepare_ci()
        self.init_ci_git()
        (self.root / paths[0]).write_text("# untracked guard input\n")
        result = self.run_guard("ci-guardrails.sh", "--fast")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(True)
        self.assertTrue((self.guard_calls / "test-pilot-fixtures.py").is_file())
        (self.root / paths[0]).unlink()
        # Test the tracked path query independently of untracked inputs.
        target = self.scripts / "build/test-build-budget.sh"
        target.write_text(target.read_text() + "# changed\n")
        self.git("add", "scripts")
        result = self.run_guard("ci-guardrails.sh", "--fast")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(True)
        self.git("commit", "-qm", "script change")
        result = self.run_guard("ci-guardrails.sh", "--fast")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(True)

    def test_release_runbook_change_runs_release_fixture_in_hosted_and_local_routes(self):
        """RB-15 is an input to the release fixture in both changed-input routes."""
        self.prepare_ci()
        runbook = self.root / "docs/runbooks/RB-15-release.md"
        runbook.parent.mkdir(parents=True)
        runbook.write_text("release runbook fixture input\n")
        self.init_ci_git()

        # Compare only the runbook edit; the fixture's committed crates-only
        # candidate is the selected delivery base for both invocations.
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        runbook.write_text("updated release runbook fixture input\n")

        for mode, overrides in (("--guards-core", {"CI_SELF_TESTS": "changed"}),
                                ("--fast", {})):
            with self.subTest(mode=mode):
                result = self.run_guard("ci-guardrails.sh", mode,
                                        env_overrides=overrides)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                release_fixture = self.guard_calls / "test-release-promotion.py"
                self.assertTrue(release_fixture.exists(),
                                f"{mode} did not invoke the selected release fixture")
                self.assertEqual(release_fixture.read_text(), "\n")
                self.assertEqual((self.guard_counts / "test-release-promotion.py.count")
                                 .read_text().splitlines(), ["call"])
                self.assert_self_tests(True, mode=mode, changed=["docs/runbooks/RB-15-release.md"])

    def test_root_gitignore_change_runs_gitignore_fixture_in_hosted_and_local_routes(self):
        """A root .gitignore-only change selects and runs the dotenv/bytecode fixture."""
        self.prepare_ci()
        self.init_ci_git()

        # Compare only the .gitignore edit; the fixture's committed crates-only
        # candidate is the selected delivery base for both invocations.
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        gitignore = self.root / ".gitignore"
        gitignore.write_text(gitignore.read_text() + ".env\n")

        for mode, overrides in (("--guards-core", {"CI_SELF_TESTS": "changed"}),
                                ("--fast", {})):
            with self.subTest(mode=mode):
                result = self.run_guard("ci-guardrails.sh", mode,
                                        env_overrides=overrides)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                gitignore_fixture = self.guard_calls / "test-gitignore-bytecode.py"
                self.assertTrue(gitignore_fixture.exists(),
                                f"{mode} did not invoke the selected .gitignore fixture")
                self.assertEqual(gitignore_fixture.read_text(), "\n")
                self.assertEqual((self.guard_counts / "test-gitignore-bytecode.py.count")
                                 .read_text().splitlines(), ["call"])
                self.assert_self_tests(True, mode=mode, changed=[".gitignore"])

    def test_only_a_promotion_pull_request_moves_the_release_diff_guards_off_main(self):
        """A promoted release tag already passed on agent-main, so against main the two
        diff guards would judge the whole release again. Every other pull request into
        main, hotfixes included, keeps its base, and every other guard runs either way."""
        self.prepare_ci()
        promoting = ("check-source-style-diff.py", "check-removed-code-identifiers.py")
        guards = [self.scripts / script_path(name)
                  for name in (*promoting, "check-removed-dashboard-labels.py")]
        for guard in guards:
            self.write_executable(
                guard, f'#!/bin/bash\nprintf "%s" "$CI_TEST_BASE" > "$GUARD_TEST_CALLS/{guard.name}"\n')
        self.init_ci_git()

        def commit(parent, message):
            return self.git("commit-tree", f"{parent}^{{tree}}", "-p", parent, "-m", message).stdout.strip()

        release = self.git("rev-parse", "HEAD").stdout.strip()
        marked = commit(release, "marked, not released")
        unreleased = commit(marked, "after the tags")
        self.git("update-ref", "refs/remotes/origin/agent-main", unreleased)
        main = commit(self.base, "previous promotion")
        hotfix = commit(main, "hotfix")
        self.git("tag", "-a", "v1.2.3", "-m", "release", release)
        self.git("tag", "checkpoint", marked)
        self.git("tag", "-a", "v1.2.4", "-m", "hotfix release", hotfix)

        def run(mode, head, base_ref):
            self.git("checkout", "-q", "--detach", head)
            result = self.run_guard(
                "ci-guardrails.sh", mode,
                env_overrides={"CI_TEST_BASE": main, "CI_SELF_TESTS": "changed",
                               "GITHUB_BASE_REF": base_ref})
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            bases = {guard.name: (self.guard_calls / guard.name).read_text() for guard in guards}
            return bases, {call.name for call in self.guard_calls.iterdir()}, result.stdout

        cases = (
            ("release tag on agent-main", release, "main", True),
            ("release tag, pull request into agent-main", release, "agent-main", False),
            ("release tag, not a pull request", release, "", False),
            ("untagged agent-main commit", unreleased, "main", False),
            ("agent-main commit with another tag", marked, "main", False),
            ("tagged hotfix off agent-main", hotfix, "main", False),
        )
        for mode in ("--guards-core", "--static"):
            for name, head, base_ref, promoted in cases:
                with self.subTest(mode=mode, case=name):
                    bases, ran, output = run(mode, head, base_ref)
                    expected = dict.fromkeys(bases, main)
                    if promoted:
                        expected.update(dict.fromkeys(promoting, head))
                    self.assertEqual(bases, expected)
                    self.assertEqual("promotes v1.2.3" in output, promoted, output)
                    if promoted:
                        self.assertEqual(ran, run(mode, head, "")[1])

    def test_fast_deleted_and_renamed_inputs_run_self_tests(self):
        self.prepare_ci()
        self.init_ci_git()
        target = self.scripts / "fixture-input.txt"
        target.touch()
        self.git("add", "scripts")
        self.git("commit", "-qm", "tracked input")
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        target.rename(self.crate_input.parent / "moved-input.txt")
        result = self.run_guard("ci-guardrails.sh", "--fast")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(True)

    def test_pull_request_guards_select_self_tests_by_their_inputs(self):
        """The CI guardrails job on a pull request (CI_SELF_TESTS=changed)
        selects self-tests as --fast does; a push runs every one. The QA
        sweep's inventory check always runs, its fixture self-test only with
        the others."""
        self.prepare_ci()
        self.init_ci_git()
        modes = ("--guards", "--guards-core", "--guards-qa")
        for mode in modes:
            result = self.run_guard("ci-guardrails.sh", mode, env_overrides={"CI_SELF_TESTS": "changed"})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assert_self_tests(False, mode)
            if mode != "--guards-core":
                self.assertEqual((self.guard_calls / "test-qa-full-sweep.py").read_text().split(), ["--check", "--static"])
            result = self.run_guard("ci-guardrails.sh", mode, env_overrides={"CI_SELF_TESTS": "all"})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assert_self_tests(True, mode)
        target = self.root / "scripts/new-guard.sh"
        target.write_text("# changed self-test input\n")
        for mode in modes:
            result = self.run_guard("ci-guardrails.sh", mode, env_overrides={"CI_SELF_TESTS": "changed"})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assert_self_tests(True, mode, changed=["scripts/new-guard.sh"])
            if mode != "--guards-core":
                self.assertEqual((self.guard_calls / "test-qa-full-sweep.py").read_text().split(), ["--check"])
        target.unlink()
        with (self.scripts / "architecture/check-dependency-direction.sh").open("a") as guard:
            guard.write("\n# changed guard input\n")
        result = self.run_guard("ci-guardrails.sh", "--guards-core", env_overrides={"CI_SELF_TESTS": "changed"})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(True, "--guards-core", changed=["scripts/architecture/check-dependency-direction.sh"])
        self.assertTrue((self.guard_calls / "test-check-dependency-direction.py").exists())

    def test_dashboard_allowlist_selects_core_owner_and_preserves_fallback(self):
        self.prepare_ci()
        self.init_ci_git()
        target = self.scripts / "docs/removed-dashboard-labels-allowlist.json"
        target.write_text("[]\n")
        for mode in ("--guards-core", "--guards-qa", "--guards"):
            result = self.run_guard("ci-guardrails.sh", mode, env_overrides={"CI_SELF_TESTS": "changed"})
            self.assertEqual(result.returncode, 0, result.stderr)
            if mode == "--guards-core":
                self.assertTrue((self.guard_calls / "test-ci-fast-guards.py").exists())
                self.assertTrue((self.guard_calls / "check-removed-dashboard-labels.py").exists())
                self.assertFalse((self.guard_calls / "test-check-dependency-direction.py").exists())
            else:
                self.assert_self_tests(True, mode)
        (self.scripts / "other-input").touch()
        result = self.run_guard("ci-guardrails.sh", "--guards-core", env_overrides={"CI_SELF_TESTS": "changed"})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(True, "--guards-core", changed=["scripts/other-input"])
        (self.scripts / "other-input").unlink()
        result = self.run_guard("ci-guardrails.sh", "--guards-core", env_overrides={"CI_SELF_TESTS": "all"})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(True, "--guards-core")

    def test_unit_test_baseline_alone_selects_no_self_test_and_keeps_its_guard(self):
        """On the hosted core and QA routes, a change to the unit-test baseline
        (with Rust files) runs the always-run inventory check and no self-test;
        the QA fixture runs its inventory check only. Another self-test input
        in the same change selects its readers, and unsplit --guards
        keeps the conservative route for the baseline alone."""
        self.prepare_ci()
        self.init_ci_git()
        (self.scripts / "test-guards/unit-test-baseline.json").write_text("{}\n")
        crate = self.root / "crates/example/src/lib.rs"
        crate.parent.mkdir(parents=True, exist_ok=True)
        crate.write_text("// crate-only change\n")
        result = self.run_guard("ci-guardrails.sh", "--guards-core", env_overrides={"CI_SELF_TESTS": "changed"})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(False, "--guards-core")
        inventory = (self.guard_calls / "unit-test-inventory.py").read_text().split()
        self.assertEqual(inventory[0], "--check")
        self.assertTrue(inventory[1].endswith("scripts/test-guards/unit-test-baseline.json"), inventory)
        result = self.run_guard("ci-guardrails.sh", "--guards-qa", env_overrides={"CI_SELF_TESTS": "changed"})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(False, "--guards-qa")
        result = self.run_guard("ci-guardrails.sh", "--guards", env_overrides={"CI_SELF_TESTS": "changed"})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(True, "--guards")
        self.assertEqual((self.guard_calls / "test-qa-full-sweep.py").read_text().split(), ["--check"])
        result = self.run_guard("ci-guardrails.sh", "--fast")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(True, "--fast")
        result = self.run_guard("ci-guardrails.sh", "--guards-core", env_overrides={"CI_SELF_TESTS": "all"})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(True, "--guards-core")
        # Another self-test input in the same change selects its readers.
        (self.scripts / "other-input").touch()
        for mode in ("--guards-core", "--guards-qa"):
            with self.subTest(mode=mode, mixed=True):
                result = self.run_guard("ci-guardrails.sh", mode, env_overrides={"CI_SELF_TESTS": "changed"})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assert_self_tests(True, mode, changed=["scripts/other-input"])

    def test_server_json_and_release_readiness_manifest_select_self_tests(self):
        """PR-mode runs the self-tests that read these inputs.

        server.json feeds the QA npm fixture, so the sweep runs full --check.
        The release-readiness manifest, release-prep example and RELEASING.md
        feed the adapter self-test.
        """
        self.prepare_ci()
        self.init_ci_git()
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        for path in ("server.json",
                     "docs/development/examples/release-readiness/scripts/release-readiness.yaml",
                     "docs/development/examples/release-readiness/auto_tasks/release-prep.yaml",
                     "RELEASING.md"):
            target = self.root / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text("# changed input\n")
            for flag, env in (("--fast", None),
                              ("--guards", {"CI_SELF_TESTS": "changed"}),
                              ("--guards-core", {"CI_SELF_TESTS": "changed"}),
                              ("--guards-qa", {"CI_SELF_TESTS": "changed"})):
                with self.subTest(path=path, flag=flag):
                    result = self.run_guard("ci-guardrails.sh", flag, env_overrides=env)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assert_self_tests(True, flag, changed=[path])
                    if flag != "--guards-qa":
                        self.assertTrue(
                            (self.guard_calls / "test-release-readiness-adapter.py").exists())
            target.unlink()

    def test_vendored_standards_inputs_select_self_tests_and_ordinary_docs_do_not(self):
        """A docs/standards, AGENTS.md or CLAUDE.md-only edit runs the self-tests."""
        self.prepare_ci()
        self.init_ci_git()
        # The crate commit is the base, so the only candidate input is the file below.
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        ordinary = self.root / "docs/guide.md"
        ordinary.parent.mkdir(parents=True, exist_ok=True)
        ordinary.write_text("# guide\n")
        for flag, env in (("--fast", None), ("--guards", {"CI_SELF_TESTS": "changed"}),
                          ("--guards-core", {"CI_SELF_TESTS": "changed"}),
                          ("--guards-qa", {"CI_SELF_TESTS": "changed"})):
            with self.subTest(path="docs/guide.md", flag=flag):
                result = self.run_guard("ci-guardrails.sh", flag, env_overrides=env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assert_self_tests(False, flag)
        ordinary.unlink()
        # The reported reproduction touches only docs/standards/check.sh.
        check = self.root / "docs/standards/check.sh"
        original = check.read_text()
        check.write_text(original + "# changed input\n")
        for flag, env in (("--fast", None), ("--guards", {"CI_SELF_TESTS": "changed"}),
                          ("--guards-core", {"CI_SELF_TESTS": "changed"}),
                          ("--guards-qa", {"CI_SELF_TESTS": "changed"})):
            with self.subTest(path="docs/standards/check.sh", flag=flag):
                result = self.run_guard("ci-guardrails.sh", flag, env_overrides=env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assert_self_tests(True, flag, changed=["docs/standards/check.sh"])
                if flag == "--guards-core":
                    # The vendored-standards fixture lives in this suite.
                    self.assertTrue((self.guard_calls / "test-ci-fast-guards.py").exists())
        check.write_text(original)
        for path in ("docs/standards/STD-99-test/STD-99.md", "AGENTS.md", "CLAUDE.md"):
            target = self.root / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text("# changed input\n")
            for flag, env in (("--fast", None), ("--guards", {"CI_SELF_TESTS": "changed"}),
                          ("--guards-core", {"CI_SELF_TESTS": "changed"}),
                          ("--guards-qa", {"CI_SELF_TESTS": "changed"})):
                with self.subTest(path=path, flag=flag):
                    result = self.run_guard("ci-guardrails.sh", flag, env_overrides=env)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assert_self_tests(True, flag, changed=[path])
                    if flag == "--guards-core":
                        self.assertTrue((self.guard_calls / "test-ci-fast-guards.py").exists())
            target.unlink()

    def test_unresolvable_base_runs_every_self_test(self):
        self.prepare_ci()
        self.init_ci_git()
        self.env["CI_TEST_BASE"] = "missing-delivery-base"
        for mode, overrides in (("--fast", {}), ("--guards-core", {"CI_SELF_TESTS": "changed"})):
            with self.subTest(mode=mode):
                result = self.run_guard("ci-guardrails.sh", mode, env_overrides=overrides)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assert_self_tests(True, mode)
                self.assertIn("cannot resolve changed inputs; running all self-tests", result.stderr)

    def test_core_route_runs_only_self_tests_whose_declared_inputs_changed(self):
        """The hosted core route narrows to the readers of each changed input;
        local --guards and --fast still run every self-test for the same change,
        and repository guards run either way."""
        self.prepare_ci()
        self.init_ci_git()
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        changed = {
            ".github/workflows/ci.yml": ("test-pr-state-workflows.py", "test-ci-download-verified.py"),
            "plugin/skills/orbit/references/tool-surface-decisions-acts.md":
                ("test-validate-agent-plugin.sh", "test-validate-codex-plugin.sh"),
        }
        for path, readers in changed.items():
            target = self.root / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text("# comment-only edit\n")
            with self.subTest(path=path, mode="--guards-core"):
                result = self.run_guard("ci-guardrails.sh", "--guards-core",
                                        env_overrides={"CI_SELF_TESTS": "changed"})
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assert_self_tests(True, "--guards-core", changed=[path])
                for reader in (*readers, "test-ci-fast-guards.py"):
                    self.assertTrue((self.guard_calls / reader).exists(), reader)
                self.assertFalse((self.guard_calls / "test-check-dependency-direction.py").exists())
                self.assertIn("ci-guardrails: SKIPPED test-check-dependency-direction.py "
                              "(declared inputs unchanged)", result.stdout)
                self.assertNotIn("SKIPPED test-ci-fast-guards.py", result.stdout)
                # Repository guards are never selected away.
                for guard in ("check-workflow-yaml.py", "check-self-test-registration.py",
                              "update-auto-task-body-history.py"):
                    self.assertTrue((self.guard_calls / guard).exists(), guard)
            for mode, overrides in (("--guards", {"CI_SELF_TESTS": "changed"}), ("--fast", {})):
                with self.subTest(path=path, mode=mode):
                    result = self.run_guard("ci-guardrails.sh", mode, env_overrides=overrides)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assert_self_tests(True, mode)
                    self.assertNotIn("declared inputs unchanged", result.stdout)
            target.unlink()

    def test_core_route_runs_every_self_test_for_unclaimed_inputs_and_undeclared_suites(self):
        """A self-test input no declaration claims, or a guarded suite without
        a declaration, fails open to every self-test."""
        self.prepare_ci()
        self.init_ci_git()
        unclaimed = self.root / ".github/CODEOWNERS"
        unclaimed.write_text("* @fixture\n")
        result = self.run_guard("ci-guardrails.sh", "--guards-core",
                                env_overrides={"CI_SELF_TESTS": "changed"})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assert_self_tests(True, "--guards-core")
        self.assertIn("has no input declaration; running all self-tests", result.stdout)
        unclaimed.unlink()
        # Commit an undeclared suite into the base so the only change is a
        # workflow edit whose readers are declared.
        self.write_executable(self.scripts / "qa/test-undeclared.py", "#!/usr/bin/env python3\n")
        self.git("add", "scripts")
        self.git("commit", "-qm", "undeclared suite")
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        (self.root / ".github/workflows/ci.yml").write_text("# comment-only edit\n")
        result = self.run_guard("ci-guardrails.sh", "--guards-core",
                                env_overrides={"CI_SELF_TESTS": "changed"})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assert_self_tests(True, "--guards-core")
        self.assertIn("has no input declaration; running all self-tests", result.stdout)
        self.assertNotIn("declared inputs unchanged", result.stdout)

    def test_full_ci_runs_every_self_test_on_crates_only_diff(self):
        self.prepare_ci()
        # The last pool member holds so a pool that outlived the builds would
        # still be running when nextest starts.
        self.write_executable(self.scripts / "build/test-cpu-utilisation.py", '''#!/usr/bin/env python3
import json, os, time
time.sleep(0.5)
with open(os.environ["GUARD_TEST_LOG"], "a") as log:
    log.write(json.dumps(["guard-end", "test-cpu-utilisation.py"]) + "\\n")
open(os.path.join(os.environ["GUARD_TEST_CALLS"], "test-cpu-utilisation.py"), "w").close()
''')
        # The exclusive lane's last suite holds too, so a lane that outlived
        # the builds would still be running when nextest starts.
        self.write_executable(self.scripts / "build/test-compiler-cache-namespaces.sh", '''#!/usr/bin/env python3
import json, os, time
time.sleep(0.5)
with open(os.environ["GUARD_TEST_LOG"], "a") as log:
    log.write(json.dumps(["guard-end", "test-compiler-cache-namespaces.sh"]) + "\\n")
open(os.path.join(os.environ["GUARD_TEST_CALLS"], "test-compiler-cache-namespaces.sh"), "w").close()
''')
        self.init_ci_git()
        result = self.run_guard("ci-guardrails.sh")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(True)
        phases = re.findall(r"ci-guardrails-phase: (\S+) wall_seconds=\d+ exit=(\d+)", result.stderr)
        self.assertIn(("clippy-production", "0"), phases)
        self.assertNotIn("clippy-all-targets", [name for name, _exit in phases])
        self.assertIn(("workspace-tests", "0"), phases)
        self.assertIn(("repository-guards", "0"), phases)
        self.assertRegex(
            result.stderr,
            r"cpu-util: label=nextest (busy_pct=\d+\.\d+ idle_pct=\d+\.\d+ "
            r"iowait_pct=\d+\.\d+|unavailable=(unchanged|decreased|proc_stat))",
        )
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        production_clippy = ["check", "--workspace", "--lib", "--bins", "--message-format=json"]
        self.assertIn(production_clippy, calls)
        self.assertFalse(any("--all-targets" in call for call in calls))
        listing = ["nextest", "list", "--list-type", "binaries-only", "--message-format", "json",
                   "--workspace", "--bins", "--tests"]
        self.assertIn(listing, calls)
        runs = [call for call in calls if call[:2] == ["nextest", "run"]]
        self.assertEqual(len(runs), 1, calls)
        run = runs[0]
        self.assertEqual(run[:7], ["nextest", "run", "--profile", "ci", "--no-fail-fast",
                                   "--success-output", "immediate"])
        # nextest runs the listed binaries instead of building its own set.
        self.assertIn("--binaries-metadata", run)
        self.assertIn("--cargo-metadata", run)
        # Repository guards never share the host with the workspace suites:
        # the last pool member and the last exclusive suite end before nextest
        # starts. The production clippy and documentation chain starts
        # after the listing.
        self.assertLess(calls.index(["guard-end", "test-cpu-utilisation.py"]), calls.index(run), calls)
        self.assertLess(calls.index(["guard-end", "test-compiler-cache-namespaces.sh"]),
                        calls.index(run), calls)
        clippy = calls.index(production_clippy)
        self.assertLess(calls.index(listing), clippy, calls)
        self.assertLess(clippy, calls.index(["doc", "--no-deps", "--workspace", "--message-format=json"]), calls)
        self.assertIn(("documentation", "0"), phases)
        self.assertFalse(any("--doc" in call for call in calls), calls)
        # A background check failure must keep its status and timing in the
        # final diagnostic tail, and the chain's later phases still report.
        original = (self.bin / "cargo").read_text()
        (self.bin / "cargo").write_text(original.replace(
            'if sys.argv[1] == "metadata":',
            'if sys.argv[1] == "check":\n    raise SystemExit(23)\n'
            'if sys.argv[1] == "metadata":'))
        self.log.write_text("")
        result = self.run_guard("ci-guardrails.sh")
        self.assertEqual(result.returncode, 23, result.stderr)
        self.assertRegex(result.stderr, r"ci-guardrails-phase: clippy-production wall_seconds=\d+ exit=23")
        phases = re.findall(r"ci-guardrails-phase: (\S+) wall_seconds=\d+ exit=(\d+)", result.stderr)
        self.assertIn(("documentation", "0"), phases)
        # A failed test build must keep its status and must not be followed by
        # tests.
        (self.bin / "cargo").write_text(original.replace(
            'if sys.argv[1] == "metadata":',
            'if sys.argv[1] == "test" and "--no-run" in sys.argv:\n    raise SystemExit(29)\n'
            'if sys.argv[1] == "metadata":'))
        self.log.write_text("")
        result = self.run_guard("ci-guardrails.sh")
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertRegex(result.stderr,
                         r"ci-guardrails-phase: workflow-test-list-build wall_seconds=\d+ exit=[1-9]")
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertFalse(any(call[:2] == ["nextest", "run"] for call in calls))

    def test_parallel_guards_rendezvous_and_all_failures_are_named(self):
        self.prepare_ci()
        pipes = [self.root / "left.fifo", self.root / "right.fifo"]
        for pipe in pipes:
            os.mkfifo(pipe)
        for index, name in enumerate(("check-orphan-modules.sh", "check-doc-links.py")):
            self.write_executable(self.scripts / script_path(name), f'''#!/usr/bin/env python3
import os, select
incoming = os.open({str(pipes[index])!r}, os.O_RDWR | os.O_NONBLOCK)
outgoing = os.open({str(pipes[1-index])!r}, os.O_RDWR | os.O_NONBLOCK)
os.write(outgoing, b"ready")
assert select.select([incoming], [], [], 10)[0], "guards did not overlap"
assert os.read(incoming, 5) == b"ready"
raise SystemExit({17+index})
''')
        # The two rendezvous guards are six launches apart, so both stay in flight only
        # when the pool holds at least six at once; eight keeps the batch the test always had.
        result = self.run_guard("ci-guardrails.sh", "--fast", env_overrides={"ORBIT_CARGO_JOBS": "8"})
        self.assertEqual(result.returncode, 17, result.stderr)
        for name in ("check-orphan-modules.sh", "check-doc-links.py"):
            self.assertIn(f"FAILED {name}", result.stderr)
            self.assertRegex(result.stderr, rf"ci-guardrails: {re.escape(name)} [0-9.]+ s")
        self.assertTrue((self.guard_calls / "test-cross-revision-check.sh").exists(),
                        "a failing guard must not leave remaining children unjoined")

    def write_overlapping_member(self, name, events, outgoing, incoming, hold=0):
        # A pool member announces itself on its outgoing pipe and blocks until its
        # partner does the same, so the pair can finish only while both are running.
        self.write_executable(self.scripts / script_path(name), f'''#!/usr/bin/env python3
import os, select, time
def log(event):
    with open({str(events)!r}, "a") as stream:
        stream.write(event + "\\n")
log("start {name}")
incoming_fd = os.open({str(incoming)!r}, os.O_RDWR | os.O_NONBLOCK)
outgoing_fd = os.open({str(outgoing)!r}, os.O_RDWR | os.O_NONBLOCK)
os.write(outgoing_fd, b"ready")
assert select.select([incoming_fd], [], [], 10)[0], "pool members did not overlap"
assert os.read(incoming_fd, 5) == b"ready"
time.sleep({hold})
log("end {name}")
''')

    def write_event_stub(self, name, events, hold=0):
        self.write_executable(self.scripts / script_path(name),
                              f'#!/bin/sh\nprintf "start {name}\\n" >> "{events}"\n'
                              f'sleep {hold}\n'
                              f'printf "end {name}\\n" >> "{events}"\n')

    def assert_runs_lowered(self, row, foreground):
        """Assert a logged cargo call ran below the foreground's priority.

        Linux's idle class or a higher nice value shows it directly. A
        foreground already at the host's nice ceiling cannot be outranked, so
        there the call must sit at that ceiling and have gone through the
        fallback `nice` that the foreground did not."""
        if row["idle"] and not foreground["idle"]:
            return
        if foreground["nice"] < self.nice_ceiling:
            self.assertGreater(row["nice"], foreground["nice"], (row, foreground))
            return
        self.assertEqual(row["nice"], self.nice_ceiling, (row, foreground))
        self.assertTrue(row["nice_attempted"] and not foreground["nice_attempted"], (row, foreground))

    def write_priority_stub(self, name, priorities, events=None, hold=0):
        # Records whether the guard runs lowered: in Linux's idle class, or else
        # at a higher nice value than this test process. A caller already at the
        # nice ceiling cannot go higher, so there the fallback `nice` must have run.
        caller = os.getpriority(os.PRIO_PROCESS, 0)
        self.write_executable(self.scripts / script_path(name), f'''#!/usr/bin/env python3
import json, os, time
def log(event):
    if {str(events) if events else ""!r}:
        with open({str(events)!r}, "a") as stream:
            stream.write(event + "\\n")
log("start {name}")
idle = getattr(os, "SCHED_IDLE", None)
nice = os.getpriority(os.PRIO_PROCESS, 0)
lowered = ((idle is not None and os.sched_getscheduler(0) == idle)
           or nice > {caller}
           or ({caller} == {self.nice_ceiling} == nice
               and os.environ.get("GUARD_TEST_NICE_ATTEMPTED") == "1"))
with open({str(priorities)!r}, "a") as stream:
    stream.write(json.dumps([{name!r}, lowered]) + "\\n")
time.sleep({hold})
log("end {name}")
''')

    def test_pool_and_exclusive_self_test_failures_are_named_and_fail_the_job(self):
        self.prepare_ci()
        self.write_executable(self.scripts / "release/test-release-workflow.py", "#!/bin/sh\nexit 19\n")
        self.write_executable(self.scripts / "build/test-build-budget.sh", "#!/bin/sh\nexit 21\n")
        result = self.run_guard("ci-guardrails.sh", "--fast",
                                env_overrides={"CI_TEST_BASE": "missing-delivery-base"})
        # The pool joins before the exclusive suites, so its failure is the job's exit status.
        self.assertEqual(result.returncode, 19, result.stderr)
        self.assertIn("ci-guardrails: FAILED test-release-workflow.py (exit 19)", result.stderr)
        self.assertIn("ci-guardrails: FAILED test-build-budget.sh (exit 21)", result.stderr)
        self.assertRegex(result.stderr, r"ci-guardrails: test-build-budget\.sh [0-9.]+ s")

    def write_unsignaled_member(self, name):
        # Ends the member's own subshell, the process the pool waits on, and
        # then itself, so the member exits without writing its completion
        # signal, as an OOM kill of the member would.
        self.write_executable(self.scripts / script_path(name), """#!/usr/bin/env python3
import os, signal, subprocess
inner = os.getppid()
member = subprocess.check_output(["ps", "-o", "ppid=", "-p", str(inner)], text=True).strip()
os.kill(int(member), signal.SIGKILL)
os.kill(inner, signal.SIGKILL)
os.kill(os.getpid(), signal.SIGKILL)
""")

    def test_pool_fails_fast_when_a_guard_exits_without_signaling_completion(self):
        self.prepare_ci()
        events = self.root / "events"
        killed, normal = "check-orphan-modules.sh", "check-doc-links.py"
        self.write_unsignaled_member(killed)
        self.write_event_stub(normal, events)
        env = {"CI_TEST_BASE": "missing-delivery-base", "ORBIT_GUARD_POOL_WAIT_SECONDS": "1"}
        started = time.monotonic()
        result = self.run_guard("ci-guardrails.sh", "--fast", env_overrides=env, bash32_timeouts=True)
        self.assertLess(time.monotonic() - started, 60)
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"ci-guardrails: {killed} exited without signaling completion", result.stderr)
        self.assertIn(f"ci-guardrails: FAILED {killed}", result.stderr)
        self.assertNotIn(f"FAILED {normal}", result.stderr)
        self.assertIn(f"end {normal}", events.read_text().splitlines())
        self.assertNotIn("lost a completion signal", result.stderr)
        self.assertGreaterEqual(len((self.root / "timeouts").read_text().splitlines()), 2)

    def write_rendezvous_member(self, name, events, timeouts, phases, limit=30):
        # Stays alive until the parent has logged every timeout phase in
        # `phases`, then finishes normally and signals. Waiting on the parent's
        # own record, not a sleep, keeps the sequence independent of scheduling.
        # The wait is bounded; on expiry the member exits 3 and the pool names it.
        self.write_executable(self.scripts / script_path(name), f'''#!/usr/bin/env python3
import sys, time
def log(event):
    with open({str(events)!r}, "a") as stream:
        stream.write(event + "\\n")
log("start {name}")
deadline = time.monotonic() + {limit}
while time.monotonic() < deadline:
    try:
        seen = open({str(timeouts)!r}).read().splitlines()
    except FileNotFoundError:
        seen = []
    if all(phase in seen for phase in {list(phases)!r}):
        log("end {name}")
        sys.exit(0)
    time.sleep(0.05)
log("gave up {name}")
sys.exit(3)
''')

    def run_grace_pool(self, grace):
        """Run a healthy two-guard pool whose first grace read ends as `grace` says.

        Returns the timed-read log after the pool passes."""
        self.prepare_ci()
        events = self.root / "events"
        timeouts = self.root / "timeouts"
        slow, fast = "check-orphan-modules.sh", "check-doc-links.py"
        # The shim logs each timed read that times out, with its seconds. The
        # pool's wait is 2 s and its grace read 1 s, so the log names the phase.
        wait_phase, grace_phase = "timeout 2", "timeout 1"
        # The slow guard stays alive until the parent has timed out on both
        # reads, so the parent keeps waiting and never reports it lost.
        self.write_rendezvous_member(slow, events, timeouts, (wait_phase, grace_phase))
        # The fast guard is released by the first wait's timeout when its signal
        # must land in the first grace read, and by the first grace timeout when
        # it must land after it. The shim ends that read either way, so neither
        # outcome rests on how soon the member's process runs.
        self.write_rendezvous_member(fast, events, timeouts,
                                     (wait_phase,) if grace == "completes" else (wait_phase, grace_phase))
        result = self.run_guard("ci-guardrails.sh", "--fast",
                                env_overrides={"CI_TEST_BASE": "missing-delivery-base",
                                               "ORBIT_GUARD_POOL_WAIT_SECONDS": "2"},
                                bash32_timeouts=True, grace=grace)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("exited without signaling completion", result.stderr)
        self.assertNotIn("lost a completion signal", result.stderr)
        self.assertNotIn("FAILED", result.stderr)
        logged = events.read_text().splitlines()
        self.assertNotIn(f"gave up {slow}", logged)
        self.assertNotIn(f"gave up {fast}", logged)
        self.assertIn(f"end {slow}", logged)
        self.assertIn(f"end {fast}", logged)
        return timeouts.read_text().splitlines()

    def test_pool_with_only_normal_guards_passes_and_waits_out_a_long_guard(self):
        # The fast peer signals inside the first grace read, so the pool takes
        # its completion, waits again, and times out on both reads before the
        # slow guard is released.
        seen = self.run_grace_pool("completes")
        self.assertEqual(seen[:3], ["timeout 2", "timeout 2", "timeout 1"])

    def test_pool_passes_when_a_peer_completes_after_the_first_grace_expires(self):
        # The first grace read times out before the fast peer is released. Its
        # signal then arrives in a later wait, or a dead-guard check finds it.
        seen = self.run_grace_pool("expires")
        self.assertEqual(seen[:2], ["timeout 2", "timeout 1"])

    def test_completion_after_timeout_before_dead_pid_check(self):
        self.prepare_ci()
        release = self.root / "release-guard"
        os.mkfifo(release)
        guard = self.scripts / script_path("test-check-dependency-direction.py")
        runner = self.scripts / "ci/ci-guardrails.sh"
        original = runner.read_text()
        marker = '    read_status=0\n    reap_unsignaled_guard || read_status=$?'
        self.assertEqual(original.count(marker), 1)
        # Release the first member only after both timed reads have expired,
        # then wait for its signal and exit before checking its PID. wait keeps
        # the child's status available to the pool's subsequent wait.
        rendezvous = '''    if [[ -z "${finished[0]}" && ! -e "$GUARD_TEST_RELEASED" ]]; then
      printf 'go\\n' > "$GUARD_TEST_RELEASE"
      wait "${pids[0]}" || :
      : > "$GUARD_TEST_RELEASED"
    fi
'''
        runner.write_text(original.replace(marker, rendezvous + marker, 1))
        for status in (0, 23):
            with self.subTest(status=status):
                released = self.root / f"released-{status}"
                self.write_executable(guard, f'#!/bin/bash\nread -r token < "$GUARD_TEST_RELEASE"\nexit {status}\n')
                result = subprocess.run(
                    ["/bin/bash", str(runner), "--fast"],
                    env=dict(self.env, CI_TEST_BASE="missing-delivery-base",
                             ORBIT_GUARD_POOL_WAIT_SECONDS="1", GUARD_TEST_RELEASE=str(release),
                             GUARD_TEST_RELEASED=str(released)),
                    text=True, capture_output=True, timeout=60,
                )
                self.assertTrue(released.exists(), result.stderr)
                self.assertEqual(result.returncode, status, result.stderr)
                self.assertNotIn("exited without signaling completion", result.stderr)
                self.assertNotIn("completion signal is invalid", result.stderr)
                if status:
                    self.assertIn("FAILED test-check-dependency-direction.py (exit 23)", result.stderr)

    def test_split_completion_signal_is_reassembled_across_timed_reads(self):
        """A completion signal split across a timed read is reassembled.

        Launch-index 0 writes its prefix without the newline, holds past the
        pool wait, then writes the newline. The pool must take the remainder as
        the whole index instead of rejecting it as an invalid signal. Bash 4.0+
        keeps the prefix a timed read consumed; Bash 3.2 consumes it and drops
        it, so the bash32 case models that drop with the shared shim. Width 1
        keeps the fifo free of interleaved signals so the split is deterministic.
        """
        self.prepare_ci()
        runner = self.scripts / "ci/ci-guardrails.sh"
        original = runner.read_text()
        marker = '    if [[ "$notify" == true ]]; then\n      printf \'%s\\n\' "$index" >&3\n    fi'
        self.assertEqual(original.count(marker), 1)
        split = ('    if [[ "$notify" == true ]]; then\n'
                 '      if [[ "$index" == 0 ]]; then\n'
                 '        printf \'%s\' "$index" >&3\n'
                 '        sleep 2\n'
                 '        printf \'\\n\' >&3\n'
                 '      else\n'
                 '        printf \'%s\\n\' "$index" >&3\n'
                 '      fi\n'
                 '    fi')
        for bash32 in (False, True):
            with self.subTest(bash32=bash32):
                source = original.replace(marker, split, 1)
                if bash32:
                    source = bash32_reads(source)
                runner.write_text(source)
                result = subprocess.run(
                    ["/bin/bash", str(runner), "--fast"],
                    env=dict(self.env, CI_TEST_BASE="missing-delivery-base",
                             ORBIT_GUARD_POOL_WAIT_SECONDS="1", ORBIT_CARGO_JOBS="1",
                             GUARD_TEST_TIMEOUTS=str(self.root / f"timeouts-{bash32}")),
                    text=True, capture_output=True, timeout=120,
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertNotIn("completion signal is invalid", result.stderr)
                self.assertNotIn("lost a completion signal", result.stderr)
                self.assertNotIn("exited without signaling completion", result.stderr)
                self.assertNotIn("FAILED", result.stderr)

    def test_progress_lines_appear_while_the_first_guard_still_runs(self):
        """A slow first guard holds every buffered output, not the progress lines.

        The first guard ends only after it reads, from the run's own stderr,
        a later guard's finish line and a line naming itself as still running."""
        self.prepare_ci()
        slow, fast = "check-orphan-modules.sh", "check-doc-links.py"
        stderr = self.root / "stderr"
        self.write_executable(self.scripts / script_path(slow), f'''#!/usr/bin/env python3
import re, sys, time
deadline = time.monotonic() + 60
while time.monotonic() < deadline:
    seen = open({str(stderr)!r}).read()
    if (re.search(r"^ci-guardrails-progress: {re.escape(fast)} finished in [0-9]+ s$", seen, re.M)
            and re.search(r"^ci-guardrails-progress: still running:.* {re.escape(slow)}( |$)", seen, re.M)):
        sys.exit(0)
    time.sleep(0.05)
sys.exit(3)
''')
        with stderr.open("w") as stream:
            result = subprocess.run(
                ["/bin/bash", str(self.scripts / "ci/ci-guardrails.sh"), "--static"],
                env=dict(self.env, ORBIT_GUARD_PROGRESS_SECONDS="1"),
                text=True, stdout=subprocess.PIPE, stderr=stream, timeout=120,
            )
        logged = stderr.read_text()
        self.assertEqual(result.returncode, 0, logged)
        finished = re.search(rf"^ci-guardrails-progress: {re.escape(slow)} finished in [0-9]+ s$", logged, re.M)
        self.assertIsNotNone(finished, logged)
        # The buffered output still follows every progress line, in launch order.
        buffered = [logged.index(f"\nci-guardrails: {name} ") for name in (slow, fast)]
        self.assertLess(finished.start(), buffered[0], logged)
        self.assertLess(buffered[0], buffered[1], logged)
        self.assertNotIn("ci-guardrails-progress:", logged[buffered[0]:])

    def test_failed_stdout_is_mirrored_before_guard_boundary(self):
        self.prepare_ci()
        diagnostic = "STD-11 §R11 docs/example.md: paragraph is too long"
        self.write_executable(self.scripts / "rust-style/check-orphan-modules.sh",
                              f"#!/bin/sh\nprintf '%s' '{diagnostic}'\nexit 17\n")
        self.write_executable(self.scripts / "docs/check-doc-links.py",
                              "#!/bin/sh\nprintf 'second finding\\n'\nexit 18\n")
        result = self.run_guard("ci-guardrails.sh", "--guards")
        self.assertEqual(result.returncode, 17, result.stderr)
        self.assertIn(diagnostic, result.stdout)
        self.assertRegex(result.stderr, re.escape(diagnostic) +
                         r"\nci-guardrails: check-orphan-modules\.sh [0-9.]+ s\n"
                         r"ci-guardrails: FAILED check-orphan-modules\.sh \(exit 17\)")
        self.assertLess(result.stderr.index("FAILED check-orphan-modules.sh"),
                        result.stderr.index("second finding"))
        self.assertRegex(result.stderr, r"second finding\n+ci-guardrails: check-doc-links\.py [0-9.]+ s\n"
                         r"ci-guardrails: FAILED check-doc-links\.py \(exit 18\)")

    def test_exclusive_self_tests_run_one_at_a_time_beside_a_lowered_pool(self):
        """Local and hosted modes keep the slow installer guard exclusive."""
        self.prepare_ci()
        events = self.root / "events"
        priorities = self.root / "priorities"
        # Pool members hold, so the exclusive lane overlaps them. Each records its
        # own priority, so a pool member at normal priority beside the lane shows.
        pool = ("check-orphan-modules.sh", "test-cross-revision-check.sh",
                "test-release-workflow.py")
        for name in pool:
            self.write_priority_stub(name, priorities, hold=0.5)
        # The first exclusive suite holds, so a second one started beside it
        # would show its start before the first one's end; the correct order never does.
        exclusive = ("test-build-budget.sh", "test-installer-security.sh",
                     "test-compiler-cache.sh")
        self.write_priority_stub(exclusive[0], priorities, events, hold=0.5)
        self.write_priority_stub(exclusive[1], priorities, events)
        self.write_priority_stub(exclusive[2], priorities, events)
        for mode, env_overrides in (("--fast", {"CI_TEST_BASE": "missing-delivery-base"}),
                                    ("--guards-core", {"CI_SELF_TESTS": "all"})):
            with self.subTest(mode=mode):
                events.write_text("")
                priorities.write_text("")
                result = self.run_guard("ci-guardrails.sh", mode,
                                        env_overrides=env_overrides)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(events.read_text().splitlines(),
                                 [f"{edge} {name}" for name in exclusive
                                  for edge in ("start", "end")])
                observed = dict(json.loads(line) for line in priorities.read_text().splitlines())
                # Exclusive suites keep the caller's priority; everything in the pool,
                # which shares the host with them, runs lowered.
                self.assertEqual(observed, {**{name: True for name in pool},
                                            **{name: False for name in exclusive}})
                self.assertRegex(result.stderr,
                                 r"ci-guardrails-phase: exclusive-self-tests wall_seconds=\d+ exit=0")

    def test_guard_phase_walls_exclude_parent_join_delay(self):
        self.prepare_ci()
        bash_env = self.root / "delayed-join.bash"
        # Set distinct clocks at the exclusive lane, waiting member and
        # parent joins, so the phase boundaries do not depend on scheduling.
        bash_env.write_text("""wait() {
    builtin wait "$@" || return "$?"
    if [[ "$1" == "${guard_pool_pid:-}" || "$1" == "${exclusive_lane_pid:-}" ]]; then
        SECONDS=$((SECONDS + 1000000))
    elif [[ "$1" == "${waiting_pid:-}" ]]; then
        SECONDS=$((SECONDS + 100000))
    elif [[ "${slot_prefix:-}" == exclusive- && "${collected:-}" == 0 ]]; then
        SECONDS=$((SECONDS + 10000))
    fi
}
""")
        result = self.run_guard("ci-guardrails.sh", "--guards",
                                env_overrides={"BASH_ENV": str(bash_env)})
        self.assertEqual(result.returncode, 0, result.stderr)
        walls = {name: int(seconds) for name, seconds in re.findall(
            r"ci-guardrails-phase: (\S+) wall_seconds=(\d+) exit=0", result.stderr)}
        self.assertEqual(set(walls), {"guard-pool", "exclusive-self-tests", "repository-guards"},
                         result.stderr)
        self.assertLess(walls["guard-pool"], 10000, walls)
        self.assertLess(walls["guard-pool"], walls["exclusive-self-tests"], walls)
        self.assertLess(walls["exclusive-self-tests"], 100000, walls)
        self.assertLess(walls["exclusive-self-tests"], walls["repository-guards"], walls)
        self.assertLess(walls["repository-guards"], 1000000, walls)
        tail = re.search(r"repository-guards wall_seconds=\d+ exit=0 tail_seconds=(\d+)", result.stderr)
        self.assertIsNotNone(tail, result.stderr)
        self.assertGreater(int(tail[1]), 0, result.stderr)

    def test_pool_width_is_the_build_budget_cargo_jobs(self):
        self.prepare_ci()
        events = self.root / "events"
        left, right = self.root / "left.fifo", self.root / "right.fifo"
        os.mkfifo(left)
        os.mkfifo(right)
        orphan, mcp = "check-orphan-modules.sh", "test-mcp-registry-publish-workflow.sh"
        third = "test-check-unused-dependencies.py"
        # Two cargo jobs admit two members at once. The pair rendezvous and
        # hold, so the third starts only after one of them has ended, and
        # never while both still hold the two slots.
        self.write_overlapping_member(orphan, events, outgoing=left, incoming=right, hold=0.5)
        self.write_overlapping_member(mcp, events, outgoing=right, incoming=left, hold=0.5)
        self.write_event_stub(third, events)
        result = self.run_guard("ci-guardrails.sh", "--fast",
                                env_overrides={"CI_TEST_BASE": "missing-delivery-base",
                                               "ORBIT_CARGO_JOBS": "2"})
        self.assertEqual(result.returncode, 0, result.stderr)
        log = events.read_text().splitlines()
        self.assertLess(log.index(f"start {orphan}"), log.index(f"start {third}"), log)
        self.assertLess(log.index(f"start {mcp}"), log.index(f"start {third}"), log)
        self.assertTrue(
            log.index(f"end {orphan}") < log.index(f"start {third}")
            or log.index(f"end {mcp}") < log.index(f"start {third}"),
            log)
        running = 0
        widest = 0
        for line in log:
            if line.startswith("start "):
                running += 1
                widest = max(widest, running)
            elif line.startswith("end "):
                running -= 1
        self.assertLessEqual(widest, 2, log)

    def test_slow_oldest_guard_does_not_hold_a_finished_slot(self):
        self.prepare_ci()
        events = self.root / "events"
        slow, fast, nxt = (
            "check-orphan-modules.sh",
            "check-workflow-action-pins.sh",
            "test-qa-full-sweep.py",
        )
        # The oldest member outlives the second. Launch-order reaping would
        # keep the second member's slot until the oldest ends; a free slot
        # starts the third while the oldest is still running.
        self.write_event_stub(slow, events, hold=1.0)
        self.write_event_stub(fast, events, hold=0)
        self.write_event_stub(nxt, events, hold=0)
        result = self.run_guard("ci-guardrails.sh", "--fast",
                                env_overrides={"CI_TEST_BASE": "missing-delivery-base",
                                               "ORBIT_CARGO_JOBS": "2"})
        self.assertEqual(result.returncode, 0, result.stderr)
        log = events.read_text().splitlines()
        # The two first members are both in flight; their start lines can
        # pass each other. The third must start after the fast one ends and
        # while the slow oldest is still running.
        self.assertLess(log.index(f"end {fast}"), log.index(f"start {nxt}"), log)
        self.assertLess(log.index(f"start {nxt}"), log.index(f"end {slow}"), log)

    def test_make_ci_fast_reports_failing_guard_name(self):
        self.prepare_ci()
        shutil.copy2(SCRIPTS.parents[1] / "Makefile", self.root / "Makefile")
        self.write_executable(
            self.bin / "budget",
            '#!/bin/sh\nprintf "%s\\n" "$*" >> "$GUARD_TEST_CALLS/build-budget"\n'
            'shift\nexec "$@"\n',
        )
        self.write_executable(self.scripts / "docs/check-doc-links.py", "#!/bin/sh\nexit 18\n")
        # Copy the runner before make invokes it; the other executables are stubs.
        shutil.copy2(SCRIPTS_ROOT / "ci/ci-guardrails.sh", self.scripts / "ci")
        result = subprocess.run(["make", "ci-fast", f"BUILD_BUDGET={self.bin / 'budget'}"],
                                cwd=self.root, env=self.env, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("FAILED check-doc-links.py (exit 18)", result.stderr)
        self.assertRegex(result.stderr, r"ci-guardrails: check-doc-links.py [0-9]+(?:\.[0-9]+)? s")
        self.assertFalse(any(line.startswith("ci-fast: MSRV check ")
                             for line in result.stderr.splitlines()), result.stderr)
        cargo_calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertEqual(cargo_calls, [["fmt", "--all", "--", "--check"]])
        self.assertFalse((self.guard_calls / "build-budget").exists(),
                         "a failing fast guard must not invoke the MSRV build-budget command")

        # The same fixture with guard success must make the unchanged MSRV
        # command exactly once through the build-budget wrapper.
        self.write_executable(self.scripts / "docs/check-doc-links.py", "#!/bin/sh\nexit 0\n")
        self.log.unlink(missing_ok=True)
        (self.guard_calls / "build-budget").unlink(missing_ok=True)
        result = subprocess.run(["make", "ci-fast", f"BUILD_BUDGET={self.bin / 'budget'}"],
                                cwd=self.root, env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        msrv = [line for line in result.stderr.splitlines()
                if line.startswith("ci-fast: MSRV check ")]
        self.assertEqual(len(msrv), 1, result.stderr)
        self.assertRegex(msrv[0], r"^ci-fast: MSRV check [0-9]+(?:\.[0-9]+)? s$")
        self.assertNotIn("ci-guardrails:", msrv[0])
        cargo_calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertEqual(cargo_calls, [
            ["fmt", "--all", "--", "--check"],
            ["+1.89", "check", "--workspace", "--locked"],
        ])
        self.assertEqual((self.guard_calls / "build-budget").read_text().splitlines(), [
            "-- cargo +1.89 check --workspace --locked",
        ])

    def test_static_rejects_workflow_above_three_quarters_source_cap(self):
        """A workflow can reach the threshold but cannot cross it silently."""
        self.prepare_ci()
        workflow = self.root / ".github/workflows/oversized.yml"
        cap = 256 * 1024
        threshold = cap * 3 // 4
        workflow.write_bytes(b"x" * threshold)
        at_threshold = self.run_guard("ci-guardrails.sh", "--static")
        self.assertEqual(at_threshold.returncode, 0, at_threshold.stdout + at_threshold.stderr)

        workflow.write_bytes(b"x" * (threshold + 1))
        over_threshold = self.run_guard("ci-guardrails.sh", "--static")
        self.assertNotEqual(over_threshold.returncode, 0)
        self.assertIn(".github/workflows/oversized.yml", over_threshold.stderr)
        self.assertIn(str(threshold + 1), over_threshold.stderr)
        self.assertIn(str(cap), over_threshold.stderr)
        self.assertFalse(list(self.guard_calls.iterdir()),
                         "the size guard rejects before running later guards")

    def test_static_runs_file_guards_and_rejects_public_ids_without_build_or_network(self):
        """Early handoff catches shipped IDs while retaining fast's file guards."""
        self.prepare_ci()
        fast = self.run_guard("ci-guardrails.sh", "--fast")
        self.assertEqual(fast.returncode, 0, fast.stderr)
        expected = {path.name for path in self.guard_calls.iterdir()
                    if not path.name.startswith("test-")
                    or path.name in {
                        "test-qa-full-sweep.py",
                        "test-pilot-fixtures.py",
                        "test-gitignore-bytecode.py",
                        "test-check-source-style-diff.py",
                    }}
        expected -= {"check-workflow-action-pins.sh", "check-desktop-ui.sh", "smoke-plugin-install.sh"}
        self.log.unlink()
        # A real production-string guard, not a stubbed failure. Check clean,
        # seeded bad and repaired input through the new public Make command.
        shutil.copy2(SCRIPTS_ROOT / "rust-style/check-public-artifact-ids.py", self.scripts / "rust-style")
        shutil.copy2(SCRIPTS.parents[1] / "Makefile", self.root)
        self.write_executable(self.scripts / "architecture/check-stability.sh",
                              '#!/bin/sh\n[ "$CARGO_NET_OFFLINE" = true ] || exit 7\n'
                              ': > "$GUARD_TEST_CALLS/check-stability.sh"\n'
                              'cargo metadata --no-deps --format-version 1 --locked >/dev/null\n')
        source = self.root / "crates/example/src/lib.rs"
        source.parent.mkdir(parents=True)
        for text, succeeds in (("pub const ERROR: &str = \"task <id> failed\";", True),
                               ("pub const ERROR: &str = \"task ORB-12345 failed\";", False),
                               ("pub const ERROR: &str = \"task <id> failed\";", True)):
            with self.subTest(succeeds=succeeds):
                source.write_text(text)
                self.log.unlink(missing_ok=True)
                for call in self.guard_calls.iterdir():
                    call.unlink()
                result = subprocess.run(["make", "ci-guards"], cwd=self.root,
                                        env=self.env, text=True, capture_output=True)
                self.assertEqual(result.returncode == 0, succeeds, result.stdout + result.stderr)
                # The real guard has no call receipt; every other file guard
                # still ran. Excluded network/behavior/self-test stubs did not.
                actual = {path.name for path in self.guard_calls.iterdir()}
                self.assertEqual(actual, expected - {"check-public-artifact-ids.py"})
                notes = [line for line in result.stdout.splitlines()
                         if "other self-tests were not run" in line]
                self.assertEqual(notes, [
                    "ci-guardrails: other self-tests were not run; "
                    "they run in make ci-fast and full CI"])
                calls = [json.loads(line) for line in self.log.read_text().splitlines()]
                self.assertEqual(calls, [["metadata", "--no-deps", "--format-version", "1", "--locked"]],
                                 "static mode must use only offline metadata, never build or format")
                if not succeeds:
                    self.assertIn("FAILED check-public-artifact-ids.py", result.stderr)
                    self.assertIn("concrete artifact ID", result.stderr)

    def test_ci_gates_reject_modified_vendored_standards(self):
        """The public CI gates must enforce the vendored standards checksums."""
        self.prepare_ci()
        standards = self.root / "docs/standards"
        shutil.copytree(SCRIPTS.parents[1] / "docs/standards", standards, dirs_exist_ok=True)
        shutil.copy2(SCRIPTS.parents[1] / "AGENTS.md", self.root / "AGENTS.md")
        # STD-11 §R17 requires every path AGENTS.md names to resolve in the checked root.
        shutil.copytree(SCRIPTS.parents[1] / "docs", self.root / "docs", dirs_exist_ok=True)
        shutil.copy2(SCRIPTS.parents[1] / "ARCHITECTURE.md", self.root / "ARCHITECTURE.md")
        shutil.copy2(SCRIPTS.parents[1] / "RELEASING.md", self.root / "RELEASING.md")
        shutil.copy2(SCRIPTS_ROOT / "codeql-rust-local.sh", self.scripts / "codeql-rust-local.sh")
        shutil.copy2(SCRIPTS.parents[1] / "Makefile", self.root)
        # check.sh's source_style.py lists the checkout's .rs files with git. The
        # fixture is its own repository, as a checkout is; outside the real checkout
        # there is no enclosing repository for it to find.
        self.git("init", "-q")
        standard = standards / "STD-01-cli-surface/STD-01.md"
        original = standard.read_bytes()
        commands = (("make", "ci-guards"),
                    ("/bin/bash", str(self.scripts / "ci/ci-guardrails.sh"), "--guards"))
        for command in commands:
            for modified in (False, True, False):
                with self.subTest(command=command, modified=modified):
                    standard.write_bytes(original + b"\nhand edit\n" if modified else original)
                    result = subprocess.run(command, cwd=self.root, env=self.env,
                                            text=True, capture_output=True, timeout=60)
                    self.assertEqual(result.returncode == 0, not modified,
                                     result.stdout + result.stderr)
                    if modified:
                        self.assertIn("vendored files do not match", result.stderr)
                        self.assertIn("FAILED check.sh", result.stderr)

    def test_static_qa_inventory_uses_offline_metadata_and_no_self_tests(self):
        """QA's isolated child must retain the static lane's no-network contract."""
        (self.scripts / "qa/qa-full-sweep-inventory.json").write_text(json.dumps({"scenarios": []}))
        self.write_executable(self.bin / "cargo", f'''#!/usr/bin/env python3
import json, sys
from pathlib import Path
Path({str(self.log)!r}).write_text(json.dumps(sys.argv[1:]))
assert sys.argv[1] == "metadata" and "--offline" in sys.argv, sys.argv
print(json.dumps({{"packages": []}}))
''')
        driver = self.root / "driver.py"
        driver.write_text('''import importlib.util, sys
spec = importlib.util.spec_from_file_location("qa", sys.argv.pop(1))
qa = importlib.util.module_from_spec(spec)
spec.loader.exec_module(qa)
qa.validate_inventory = lambda *_: ([], {})
def forbidden():
    raise AssertionError("static inventory ran fixture self-tests")
qa.self_test = forbidden
qa.main()
''')
        command = [sys.executable, str(driver), str(SCRIPTS_ROOT / "qa/test-qa-full-sweep.py"),
                   "--repo-root", str(self.root), "--check", "--static"]
        result = subprocess.run(command, env=self.env, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(json.loads(self.log.read_text()),
                         ["metadata", "--no-deps", "--format-version", "1", "--locked", "--offline"])
        self.log.unlink()
        for argument in ("--check-cargo-selections", "--run-commands", "--self-test"):
            with self.subTest(argument=argument):
                result = subprocess.run([*command, argument], env=self.env,
                                        text=True, capture_output=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(self.log.exists(), "invalid static mode launched Cargo")

    def test_static_dependency_guard_fixture_catches_missing_scan_root(self):
        """make ci-guards fails with the guard's missing-path line when a scan root drifts."""
        self.prepare_ci()
        shutil.copy2(SCRIPTS.parents[1] / "Makefile", self.root / "Makefile")
        dependency_guard_fixture.create_scan_layout(self.root)
        (self.root / "Cargo.toml").write_text("[workspace.dependencies]\n")
        manifest = self.root / "crates/orbit-core/Cargo.toml"
        manifest.parent.mkdir(parents=True, exist_ok=True)
        manifest.write_text('[package]\nname = "orbit-core"\n')
        self.metadata.write_text(json.dumps({
            "workspace_members": ["orbit-core"],
            "packages": [{
                "id": "orbit-core",
                "name": "orbit-core",
                "manifest_path": str(manifest),
                "dependencies": [],
            }],
        }))
        for name in ("check-dependency-guard-fixture.py", "check-dependency-direction.sh",
                     "dependency_guard_fixture.py", "app_order.py", "rust_source.py"):
            shutil.copy2(SCRIPTS_ROOT / script_path(name), self.scripts / script_path(name))

        clean = subprocess.run(["make", "ci-guards"], cwd=self.root,
                               env=self.env, text=True, capture_output=True)
        self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)
        self.assertIn("dependency guard fixture passed", clean.stdout)

        # Simulate a PR that adds the directory to the real repo and guards it in
        # check-dependency-direction.sh, while forgetting dependency_guard_fixture.py.
        (self.root / "crates/orbit-core/src/app/missing_fixture_root").mkdir(parents=True)
        guard = self.scripts / "architecture/check-dependency-direction.sh"
        guard.write_text(guard.read_text().replace(
            'echo "dependency direction guard passed"',
            'if [[ ! -d "$repo_root/crates/orbit-core/src/app/missing_fixture_root" ]]; then\n'
            '  echo "dependency scan path missing: $repo_root/crates/orbit-core/src/app/missing_fixture_root" >&2\n'
            '  exit 1\n'
            'fi\n'
            'echo "dependency direction guard passed"',
        ))
        drifted = subprocess.run(["make", "ci-guards"], cwd=self.root,
                                 env=self.env, text=True, capture_output=True)
        self.assertNotEqual(drifted.returncode, 0, drifted.stdout + drifted.stderr)
        self.assertNotIn("FAILED check-dependency-direction.sh", drifted.stderr)
        self.assertIn("FAILED check-dependency-guard-fixture.py", drifted.stderr)
        self.assertIn("dependency scan path missing:", drifted.stderr)
        self.assertIn("crates/orbit-core/src/app/missing_fixture_root", drifted.stderr)

    def test_static_self_test_registration_catches_unregistered_and_accepts_invoked_or_non_guard(self):
        """make ci-guards rejects unregistered test-* files and accepts invoked or non-guard ones."""
        self.prepare_ci()
        shutil.copy2(SCRIPTS.parents[1] / "Makefile", self.root / "Makefile")
        for name in ("check-self-test-registration.py", "self_test_inventory.py"):
            shutil.copy2(SCRIPTS_ROOT / script_path(name), self.scripts / script_path(name))

        clean = subprocess.run(["make", "ci-guards"], cwd=self.root,
                               env=self.env, text=True, capture_output=True)
        self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)

        example = self.scripts / "test-example.py"
        self.write_executable(example, "#!/usr/bin/env python3\n")
        unregistered = subprocess.run(["make", "ci-guards"], cwd=self.root,
                                      env=self.env, text=True, capture_output=True)
        self.assertNotEqual(unregistered.returncode, 0, unregistered.stdout + unregistered.stderr)
        self.assertIn("FAILED check-self-test-registration.py", unregistered.stderr)
        self.assertIn("scripts/test-example.py", unregistered.stderr)

        guardrails = self.scripts / "ci/ci-guardrails.sh"
        original_guardrails = guardrails.read_text()
        guardrails.write_text(original_guardrails.replace(
            'run_guard "$repo_root/scripts/ci/check-self-test-registration.py"',
            'run_guard "$repo_root/scripts/ci/check-self-test-registration.py"\n'
            '  printf \'%s\\n\' \'run_guard "$repo_root/scripts/test-example.py"\'',
        ))
        quoted_example = subprocess.run(["make", "ci-guards"], cwd=self.root,
                                        env=self.env, text=True, capture_output=True)
        self.assertNotEqual(quoted_example.returncode, 0, quoted_example.stdout + quoted_example.stderr)
        self.assertIn("scripts/test-example.py", quoted_example.stderr)

        inventory = self.scripts / "ci/self_test_inventory.py"
        original_inventory = inventory.read_text()
        inventory.write_text(original_inventory.replace(
            '"dashboard/test-visual-fixture-server.py",',
            '"dashboard/test-visual-fixture-server.py",\n    "test-example.py",',
        ))
        listed = subprocess.run(["make", "ci-guards"], cwd=self.root,
                                env=self.env, text=True, capture_output=True)
        self.assertEqual(listed.returncode, 0, listed.stdout + listed.stderr)

        inventory.write_text(original_inventory)
        guardrails.write_text(original_guardrails.replace(
            'run_guard "$repo_root/scripts/ci/check-self-test-registration.py"',
            'run_guard "$repo_root/scripts/ci/check-self-test-registration.py"\n'
            '  # run_guard "$repo_root/scripts/test-example.py"',
        ))
        commented = subprocess.run(["make", "ci-guards"], cwd=self.root,
                                   env=self.env, text=True, capture_output=True)
        self.assertNotEqual(commented.returncode, 0, commented.stdout + commented.stderr)
        self.assertIn("scripts/test-example.py", commented.stderr)

        guardrails.write_text(original_guardrails.replace(
            'run_guard "$repo_root/scripts/ci/check-self-test-registration.py"',
            'run_guard "$repo_root/scripts/ci/check-self-test-registration.py"\n'
            '  run_guard "$repo_root/scripts/test-example.py"',
        ))
        undeclared = subprocess.run(["make", "ci-guards"], cwd=self.root,
                                    env=self.env, text=True, capture_output=True)
        self.assertNotEqual(undeclared.returncode, 0, undeclared.stdout + undeclared.stderr)
        self.assertIn("undeclared self-test inputs scripts/test-example.py", undeclared.stderr)
        self.assertNotIn("unregistered self-test", undeclared.stderr)

        for declaration, accepted in (('("Makefile",)', False), ("()", False),
                                      ('"scripts/*"', False), ("SCRIPTS", True)):
            with self.subTest(declaration=declaration):
                inventory.write_text(original_inventory.replace(
                    "SELF_TEST_INPUTS = {",
                    f'SELF_TEST_INPUTS = {{\n    "test-example.py": {declaration},'))
                invoked = subprocess.run(["make", "ci-guards"], cwd=self.root,
                                         env=self.env, text=True, capture_output=True)
                self.assertEqual(invoked.returncode == 0, accepted, invoked.stdout + invoked.stderr)
                if not accepted:
                    self.assertIn("scripts/test-example.py", invoked.stderr)

        # A declaration outliving its suite is stale.
        guardrails.write_text(original_guardrails)
        example.unlink()
        stale = subprocess.run(["make", "ci-guards"], cwd=self.root,
                               env=self.env, text=True, capture_output=True)
        self.assertNotEqual(stale.returncode, 0, stale.stdout + stale.stderr)
        self.assertIn("stale self-test input declaration test-example.py", stale.stderr)

    def test_static_self_test_registration_tracks_same_named_suites_by_path(self):
        """A shared basename in two groups is accounted for per path, for runs and exemptions."""
        self.prepare_ci()
        shutil.copy2(SCRIPTS.parents[1] / "Makefile", self.root / "Makefile")
        for name in ("check-self-test-registration.py", "self_test_inventory.py"):
            shutil.copy2(SCRIPTS_ROOT / script_path(name), self.scripts / script_path(name))
        for group in ("ci", "qa"):
            self.write_executable(self.scripts / group / "test-example.py", "#!/usr/bin/env python3\n")

        guardrails = self.scripts / "ci/ci-guardrails.sh"
        original_guardrails = guardrails.read_text()
        inventory = self.scripts / "ci/self_test_inventory.py"
        original_inventory = inventory.read_text()
        anchor = 'run_guard "$repo_root/scripts/ci/check-self-test-registration.py"'

        def ci_guards(registered=(), exempt=()):
            guardrails.write_text(original_guardrails.replace(
                anchor, anchor + "".join(
                    f'\n  run_guard "$repo_root/scripts/{group}/test-example.py"' for group in registered)))
            inventory.write_text(original_inventory.replace(
                '"dashboard/test-visual-fixture-server.py",',
                '"dashboard/test-visual-fixture-server.py",' + "".join(
                    f'\n    "{group}/test-example.py",' for group in exempt)).replace(
                "SELF_TEST_INPUTS = {", "SELF_TEST_INPUTS = {" + "".join(
                    f'\n    "{group}/test-example.py": SCRIPTS,' for group in registered)))
            return subprocess.run(["make", "ci-guards"], cwd=self.root,
                                  env=self.env, text=True, capture_output=True)

        neither = ci_guards()
        self.assertNotEqual(neither.returncode, 0, neither.stdout + neither.stderr)
        self.assertIn("scripts/ci/test-example.py", neither.stderr)
        self.assertIn("scripts/qa/test-example.py", neither.stderr)

        for registered, missing in (("ci", "qa"), ("qa", "ci")):
            partial = ci_guards(registered=(registered,))
            self.assertNotEqual(partial.returncode, 0, partial.stdout + partial.stderr)
            self.assertIn(f"scripts/{missing}/test-example.py", partial.stderr)
            self.assertNotIn(f"scripts/{registered}/test-example.py", partial.stderr)

            exempted = ci_guards(exempt=(registered,))
            self.assertNotEqual(exempted.returncode, 0, exempted.stdout + exempted.stderr)
            self.assertIn(f"scripts/{missing}/test-example.py", exempted.stderr)
            self.assertNotIn(f"scripts/{registered}/test-example.py", exempted.stderr)

        both = ci_guards(registered=("ci",), exempt=("qa",))
        self.assertEqual(both.returncode, 0, both.stdout + both.stderr)

    def test_fast_does_not_enumerate_or_compile_tests(self):
        self.prepare_ci()
        result = self.run_guard("ci-guardrails.sh", "--fast")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertEqual(calls, [["fmt", "--all", "--", "--check"]])

    def test_fast_rejects_shell_sleep_polls(self):
        self.prepare_ci()
        shutil.copy2(SCRIPTS_ROOT / "test-guards/check-test-shell-waits.py", self.scripts / "test-guards")
        (self.scripts / "test-guards/test-shell-waits-allowlist.json").write_text("[]")
        fixture = self.root / "crates/example/tests/fixture.rs"
        fixture.parent.mkdir(parents=True)
        cases = [
            'let script = "while [ ! -e x ]; do sleep 0.1; done";',
            'let script = r#"until [ -e x ]; do /bin/sleep 0.1; done"#;',
            'let script = r#"while [ ! -e x ]; do\n/bin/sleep 0.1\ndone"#;',
            's.push_str("while [ ! -e x ]; do\\n");\n'
            's.push_str("sleep 0.1\\ndone\\n");',
            'let script = "while true; do for n in 1 2; do sleep 0.1; done; done";',
            'let script = "sh -c \'while true; do /bin/sleep 0.1; done\'";',
            'let script = r#"while true; do "/bin/sleep" 0.1; done"#;',
            'let script = "while true; do sh -c \'sleep 0.1\'; done";',
        ]
        # Keep one full runner failure to verify wiring and propagation. The
        # remaining syntax rows exercise the same checker directly rather
        # than launching every unrelated guard stub again.
        for index, source in enumerate(cases):
            with self.subTest(source=source):
                fixture.write_text(source)
                result = (self.run_guard("ci-guardrails.sh", "--fast") if index == 0
                          else self.run_guard("check-test-shell-waits.py"))
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn("fixture.rs:", result.stderr)
                self.assertIn("shell sleep poll", result.stderr)
        # A sibling unit-test path receives the same protection.
        fixture.write_text("")
        fixture = self.root / "crates/example/src/process/tests/wait.rs"
        fixture.parent.mkdir(parents=True)
        fixture.write_text(cases[0])
        result = self.run_guard("check-test-shell-waits.py")
        self.assertEqual(result.returncode, 1, result.stderr)

    def test_shell_waits_ignore_nested_block_comment_tail(self):
        shutil.copy2(SCRIPTS_ROOT / "test-guards/check-test-shell-waits.py", self.scripts / "test-guards")
        (self.scripts / "test-guards/test-shell-waits-allowlist.json").write_text("[]")
        fixture = self.root / "crates/example/tests/fixture.rs"
        fixture.parent.mkdir(parents=True)
        loop_stmt = 'let _ = "while [ ! -f ready ]; do sleep 0.1; done";'
        for source in (
            f"/* outer /* inner */ {loop_stmt} */\n",
            f"/* outer /* a /* b */ c */ {loop_stmt} */\n",
            f"/* outer /* inner */ // still commented\n{loop_stmt}\n*/\n",
            f"/* unterminated /* inner */ {loop_stmt}\n",
        ):
            with self.subTest(clean=source):
                fixture.write_text(source)
                result = self.run_guard("check-test-shell-waits.py")
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        # An active string after the outer comment closes is still detected.
        fixture.write_text(f"/* outer /* inner */ */\n{loop_stmt}\n")
        result = self.run_guard("check-test-shell-waits.py")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("fixture.rs:2:", result.stderr)
        self.assertIn("shell sleep poll", result.stderr)
        # A comment containing /*/ must not close before its matching */.
        fixture.write_text(f"/*/*/ {loop_stmt} */\n")
        result = self.run_guard("check-test-shell-waits.py")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_fast_allows_nonpolling_sleep_and_narrow_reasoned_exception(self):
        self.prepare_ci()
        shutil.copy2(SCRIPTS_ROOT / "test-guards/check-test-shell-waits.py", self.scripts / "test-guards")
        allowlist = self.scripts / "test-guards/test-shell-waits-allowlist.json"
        allowlist.write_text("[]")
        fixture = self.root / "crates/example/tests/fixture.rs"
        fixture.parent.mkdir(parents=True)
        fixture.write_text('let script = "sleep 0.1; while true; do read -r x; done";\n'
                           '// "while true; do sleep 1; done"\n'
                           'let prose = "we sleep while waiting";')
        result = self.run_guard("ci-guardrails.sh", "--fast")
        self.assertEqual(result.returncode, 0, result.stderr)
        # The clean row above checks full runner wiring; exception policy is
        # checked at the executable boundary without repeating that runner.
        fixture.write_text('let script = "while [ ! -e x ]; do sleep 0.1; done";')
        exception = dict(path="crates/example/tests/fixture.rs",
                         loop="while [ ! -e x ]; do", reason="bounded sandbox fixture")
        allowlist.write_text(json.dumps([exception]))
        result = self.run_guard("check-test-shell-waits.py")
        self.assertEqual(result.returncode, 0, result.stderr)
        # An exception grants one exact loop, not the entire file or duplicates.
        fixture.write_text(fixture.read_text() + '\nlet other = "until true; do sleep 1; done";')
        result = self.run_guard("check-test-shell-waits.py")
        self.assertEqual(result.returncode, 1, result.stderr)
        fixture.write_text("")
        result = self.run_guard("check-test-shell-waits.py")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("stale shell-wait exception", result.stderr)
        exception["reason"] = ""
        allowlist.write_text(json.dumps([exception]))
        result = self.run_guard("check-test-shell-waits.py")
        self.assertEqual(result.returncode, 1, result.stderr)

    def test_static_rejects_raw_child_reexec(self):
        """A hand-rolled test-binary re-exec fails the static guard by file:line."""
        self.prepare_ci()
        shutil.copy2(SCRIPTS_ROOT / "test-guards/check-test-child-runners.py", self.scripts / "test-guards")
        allowlist = self.scripts / "test-guards/test-child-runner-allowlist.json"
        allowlist.write_text("[]")
        fixture = self.root / "crates/example/tests/fixture.rs"
        fixture.parent.mkdir(parents=True)
        raw = (
            "fn reexec() {\n"
            "    let mut command = std::process::Command::new(std::env::current_exe().unwrap());\n"
            "    command.output().unwrap();\n"
            "}\n"
        )
        fixture.write_text(raw)
        result = self.run_guard("ci-guardrails.sh", "--static")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("crates/example/tests/fixture.rs:", result.stderr)
        self.assertIn("orbit_common::test_env::run_child_test", result.stderr)
        cases = [
            "    command.status().unwrap();\n",
            "    command.spawn().unwrap();\n",
            "    command.wait().unwrap();\n",
            "    std::process::Command::new(env!(\"CARGO_BIN_EXE_orbit\")).output().unwrap();\n",
        ]
        for body in cases:
            with self.subTest(body=body):
                if "CARGO_BIN_EXE" in body:
                    fixture.write_text("fn reexec() {\n" + body + "}\n")
                else:
                    fixture.write_text(raw.replace("    command.output().unwrap();\n", body))
                result = self.run_guard("check-test-child-runners.py")
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn("fixture.rs:", result.stderr)
                self.assertIn("orbit_common::test_env::run_child_test", result.stderr)
        sibling = self.root / "crates/example/src/process/tests/wait.rs"
        sibling.parent.mkdir(parents=True)
        fixture.write_text("")
        sibling.write_text(raw)
        result = self.run_guard("check-test-child-runners.py")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("wait.rs:", result.stderr)

    def test_child_runner_delimiter_literals_do_not_hide_reexec(self):
        shutil.copy2(SCRIPTS_ROOT / "test-guards/check-test-child-runners.py", self.scripts / "test-guards")
        (self.scripts / "test-guards/test-child-runner-allowlist.json").write_text("[]")
        fixture = self.root / "crates/example/tests/fixture.rs"
        fixture.parent.mkdir(parents=True)
        for delimiter in ("{", "}", "(", ")", "[", "]", ";", ",", "<", ">"):
            for literal in (f'"{delimiter}"', f'r#"{delimiter}"#'):
                with self.subTest(literal=literal):
                    prefix = f"fn reexec() {{\n    let note = {literal}; // }} {{\n"
                    fixture.write_text(prefix + "}\n")
                    clean = self.run_guard("check-test-child-runners.py")
                    self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)
                    fixture.write_text(prefix +
                        "    std::process::Command::new(std::env::current_exe().unwrap()).output().unwrap();\n}\n")
                    result = self.run_guard("check-test-child-runners.py")
                    self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                    self.assertIn("crates/example/tests/fixture.rs:3:", result.stderr)

    def test_child_runner_tracks_inline_module_bindings_and_qualified_macros(self):
        (self.scripts / "test-guards/test-child-runner-allowlist.json").write_text("[]")
        fixture = self.root / "crates/example/tests/fixture.rs"
        fixture.parent.mkdir(parents=True)
        fixture.write_text(
            'mod unrelated {\n'
            '    const BIN: &str = "git";\n'
            '    fn invoke() { std::process::Command::new(BIN).output(); }\n'
            '}\n'
            'mod integration {\n'
            '    fn reexec() {\n'
            '        std::process::Command::new(BIN).output();\n'
            '        std::process::Command::new(OTHER.unwrap()).status();\n'
            '    }\n'
            '    const BIN: &str = env!("CARGO_BIN_EXE_orbit");\n'
            '    static OTHER: Option<&str> = ::core::option_env!("CARGO_BIN_EXE_orbit");\n'
            '}\n'
            'fn reexec() { std::process::Command::new(std::env!("CARGO_BIN_EXE_orbit")).spawn(); }\n'
            'fn outer() {\n'
            '    mod inner {\n'
            '        const BIN: &str = env!("CARGO_BIN_EXE_orbit");\n'
            '        fn reexec() { std::process::Command::new(BIN).output(); }\n'
            '    }\n'
            '}\n'
        )
        result = self.run_guard("check-test-child-runners.py")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual([int(line.split(":")[1]) for line in result.stderr.splitlines()], [7, 8, 13, 17])

    def test_child_runner_reassignment_never_clears_reexec(self):
        shutil.copy2(SCRIPTS_ROOT / "test-guards/check-test-child-runners.py", self.scripts / "test-guards")
        (self.scripts / "test-guards/test-child-runner-allowlist.json").write_text("[]")
        fixture = self.root / "crates/example/tests/fixture.rs"
        fixture.parent.mkdir(parents=True)
        reexec_exprs = (
            "std::env::current_exe().unwrap()",
            'env!("CARGO_BIN_EXE_orbit")',
        )
        for expr in reexec_exprs:
            with self.subTest(case="reassigned_to_reexec", expr=expr):
                fixture.write_text(
                    "fn f() {\n"
                    '    let mut command = std::process::Command::new("git");\n'
                    f"    command = std::process::Command::new({expr});\n"
                    "    command.output().unwrap();\n"
                    "}\n"
                )
                result = self.run_guard("check-test-child-runners.py")
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("fixture.rs:4:", result.stderr)
                self.assertIn(".output()", result.stderr)
            with self.subTest(case="reassigned_to_ordinary", expr=expr):
                fixture.write_text(
                    "fn f() {\n"
                    f"    let mut command = std::process::Command::new({expr});\n"
                    '    command = std::process::Command::new("git");\n'
                    "    command.output().unwrap();\n"
                    "}\n"
                )
                result = self.run_guard("check-test-child-runners.py")
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("fixture.rs:4:", result.stderr)
                self.assertIn("Reassigning a re-exec variable does not clear it", result.stderr)
                self.assertIn("give an ordinary command its own variable", result.stderr)
            with self.subTest(case="separate_variable", expr=expr):
                fixture.write_text(
                    "fn f() {\n"
                    f"    let mut command = std::process::Command::new({expr});\n"
                    "    orbit_common::test_env::run_child_test(&mut command);\n"
                    '    let mut git = std::process::Command::new("git");\n'
                    "    git.output().unwrap();\n"
                    "}\n"
                )
                result = self.run_guard("check-test-child-runners.py")
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        # Reassignment in an inner block (including without a trailing semicolon)
        # updates the enclosing binding.
        fixture.write_text(
            "fn f(flag: bool) {\n"
            '    let mut command = std::process::Command::new("git");\n'
            "    if flag {\n"
            "        command = std::process::Command::new(std::env::current_exe().unwrap())\n"
            "    }\n"
            "    command.output().unwrap();\n"
            "}\n"
        )
        result = self.run_guard("check-test-child-runners.py")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("fixture.rs:6:", result.stderr)
        # Shadowed inner reassignment, macro key-value arguments, and compound
        # assignment do not overwrite the outer re-exec binding.
        fixture.write_text(
            "fn f() {\n"
            "    let mut command = std::process::Command::new(std::env::current_exe().unwrap());\n"
            "    {\n"
            "        let mut command = std::process::Command::new(std::env::current_exe().unwrap());\n"
            '        command = std::process::Command::new("git");\n'
            "    }\n"
            '    tracing::info!(command = "git");\n'
            '    command += "ignored";\n'
            "    command.output().unwrap();\n"
            "}\n"
        )
        result = self.run_guard("check-test-child-runners.py")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("fixture.rs:9:", result.stderr)
        # Waits before and after an ordinary reassignment are both re-execs.
        fixture.write_text(
            "fn f() {\n"
            "    let mut command = std::process::Command::new(std::env::current_exe().unwrap());\n"
            "    let _ = command.output();\n"
            '    command = std::process::Command::new("git");\n'
            "    let _ = command.output();\n"
            "}\n"
        )
        result = self.run_guard("check-test-child-runners.py")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual([int(line.split(":")[1]) for line in result.stderr.splitlines()], [3, 5])
        # Executable-path locals follow the same rule.
        fixture.write_text(
            "fn f() {\n"
            '    let mut exe = std::path::PathBuf::from("git");\n'
            "    exe = std::env::current_exe().unwrap();\n"
            "    std::process::Command::new(exe).status().unwrap();\n"
            "}\n"
        )
        result = self.run_guard("check-test-child-runners.py")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("fixture.rs:4:", result.stderr)
        fixture.write_text(
            "fn f() {\n"
            "    let mut exe = std::env::current_exe().unwrap();\n"
            '    exe = std::path::PathBuf::from("git");\n'
            "    std::process::Command::new(exe).status().unwrap();\n"
            "}\n"
        )
        result = self.run_guard("check-test-child-runners.py")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("fixture.rs:4:", result.stderr)

    def test_child_runner_let_statement_shadows_only_its_scope(self):
        shutil.copy2(SCRIPTS_ROOT / "test-guards/check-test-child-runners.py", self.scripts / "test-guards")
        (self.scripts / "test-guards/test-child-runner-allowlist.json").write_text("[]")
        fixture = self.root / "crates/example/tests/fixture.rs"
        fixture.parent.mkdir(parents=True)
        reexec = "std::process::Command::new(std::env::current_exe().unwrap())"
        ordinary = 'std::process::Command::new("git")'
        # Each body follows a re-exec `command` on line 2; the last line waits again.
        cases = {
            "same_scope": (f"let mut command = {ordinary};", []),
            "deferred": (f"let mut command; command = {ordinary};", []),
            "typed_deferred": (f"let mut command: Command; command = {ordinary};", []),
            "inner_block": (f"{{ let mut command = {ordinary}; command.output(); }}", [4]),
            # A condition's `let` is not a statement, so it never clears the name.
            "if_let": (f"if let command = {ordinary} {{}} let _ = 1;", [4]),
            "while_let": (f"while let command = {ordinary} {{ break; }} let _ = 1;", [4]),
            "let_chain": (f"if flag && let command = {ordinary} {{}} let _ = 1;", [4]),
            "if_let_reexec": (f"if let child = {reexec} {{ child.output(); }}", [3, 4]),
        }
        for case, (body, lines) in cases.items():
            with self.subTest(case=case):
                fixture.write_text(
                    f"fn f() {{\n    let mut command = {reexec};\n    {body}\n    command.output().unwrap();\n}}\n"
                )
                result = self.run_guard("check-test-child-runners.py")
                self.assertEqual(result.returncode, 1 if lines else 0, result.stdout + result.stderr)
                self.assertEqual([int(line.split(":")[1]) for line in result.stderr.splitlines()], lines)

    def test_child_runner_tokenizes_arithmetic_operators_without_splitting_compounds(self):
        import importlib.util

        spec = importlib.util.spec_from_file_location(
            "child_runner_guard", SCRIPTS_ROOT / "test-guards/check-test-child-runners.py"
        )
        guard = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(guard)
        tokens = guard.tokenize(
            "a + b - c / d % e ^ f -> g += h -= i /= j %= k ^= l // +\n/* - */"
        )
        punctuation = [token.text for token in tokens if token.kind == "punct"]
        self.assertEqual(punctuation, ["+", "-", "/", "%", "^", "->", "+=", "-=", "/=", "%=", "^="])

    def test_child_runner_keeps_reexec_across_conditional_reassignment(self):
        shutil.copy2(SCRIPTS_ROOT / "test-guards/check-test-child-runners.py", self.scripts / "test-guards")
        (self.scripts / "test-guards/test-child-runner-allowlist.json").write_text("[]")
        fixture = self.root / "crates/example/tests/fixture.rs"
        fixture.parent.mkdir(parents=True)
        for expr in ("std::env::current_exe().unwrap()", 'env!("CARGO_BIN_EXE_orbit")'):
            # (name, reexec initialiser, reexec value, ordinary value, wait)
            bindings = (
                ("command", f"std::process::Command::new({expr})", 'std::process::Command::new("git")',
                 "command.output().unwrap();"),
                ("exe", expr, 'std::path::PathBuf::from("git")',
                 "std::process::Command::new(&exe).output().unwrap();"),
            )
            for name, reexec, ordinary, wait in bindings:
                # Each body follows `let mut <name> = <initial>;` and precedes the wait.
                rejected = {
                    "if": (reexec, f"if flag {{ {name} = {ordinary}; }}"),
                    "if_without_semicolon": (reexec, f"if flag {{ {name} = {ordinary} }}"),
                    "nested_if": (reexec, f"if flag {{ if other {{ {name} = {ordinary}; }} }}"),
                    "unsafe_condition": (reexec, f"if unsafe {{ check() }} {{ {name} = {ordinary}; }}"),
                    "match_condition": (reexec, f"if let true = match flag {{ x => x }} {{ {name} = {ordinary}; }}"),
                    "struct_pattern": (reexec, f"if let Flag {{ on }} = flag {{ {name} = {ordinary}; }}"),
                    "shadowing_pattern": (reexec, f"if let {name} = {ordinary} {{}}"),
                    "match_arm": (reexec, f"match flag {{ true => {name} = {ordinary}, false => {{}} }}"),
                    "match_block_arm": (reexec, f"match flag {{ true => {{ {name} = {ordinary}; }} _ => {{}} }}"),
                    "guarded_arm": (reexec, f"match flag {{ x if x => {name} = {ordinary}, _ => (), }}"),
                    "early_return": (reexec, f"if flag {{ {name} = {ordinary}; return; }}"),
                    "let_else": (reexec, f"let Some(_) = flag else {{ {name} = {ordinary}; return; }};"),
                    "while": (reexec, f"while flag {{ {name} = {ordinary}; }}"),
                    "for": (reexec, f"for _ in 0..count {{ {name} = {ordinary}; }}"),
                    "loop": (reexec, f"loop {{ if flag {{ break; }} {name} = {ordinary}; }}"),
                    "if_else_reexec_first": (ordinary, f"if flag {{ {name} = {reexec}; }} else {{ {name} = {ordinary}; }}"),
                    "if_else_reexec_last": (ordinary, f"if flag {{ {name} = {ordinary}; }} else {{ {name} = {reexec}; }}"),
                    "else_if": (ordinary, f"if a {{ {name} = {ordinary}; }} else if b {{ {name} = {reexec}; }} "
                                          f"else {{ {name} = {ordinary}; }}"),
                    "match_reexec_first": (ordinary, f"match flag {{ true => {name} = {reexec}, "
                                                     f"false => {name} = {ordinary}, }}"),
                    "one_branch_keeps_it": (reexec, f"if a {{ {name} = {ordinary}; }} else if b {{}} "
                                                    f"else {{ {name} = {ordinary}; }}"),
                    "condition_block_body": (reexec, f"if {{ flag }} {{ {name} = {ordinary}; }}"),
                    "condition_block_shadow": (reexec, f"if {{ let {name} = {ordinary}; flag }} {{}}"),
                    "if_let_block_scrutinee": (reexec, f"if let true = {{ flag }} {{ {name} = {ordinary}; }}"),
                    "match_block_scrutinee": (reexec, f"match {{ flag }} {{ true => {name} = {ordinary}, false => {{}} }}"),
                    "nested_match_block_scrutinee": (reexec, f"if let true = match {{ flag }} {{ x => x }} "
                                                             f"{{ {name} = {ordinary}; }}"),
                    "labeled_condition_block_body": (reexec, f"if 'cond: {{ break 'cond flag }} "
                                                             f"{{ {name} = {ordinary}; }}"),
                    "negated_condition_block_body": (reexec, f"if !{{ flag }} {{ {name} = {ordinary}; }}"),
                    "while_block_condition_body": (reexec, f"while {{ flag }} {{ {name} = {ordinary}; }}"),
                    "for_block_iter_body": (reexec, f"for _ in {{ 0..count }} {{ {name} = {ordinary}; }}"),
                    "numeric_comparison": (reexec, f"if count > 0 {{ {name} = {ordinary}; }}"),
                    "numeric_equality": (reexec, f"if count == 0 {{ {name} = {ordinary}; }}"),
                    "inclusive_range": (reexec, f"for _ in 0..=3 {{ {name} = {ordinary}; }}"),
                    "char_equality": (reexec, f"if ch == 'a' {{ {name} = {ordinary}; }}"),
                    "byte_char_equality": (reexec, f"if ch == b'a' {{ {name} = {ordinary}; }}"),
                    "turbofish_scrutinee": (reexec, f"match None::<i32> {{ Some(_) => {name} = {ordinary}, None => {{}} }}"),
                    "nested_turbofish_scrutinee": (reexec, f"match None::<Option<i32>> {{ Some(_) => {name} = {ordinary}, None => {{}} }}"),
                    "const_block_turbofish_scrutinee": (reexec, f"match foo::<{{ 1 }}> {{ true => {name} = {ordinary}, false => {{}} }}"),
                    "if_let_turbofish_scrutinee": (reexec, f"if let Some(_) = None::<i32> {{ {name} = {ordinary}; }}"),
                    "match_as_pointer_generic_scrutinee": (reexec, f"match p as *const Vec<u8> {{ x if x.is_null() => {name} = {ordinary}, _ => {{}} }}"),
                    "if_let_as_generic_scrutinee": (reexec, f"if let Some(_) = opt as &Option<i32> {{ {name} = {ordinary}; }}"),
                    "while_let_as_generic_scrutinee": (reexec, f"while let Some(_) = opt as &Option<i32> {{ {name} = {ordinary}; break; }}"),
                    "match_as_dyn_generic_scrutinee": (reexec, f"match s as &dyn AsRef<str> {{ x if x.as_ref().is_empty() => {name} = {ordinary}, _ => {{}} }}"),
                    "for_as_generic_iterator": (reexec, f"for _ in v as &Vec<i32> {{ {name} = {ordinary}; }}"),
                    "match_as_nested_generic_scrutinee": (reexec, f"match p as *const Vec<Option<u8>> {{ x if x.is_null() => {name} = {ordinary}, _ => {{}} }}"),
                    "match_as_const_generic_scrutinee": (reexec, f"match p as *const Array<{{ 1 }}> {{ x if x.is_null() => {name} = {ordinary}, _ => {{}} }}"),
                    "match_as_char_const_generic_scrutinee": (reexec, f"match p as *const Tag<'x'> {{ x if x.is_null() => {name} = {ordinary}, _ => {{}} }}"),
                    "match_as_byte_const_generic_scrutinee": (reexec, f"match p as *const Tag<b'x'> {{ x if x.is_null() => {name} = {ordinary}, _ => {{}} }}"),
                    "match_as_positive_const_generic_scrutinee": (reexec, f"match p as *const Tag<1> {{ x if x.is_null() => {name} = {ordinary}, _ => {{}} }}"),
                    "match_as_signed_const_generic_scrutinee": (reexec, f"match p as *const Tag<-1> {{ x if x.is_null() => {name} = {ordinary}, _ => {{}} }}"),
                    "if_let_as_signed_const_generic_scrutinee": (reexec, f"if let Some(_) = opt as Tag<-1> {{ {name} = {ordinary}; }}"),
                    "signed_cast_less_than_if": (reexec, f"if x as i32 < -1 {{ {name} = {ordinary}; }}"),
                    "while_numeric_comparison": (reexec, f"while count > 0 {{ {name} = {ordinary}; }}"),
                    "comparison_block_operand_body": (reexec, f"if count > {{ limit }} {{ {name} = {ordinary}; }}"),
                    "turbofish_comparison_block_operand_body": (reexec, f"if a::<T> > {{ limit }} {{ {name} = {ordinary}; }}"),
                    "cast_comparisons_if": (reexec, f"if x as i32 == 0 && a < b && c > {{ limit }} {{ {name} = {ordinary}; }}"),
                    "cast_comparisons_while": (reexec, f"while x as i32 == 0 && a < b && c > {{ limit }} {{ {name} = {ordinary}; }}"),
                    "cast_comparisons_match": (reexec, f"match x as i32 == 0 && a < b && c > {{ limit }} {{ true => {name} = {ordinary}, _ => {{}} }}"),
                    "cast_comparisons_let_chain": (reexec, f"if let Some(_) = opt && x as i32 == 0 && a < b && c > {{ limit }} {{ {name} = {ordinary}; }}"),
                    "generic_cast_comparisons": (reexec, f"if p as *const Vec<u8> < q && b > {{ limit }} {{ {name} = {ordinary}; }}"),
                    "cast_cross_statement": (reexec, f"if x as i32 == 0 && a < b {{ {name} = {ordinary}; }} let _ = c > {{ limit }};"),
                }
                for operator, label in (("+", "add"), ("-", "subtract"), ("/", "divide"),
                                        ("%", "remainder"), ("^", "xor")):
                    rejected[f"{label}_literal_block_operand"] = (
                        reexec, f"if count == 1 {operator} {{ 2 }} {{ {name} = {ordinary}; }}"
                    )
                    rejected[f"{label}_identifier_block_operand"] = (
                        reexec, f"if count == a {operator} {{ 2 }} {{ {name} = {ordinary}; }}"
                    )
                    rejected[f"{label}_range_block_operand"] = (
                        reexec, f"for _ in 0..=1 {operator} {{ 2 }} {{ {name} = {ordinary}; }}"
                    )
                rejected["arithmetic_match_scrutinee"] = (
                    reexec, f"match 1 + {{ 2 }} {{ 3 => {name} = {ordinary}, _ => {{}} }}"
                )
                rejected["arithmetic_if_let_scrutinee"] = (
                    reexec, f"if let 3 = 1 + {{ 2 }} {{ {name} = {ordinary}; }}"
                )
                rejected["arithmetic_while_condition"] = (
                    reexec, f"while count == 1 + {{ 2 }} {{ {name} = {ordinary}; }}"
                )
                # An ordinary value on every path still does not clear the re-exec.
                reassigned = {
                    "unconditional": f"{name} = {ordinary};",
                    "plain_block": f"{{ {name} = {ordinary}; }}",
                    "after_branch": f"if flag {{}} {name} = {ordinary};",
                    "every_if_branch": f"if flag {{ {name} = {ordinary}; }} else {{ {name} = {ordinary}; }}",
                    "every_match_arm": f"match flag {{ true => {name} = {ordinary}, _ => {{ {name} = {ordinary}; }} }}",
                    "if_condition_block": f"if {{ {name} = {ordinary}; flag }} {{}}",
                    "if_condition_block_with_body": f"if {{ {name} = {ordinary}; flag }} {{ let _ = 1; }}",
                    "if_let_block_scrutinee": f"if let true = {{ {name} = {ordinary}; flag }} {{}}",
                    "match_block_scrutinee": f"match {{ {name} = {ordinary}; flag }} {{ true => {{}}, false => {{}} }}",
                    "while_condition_block": f"while {{ {name} = {ordinary}; flag }} {{}}",
                    "for_iter_block": f"for _ in {{ {name} = {ordinary}; 0..count }} {{}}",
                    "labeled_condition_block": f"if 'cond: {{ {name} = {ordinary}; break 'cond flag }} {{}}",
                    "comparison_block_operand": f"if count > {{ {name} = {ordinary}; limit }} {{}}",
                    "as_cast_less_than_block_operand": f"if x as i32 < {{ {name} = {ordinary}; limit }} {{}}",
                    "as_cast_greater_than_block_operand": f"if x as i32 > {{ {name} = {ordinary}; limit }} {{}}",
                    "cast_cross_statement_operand": f"if x as i32 == 0 && a < b {{ let _ = 1; }} let _ = c > {{ {name} = {ordinary}; limit }};",
                    "generic_cast_comparison_operand": f"if p as *const Vec<u8> < {{ {name} = {ordinary}; q }} {{}}",
                    "turbofish_comparison_block_operand": f"if a::<T> > {{ {name} = {ordinary}; limit }} {{}}",
                    "every_turbofish_match_arm": f"match None::<i32> {{ Some(_) => {name} = {ordinary}, None => {{ {name} = {ordinary}; }} }}",
                    "every_signed_const_generic_match_arm": f"match p as *const Tag<-1> {{ x if x.is_null() => {name} = {ordinary}, _ => {{ {name} = {ordinary}; }} }}",
                }
                for operator, label in (("+", "add"), ("-", "subtract"), ("/", "divide"),
                                        ("%", "remainder"), ("^", "xor")):
                    reassigned[f"{label}_condition_block_operand"] = (
                        f"if count == 1 {operator} {{ {name} = {ordinary}; 2 }} {{}}"
                    )
                for case, (initial, body) in rejected.items():
                    with self.subTest(case=case, name=name, expr=expr):
                        fixture.write_text(
                            f"fn f() {{\n    let mut {name} = {initial};\n    {body}\n    {wait}\n}}\n"
                        )
                        result = self.run_guard("check-test-child-runners.py")
                        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                        self.assertEqual([int(line.split(":")[1]) for line in result.stderr.splitlines()], [4])
                for case, body in reassigned.items():
                    with self.subTest(case=case, name=name, expr=expr):
                        fixture.write_text(
                            f"fn f() {{\n    let mut {name} = {reexec};\n    {body}\n    {wait}\n}}\n"
                        )
                        result = self.run_guard("check-test-child-runners.py")
                        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                        self.assertEqual([int(line.split(":")[1]) for line in result.stderr.splitlines()], [4])
                # A replacement does not clear the re-exec inside its own branch either.
                with self.subTest(case="inside_branches", name=name, expr=expr):
                    fixture.write_text(
                        f"fn f() {{\n    let mut {name} = {reexec};\n"
                        f"    if flag {{\n        {name} = {ordinary};\n        {wait}\n        return;\n"
                        f"    }} else {{\n        {wait}\n    }}\n}}\n"
                    )
                    result = self.run_guard("check-test-child-runners.py")
                    self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                    self.assertEqual([int(line.split(":")[1]) for line in result.stderr.splitlines()], [5, 8])
                # Parameters have no `let`, and a deferred `let` has no initialiser.
                for case, head in (("parameter", f"fn f(mut {name}: T) {{\n\n"),
                                   ("deferred", f"fn f() {{\n    let {name};\n")):
                    with self.subTest(case=case, name=name, expr=expr):
                        fixture.write_text(
                            head + f"    if flag {{ {name} = {reexec}; }} else {{ {name} = {ordinary}; }}\n"
                            f"    {wait}\n}}\n"
                        )
                        result = self.run_guard("check-test-child-runners.py")
                        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                        self.assertIn("fixture.rs:4:", result.stderr)

    def test_durability_guard_checks_pragma_set_and_set_and_check(self):
        fixture = self.root / "crates/example/src/lib.rs"
        fixture.parent.mkdir(parents=True)
        good_calls = (
            'conn.pragma_update(None, "synchronous", sqlite_synchronous("FULL"));\n'
            'pragma::set(conn, "synchronous", &orbit_common::fs::io::sqlite_synchronous("FULL"));\n'
            'pragma::set_and_check(&conn, "SYNCHRONOUS", &crate::fs::io::sqlite_synchronous("NORMAL"));\n'
            'pragma::set(conn, "synchronous", &fs_io::sqlite_synchronous("NORMAL"));\n'
        )
        fixture.write_text(good_calls)
        good = self.run_guard("check-durability-syncs.py")
        self.assertEqual(good.returncode, 0, good.stderr)
        fixture.write_text(good_calls +
                           'pragma::set(conn, "synchronous", &"FULL");\n'
                           'pragma::set_and_check(conn, "SYNCHRONOUS", 1);\n')
        bad = self.run_guard("check-durability-syncs.py")
        self.assertEqual(bad.returncode, 1, bad.stderr)
        self.assertEqual([int(line.split(":")[2]) for line in bad.stderr.splitlines()], [5, 6])

    def test_child_runner_multiline_string_does_not_hide_reexec(self):
        """A string literal spanning lines is one string, so its `}` line cannot close the function."""
        shutil.copy2(SCRIPTS_ROOT / "test-guards/check-test-child-runners.py", self.scripts / "test-guards")
        (self.scripts / "test-guards/test-child-runner-allowlist.json").write_text("[]")
        fixture = self.root / "crates/example/tests/fixture.rs"
        fixture.parent.mkdir(parents=True)
        fixture.write_text(
            "fn reexec() {\n"
            "    let note = \"{\n"
            "}\n"
            "\";\n"
            "    std::process::Command::new(std::env::current_exe().unwrap()).output().unwrap();\n"
            "}\n"
        )
        result = self.run_guard("check-test-child-runners.py")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("crates/example/tests/fixture.rs:5:", result.stderr)

    def test_static_allows_run_child_test_and_rejects_stale_exception(self):
        """The same re-exec passes through run_child_test; a leftover exception fails."""
        self.prepare_ci()
        shutil.copy2(SCRIPTS_ROOT / "test-guards/check-test-child-runners.py", self.scripts / "test-guards")
        allowlist = self.scripts / "test-guards/test-child-runner-allowlist.json"
        allowlist.write_text("[]")
        fixture = self.root / "crates/example/tests/fixture.rs"
        fixture.parent.mkdir(parents=True)
        fixture.write_text(
            "fn reexec() {\n"
            "    let mut command = std::process::Command::new(std::env::current_exe().unwrap());\n"
            "    orbit_common::test_env::run_child_test(&mut command);\n"
            "}\n"
            "fn within() {\n"
            "    let mut command = std::process::Command::new(env!(\"CARGO_BIN_EXE_orbit\"));\n"
            "    orbit_common::test_env::run_child_test_within(&mut command);\n"
            "}\n"
            "fn prose() {\n"
            "    let note = \"Command::new(std::env::current_exe()).output()\";\n"
            "    // Command::new(std::env::current_exe()).spawn()\n"
            "    let _ = note;\n"
            "    std::process::Command::new(\"git\").output().unwrap();\n"
            "}\n"
        )
        result = self.run_guard("ci-guardrails.sh", "--static")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        fixture.write_text("")
        exception = dict(path="crates/example/tests/fixture.rs", function="reexec",
                         call=".output()", ordinal=0, reason="bounded fixture")
        allowlist.write_text(json.dumps([exception]))
        result = self.run_guard("check-test-child-runners.py")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("stale test-child-runner exception", result.stderr)
        exception["reason"] = ""
        fixture.write_text(
            "fn reexec() {\n"
            "    std::process::Command::new(std::env::current_exe().unwrap()).output().unwrap();\n"
            "}\n"
        )
        allowlist.write_text(json.dumps([exception]))
        result = self.run_guard("check-test-child-runners.py")
        self.assertEqual(result.returncode, 1, result.stderr)

    def test_fast_propagates_desktop_ui_failure(self):
        self.prepare_ci()
        self.write_executable(self.scripts / "mcp/check-desktop-ui.sh", "#!/bin/bash\nexit 17\n")
        result = self.run_guard("ci-guardrails.sh", "--fast")
        self.assertEqual(result.returncode, 17)

    def test_fast_propagates_doc_link_failure(self):
        self.prepare_ci()
        self.write_executable(self.scripts / "docs/check-doc-links.py", "#!/bin/bash\nexit 18\n")
        result = self.run_guard("ci-guardrails.sh", "--fast")
        self.assertEqual(result.returncode, 18)

    def test_fast_invokes_web_blocking_handler_check(self):
        self.prepare_ci()
        self.write_executable(
            self.scripts / "architecture/check-web-blocking-handlers.py",
            '''#!/usr/bin/env python3
import json, os, sys
with open(os.environ["GUARD_TEST_LOG"], "a") as log:
    log.write(json.dumps(["check-web-blocking-handlers.py"] + sys.argv[1:]) + "\\n")
''',
        )
        result = self.run_guard("ci-guardrails.sh", "--fast")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertIn(["check-web-blocking-handlers.py"], calls)

    def test_web_blocking_guard_sees_eager_arguments_and_block_setup(self):
        api = self.root / "crates/orbit-web/src/api"
        api.mkdir(parents=True)
        (api / "fixture.rs").write_text(
            'trait Handler { async fn declared(); }\n'
            'fn synchronous() { state.pin(); }\n'
            'async fn offloaded() {\n'
            '    /* outer /* inner */ state.pin(); { */\n'
            '    blocking("label", move || state.pin()).await;\n'
            '}\n'
            'async fn eager() {\n'
            '    blocking_join(state.pin(), move || state.hosts()).await;\n'
            '    host_blocking("label", {\n'
            '        let pinned = state.pin();\n'
            '        move || state.hosts()\n'
            '    }).await;\n'
            '}\n'
            'async fn nested_offload() {\n'
            '    blocking({\n'
            '        tokio::task::spawn_blocking(move || state.hosts());\n'
            '        "label"\n'
            '    }, move || other_state.pin()).await;\n'
            '}\n'
        )
        result = self.run_guard("check-web-blocking-handlers.py")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("fixture.rs:8: async fn eager calls state.pin()", result.stderr)
        self.assertIn("fixture.rs:10: async fn eager calls state.pin()", result.stderr)
        self.assertEqual(result.stderr.count("fixture.rs:"), 2, result.stderr)

    def test_web_blocking_guard_keeps_offload_closure_across_nested_turbofish_generics(self):
        api = self.root / "crates/orbit-web/src/api"
        api.mkdir(parents=True)
        (api / "fixture.rs").write_text(
            'async fn offloaded() {\n'
            '    blocking("label", move || Result::<Vec<u8>, String>::Ok(state.pin())).await;\n'
            '}\n'
            'async fn eager_argument() {\n'
            '    blocking_join(state.pin(), move || Result::<Vec<u8>, String>::Ok(1)).await;\n'
            '}\n'
            'async fn eager_statement() {\n'
            '    let _ = Result::<Vec<u8>, String>::Ok(1);\n'
            '    let pinned = state.pin();\n'
            '}\n'
        )
        result = self.run_guard("check-web-blocking-handlers.py")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("fixture.rs:5: async fn eager_argument calls state.pin()", result.stderr)
        self.assertIn("fixture.rs:9: async fn eager_statement calls state.pin()", result.stderr)
        self.assertEqual(result.stderr.count("fixture.rs:"), 2, result.stderr)

    def test_fast_invokes_codeql_extension_schema_check(self):
        self.prepare_ci()
        self.write_executable(
            self.scripts / "codeql/check-codeql-extension-schema.py",
            '''#!/usr/bin/env python3
import json, os, sys
with open(os.environ["GUARD_TEST_LOG"], "a") as log:
    log.write(json.dumps(["check-codeql-extension-schema.py"] + sys.argv[1:]) + "\\n")
''',
        )
        result = self.run_guard("ci-guardrails.sh", "--fast")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertIn(["check-codeql-extension-schema.py"], calls)

    def test_fast_invokes_dashboard_vendor_check(self):
        self.prepare_ci()
        self.write_executable(
            self.scripts / "dashboard/check-dashboard-vendor.py",
            '''#!/usr/bin/env python3
import json, os, sys
with open(os.environ["GUARD_TEST_LOG"], "a") as log:
    log.write(json.dumps(["check-dashboard-vendor.py"] + sys.argv[1:]) + "\\n")
''',
        )
        result = self.run_guard("ci-guardrails.sh", "--fast")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertIn(["check-dashboard-vendor.py"], calls)

    def test_full_still_checks_workflow_test_matches(self):
        # The full run lists the workflow's filtered tests from one workspace
        # build (the artifacts the nextest pass reuses), never from a
        # per-package `cargo test -p` build. [DANI-10428]
        self.prepare_ci()
        env_log = self.root / "cargo-env.log"
        self.env["GUARD_TEST_ENV_LOG"] = str(env_log)
        result = self.run_guard("ci-guardrails.sh")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        folded = ["test", "--workspace", "--bins", "--tests", "--examples", "--locked",
                  "--no-run", "--timings", "--message-format", "json"]
        self.assertIn(folded, calls)
        observed = [json.loads(line) for line in env_log.read_text().splitlines()]
        lint = {
            "RUSTC_WORKSPACE_WRAPPER": "clippy-driver",
            "CLIPPY_ARGS": "-A__CLIPPY_HACKERY__clippy::disallowed_methods__CLIPPY_HACKERY__",
        }
        builds = [row for row in observed if row["argv"] == folded]
        self.assertEqual([{key: row[key] for key in ("argv", *lint)} for row in builds],
                         [dict(argv=folded, **lint)])
        # The workspace test listing runs in the main shell; nextest keeps its priority.
        # Cargo fingerprints this environment. The nextest listing must see
        # exactly the folded build's values, or it recompiles every workspace
        # member before it can run.
        listing = [row for row in observed if row["argv"][:2] == ["nextest", "list"]]
        self.assertEqual(len(listing), 1, observed)
        foreground = {key: listing[0][key] for key in ("idle", "nice", "nice_attempted")}
        self.assertFalse(any("--doc" in row["argv"] for row in observed), observed)
        for row in listing:
            self.assertEqual({key: row[key] for key in lint}, lint, row)
        # Documentation runs under the one lint environment, so it
        # reuses that pass's check of the workspace instead of repeating it.
        # Production code denies clippy::disallowed_methods through the
        # crate-root attributes, which override this `-A`.
        production = [row for row in observed if row["argv"][:1] in (["check"], ["doc"])]
        self.assertEqual([row["argv"][0] for row in production], ["check", "doc"], observed)
        for row in production:
            self.assertEqual({key: row[key] for key in lint}, lint, row)
        # The production clippy and documentation chain overlaps the
        # tests only at lowered priority, so it cannot take CPU time from their
        # deadline assertions; the tests themselves keep normal priority. The
        # workflow test build is lowered too: it overlaps the exclusive suites.
        background = [*production, *builds]
        self.assertEqual(len(background), 3, observed)
        for row in background:
            self.assert_runs_lowered(row, foreground)
        runs = [row for row in observed if row["argv"][:2] == ["nextest", "run"]]
        self.assertEqual(len(runs), 1, observed)
        self.assertEqual({key: runs[0][key] for key in foreground}, foreground)
        self.assertTrue(all(row["RUSTC_WORKSPACE_WRAPPER"] is None
                            for row in observed if row["argv"][:1] == ["metadata"]))
        self.assertIn(["fixture-test-bin", "--list", "fixture_test"], calls)
        self.assertNotIn("-p", [argument for call in calls for argument in call])

    def test_check_commands_lower_themselves_when_parent_renice_is_denied(self):
        # Reproduce the macOS worker restriction without depending on the
        # host sandbox: no idle scheduler and no priority changes to parents.
        self.prepare_ci()
        for command in ("chrt", "renice"):
            self.write_executable(self.bin / command, "#!/bin/sh\nexit 1\n")
        env_log = self.root / "cargo-env.log"
        self.env["GUARD_TEST_ENV_LOG"] = str(env_log)
        result = self.run_guard("ci-guardrails.sh", "--checks")
        self.assertEqual(result.returncode, 0, result.stderr)
        observed = [json.loads(line) for line in env_log.read_text().splitlines()]
        foreground = next(row for row in observed if row["argv"][0] == "fmt")
        self.assertEqual(foreground["nice"], os.getpriority(os.PRIO_PROCESS, 0))
        background = [row for row in observed
                      if row["argv"][0] in ("check", "test", "doc")]
        self.assertEqual(len(background), 3, observed)
        for row in background:
            # Without the idle class only nice remains, so it must be attempted.
            self.assertFalse(row["idle"], row)
            self.assertTrue(row["nice_attempted"], row)
            self.assert_runs_lowered(row, foreground)

    def test_split_ci_modes_together_run_the_full_ci_work(self):
        """The hosted test-build and Check jobs split the full run between them."""
        self.prepare_ci()
        # The Check runner installs cargo-deny. Make presence deterministic:
        # an installed host tool previously made the empty-helper assertion
        # fail, while hosts without it never exercised the supply-chain phase.
        self.write_executable(self.bin / "cargo-deny", "#!/bin/sh\nexit 0\n")
        self.init_ci_git()
        env_log = self.root / "cargo-env.log"
        self.env["GUARD_TEST_ENV_LOG"] = str(env_log)
        folded = ["test", "--workspace", "--bins", "--tests", "--examples", "--locked",
                  "--no-run", "--timings", "--message-format", "json"]
        archive = str(self.root / "nextest-archive.tar.zst")
        archive_call = ["nextest", "archive", "--locked", "--workspace", "--bins", "--tests",
                        "--zstd-level=-7", "--archive-file", archive]

        # --test-archive: the folded build, then the archive the shards run.
        # No guard, check or test runs.
        result = self.run_guard("ci-guardrails.sh", "--test-archive", archive,
                                env_overrides={"NEXTEST_SHARDS": "3"})
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertIn(folded, calls)
        self.assertLess(calls.index(folded), calls.index(archive_call), calls)
        self.assertFalse(any(call[:2] == ["nextest", "run"] or call[:1] in (["fmt"], ["check"], ["doc"])
                             or "--doc" in call for call in calls), calls)
        self.assertEqual({path.name for path in self.guard_calls.iterdir()} - {"require-python.sh"},
                         set(), "no repository guard, self-test or partition guard runs")
        phases = re.findall(r"ci-guardrails-phase: (\S+) wall_seconds=\d+ exit=(\d+)", result.stderr)
        self.assertEqual(phases, [("workflow-test-list-build", "0"), ("workspace-test-archive", "0")])
        # The archive must reuse the folded build, not rebuild it.
        observed = [json.loads(line) for line in env_log.read_text().splitlines()]
        archived = [row for row in observed if row["argv"] == archive_call]
        self.assertEqual([row["RUSTC_WORKSPACE_WRAPPER"] for row in archived], ["clippy-driver"])

        # --test-partitions: only the partition guard, over that archive.
        self.log.write_text("")
        result = self.run_guard("ci-guardrails.sh", "--test-partitions", archive,
                                env_overrides={"NEXTEST_SHARDS": "3"})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.log.read_text().splitlines()), 1,
                         "the partition guard neither builds nor archives; it extracts once")
        self.assertEqual((self.guard_calls / "check-nextest-partitions.py").read_text().splitlines(),
                         ["--shards", "3", *self.partition_listing(archive)])
        # Hosted CI has three required shard jobs but five partitions: two
        # additional test runners run one each. An explicit partition
        # count takes precedence over the legacy shard-count fallback above.
        result = self.run_guard("ci-guardrails.sh", "--test-partitions", archive,
                                env_overrides={"NEXTEST_SHARDS": "3", "NEXTEST_PARTITIONS": "5"})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.guard_calls / "check-nextest-partitions.py").read_text().splitlines(),
                         ["--shards", "5", *self.partition_listing(archive)])
        # An `affected:` scope lists the shards' package filter and admits
        # empty shards.
        result = self.run_guard("ci-guardrails.sh", "--test-partitions", archive,
                                env_overrides={"NEXTEST_PARTITIONS": "5",
                                               "CI_TEST_SCOPE": "affected:orbit-cli,orbit-exec"})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.guard_calls / "check-nextest-partitions.py").read_text().splitlines(),
                         ["--shards", "5", "--allow-empty", *self.partition_listing(archive),
                          "-E", "package(orbit-cli) | package(orbit-exec)"])
        self.assertEqual({path.name for path in self.guard_calls.iterdir()} - {"require-python.sh"},
                         {"check-nextest-partitions.py"}, "no repository guard or self-test runs")
        phases = re.findall(r"ci-guardrails-phase: (\S+) wall_seconds=\d+ exit=(\d+)", result.stderr)
        self.assertEqual(phases, [("workspace-test-archive-extract", "0"), ("workspace-test-partitions", "0")])
        # A partition gap fails the job with the guard's status.
        self.write_executable(self.scripts / "ci/check-nextest-partitions.py", "#!/bin/sh\nexit 7\n")
        result = self.run_guard("ci-guardrails.sh", "--test-partitions", archive,
                                env_overrides={"NEXTEST_SHARDS": "3"})
        self.assertEqual(result.returncode, 7, result.stderr)
        self.assertIn("ci-guardrails-phase: workspace-test-partitions wall_seconds=", result.stderr)

        # --checks: formatting, production Clippy, documentation and the
        # Apple-target type-check, with no guard, self-test, test
        # build or nextest. The type-check uses plain rustc.
        for call in self.guard_calls.iterdir():
            call.unlink()
        self.log.write_text("")
        env_log.write_text("")
        result = self.run_guard("ci-guardrails.sh", "--checks")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual({path.name for path in self.guard_calls.iterdir()} - {"require-python.sh"},
                         {"cargo-deny.sh"}, "Check runs the supply-chain helper; guards run in their own job")
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertNotIn(folded, calls)
        self.assertFalse(any(call[:1] == ["nextest"] for call in calls), calls)
        apple = ["check", "--workspace", "--lib", "--bins", "--tests", "--target", "aarch64-apple-darwin"]
        production = ["check", "--workspace", "--lib", "--bins", "--message-format=json"]
        documentation = ["doc", "--no-deps", "--workspace", "--message-format=json"]
        for expected in (["fmt", "--all", "--", "--check"], production, documentation, apple):
            self.assertIn(expected, calls)
        self.assertLess(calls.index(documentation), calls.index(apple))
        self.assertFalse(any("--doc" in call for call in calls), calls)
        checks_env = [json.loads(line) for line in env_log.read_text().splitlines()]
        apple_rows = [row for row in checks_env if row["argv"] == apple]
        self.assertEqual(len(apple_rows), 1, checks_env)
        self.assertIsNone(apple_rows[0]["RUSTC_WORKSPACE_WRAPPER"])
        self.assertIsNone(apple_rows[0]["CLIPPY_ARGS"])
        phases = dict(re.findall(r"ci-guardrails-phase: (\S+) wall_seconds=\d+ exit=(\d+)", result.stderr))
        for phase in ("fmt", "clippy-production", "documentation", "apple-target-check", "supply-chain"):
            self.assertEqual(phases.get(phase), "0", result.stderr)
        self.assertNotIn("repository-guards", phases)

        # The hosted split: --checks-core and --checks-apple together run the
        # Cargo commands and phases of --checks, each exactly once.
        def cargo_checks():
            return [call for call in map(json.loads, self.log.read_text().splitlines())
                    if call[:1] in (["fmt"], ["check"], ["doc"])]

        def phase_names(stderr):
            return re.findall(r"ci-guardrails-phase: (\S+) wall_seconds=\d+ exit=0", stderr)

        whole_calls, whole_phases = cargo_checks(), phase_names(result.stderr)
        split = {}
        for mode in ("--checks-core", "--checks-apple"):
            for call in self.guard_calls.iterdir():
                call.unlink()
            self.log.write_text("")
            result = self.run_guard("ci-guardrails.sh", mode)
            self.assertEqual(result.returncode, 0, result.stderr)
            split[mode] = cargo_checks(), phase_names(result.stderr)
            self.assertEqual({path.name for path in self.guard_calls.iterdir()} - {"require-python.sh"},
                             {"cargo-deny.sh"} if mode == "--checks-core" else set())
        self.assertEqual(split["--checks-apple"], ([apple], ["apple-target-check"]))
        apple_rows = [row for row in map(json.loads, env_log.read_text().splitlines()) if row["argv"] == apple]
        self.assertEqual([(row["RUSTC_WORKSPACE_WRAPPER"], row["CLIPPY_ARGS"]) for row in apple_rows],
                         [(None, None)] * 2, "--checks and --checks-apple each run it once, on plain rustc")
        self.assertNotIn(apple, split["--checks-core"][0])
        for whole, part in ((whole_calls, 0), (whole_phases, 1)):
            self.assertCountEqual(split["--checks-core"][part] + split["--checks-apple"][part], whole)

        # --guards: every repository guard and self-test, and no Cargo build.
        self.log.write_text("")
        result = self.run_guard("ci-guardrails.sh", "--guards")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_self_tests(True)
        self.assertTrue((self.guard_calls / "test-ci-download-verified.py").exists())
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertFalse(any(call[:1] in (["fmt"], ["check"], ["doc"], ["nextest"]) or folded == call
                             for call in calls), calls)
        phases = dict(re.findall(r"ci-guardrails-phase: (\S+) wall_seconds=\d+ exit=(\d+)", result.stderr))
        self.assertEqual(phases, {"guard-pool": "0", "exclusive-self-tests": "0", "repository-guards": "0"},
                         result.stderr)
        self.assertEqual((self.guard_calls / "test-qa-full-sweep.py").read_text().split(), ["--check"])
        # The check chain shares the host with the exclusive suites, so it runs
        # lowered like the build it replaces there.
        observed = [json.loads(line) for line in env_log.read_text().splitlines()]
        formatting = next(row for row in observed if row["argv"][:1] == ["fmt"])
        for row in observed:
            if row["argv"][:1] in (["check"], ["doc"]):
                self.assert_runs_lowered(row, formatting)

        # The two hosted routes must execute the same guard set exactly once.
        # Each runner performs its own Python preflight; it is not guard work.
        def counts():
            return {p.name.removesuffix(".count"): len(p.read_text().splitlines())
                    for p in self.guard_counts.glob("*.count") if p.name != "require-python.sh.count"}

        def assert_once(observed):
            self.assertTrue(all(count == 1 for count in observed.values()), observed)

        all_counts = counts()
        assert_once(all_counts)
        all_guards = set(all_counts)
        result = self.run_guard("ci-guardrails.sh", "--guards-core")
        self.assertEqual(result.returncode, 0, result.stderr)
        core_counts = counts()
        assert_once(core_counts)
        self.assertEqual(core_counts.get("check-rust-module-order.py"), 1)
        core_guards = set(core_counts)
        repeated_core = dict(core_counts)
        repeated_core[next(iter(repeated_core))] += 1
        with self.assertRaises(AssertionError):
            assert_once(repeated_core)
        result = self.run_guard("ci-guardrails.sh", "--guards-qa")
        self.assertEqual(result.returncode, 0, result.stderr)
        qa_counts = counts()
        assert_once(qa_counts)
        qa_guards = set(qa_counts)
        repeated_qa = dict(qa_counts)
        repeated_qa[next(iter(repeated_qa))] += 1
        with self.assertRaises(AssertionError):
            assert_once(repeated_qa)
        self.assertEqual(core_guards | qa_guards, all_guards)
        self.assertFalse(core_guards & qa_guards, "hosted routes must not duplicate a guard")
        self.assertEqual(qa_guards, {"test-qa-full-sweep.py"})
        self.assertIn("qa-guards wall_seconds=", result.stderr)
        self.write_executable(self.scripts / "qa/test-qa-full-sweep.py", "#!/bin/sh\nexit 23\n")
        result = self.run_guard("ci-guardrails.sh", "--guards-qa")
        self.assertEqual(result.returncode, 23, result.stderr)
        self.assertRegex(result.stderr, r"qa-guards wall_seconds=\d+ exit=23")

    def test_an_affected_scope_builds_and_archives_only_its_build_set(self):
        """A pull request's `affected:` scope narrows the folded build and the
        archive to the selection's build set, and lets shards be empty; a
        selection the checkout cannot build takes the workspace path."""
        self.prepare_ci()
        archive = str(self.root / "nextest-archive.tar.zst")
        self.write_executable(self.scripts / "ci/ci-test-affected.py", '#!/usr/bin/env python3\n'
                              'import os, sys\n'
                              'assert sys.argv[1:] == ["--test-build-packages", "orbit-types"], sys.argv\n'
                              'print(os.environ["GUARD_TEST_BUILD_SET"])\n')
        cases = (
            ("orbit-types\n-p orbit-types --bins --tests\nfeature anchors: none",
             ["-p", "orbit-types"], ["--allow-empty"]),
            ("workspace\n--workspace --bins --tests\nthis checkout has no crate orbit-types",
             ["--workspace"], []),
            ("", ["--workspace"], []),
        )
        for build_set, selection, partition_options in cases:
            with self.subTest(build_set=build_set.split("\n", 1)[0]):
                self.log.write_text("")
                result = self.run_guard("ci-guardrails.sh", "--test-archive", archive, env_overrides={
                    "NEXTEST_SHARDS": "3", "CI_TEST_SCOPE": "affected:orbit-types",
                    "GUARD_TEST_BUILD_SET": build_set})
                self.assertEqual(result.returncode, 0, result.stderr)
                calls = [json.loads(line) for line in self.log.read_text().splitlines()]
                self.assertIn(["test", *selection, "--bins", "--tests", "--examples", "--locked", "--no-run", "--timings",
                               "--message-format", "json"], calls)
                self.assertIn(["nextest", "archive", "--locked", *selection, "--bins", "--tests",
                               "--zstd-level=-7", "--archive-file", archive], calls)
                result = self.run_guard("ci-guardrails.sh", "--test-partitions", archive,
                                        env_overrides={"NEXTEST_SHARDS": "3"})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual((self.guard_calls / "check-nextest-partitions.py").read_text().splitlines(),
                                 ["--shards", "3", *partition_options, *self.partition_listing(archive)])

    def test_macos_check_defaults_to_per_package_listing(self):
        # Without --workspace-build (the macOS job and local runs, whose `-p`
        # artifacts are already warm) the per-package listing is unchanged.
        self.prepare_ci()
        result = self.run_guard("check-ci-macos.sh")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertEqual(calls, [["test", "-p", "orbit-types", "--locked", "fixture_test", "--", "--list"]])

    def test_macos_check_requires_a_manual_start_and_no_push(self):
        # The native macOS checks run only on request: by hand, or on a labeled
        # pull request. Exercise the public guard with trigger counterfactuals.
        by_hand, push = "must be startable by hand", "must not run on pushes"
        for event, refusals in (
            ("  workflow_dispatch:\n", ()),
            ("  pull_request:\n    types: [opened]\n  workflow_dispatch:\n", ()),
            ("  pull_request:\n", (by_hand,)),
            ("  workflow_dispatch:\n  push:\n    branches: [main]\n", (push,)),
            ("  push:\n    branches: [main, agent-main]\n", (by_hand, push)),
        ):
            with self.subTest(event=event):
                self.prepare_ci()
                workflow = self.root / ".github/workflows/ci-macos.yml"
                workflow.write_text(workflow.read_text().replace("  workflow_dispatch:\n", event))
                result = self.run_guard("check-ci-macos.sh")
                self.assertEqual(result.returncode, 1 if refusals else 0, result.stdout + result.stderr)
                for refusal in (by_hand, push):
                    self.assertEqual(refusal in result.stderr, refusal in refusals, result.stderr)

    def test_macos_check_requires_the_label_on_every_mac_job(self):
        condition = ("    if: ${{ github.event_name == 'workflow_dispatch' || "
                     "contains(github.event.pull_request.labels.*.name, 'mac-ci') }}\n")
        for line, accepted in ((condition, True), ("", False),
                               (condition.replace("mac-ci", "macos"), False)):
            with self.subTest(condition=line):
                self.prepare_ci()
                workflow = self.root / ".github/workflows/ci-macos.yml"
                workflow.write_text(workflow.read_text().replace(
                    "  test:\n", "  test:\n" + line + "    runs-on: macos-latest\n"))
                result = self.run_guard("check-ci-macos.sh")
                self.assertEqual(result.returncode, 0 if accepted else 1, result.stdout + result.stderr)
                if not accepted:
                    self.assertIn("must require the pull request label mac-ci", result.stderr)

    def test_macos_check_forwards_target_selectors_and_exact_to_the_listing(self):
        self.prepare_ci()
        self.set_targets(("process", "test", ["update::runs"]), ("other", "test", ["update::runs"]))
        self.set_macos_step("cargo test --no-fail-fast -p orbit-types --locked update:: --test process"
                            " -- --exact --nocapture")
        result = self.run_guard("check-ci-macos.sh")
        self.assertEqual(result.returncode, 1, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertEqual(calls, [["test", "-p", "orbit-types", "--locked", "--test", "process",
                                  "update::", "--", "--list", "--exact"]])

    def test_macos_check_rejects_filter_matching_only_in_another_test_binary(self):
        # `--test process` matches nothing when the module moved to another
        # binary, even though the package still has a matching test elsewhere.
        for workspace_build in ([], ["--workspace-build"]):
            with self.subTest(workspace_build=bool(workspace_build)):
                self.prepare_ci()
                self.set_targets(("process", "test", ["other::runs"]), ("tool", "test", ["update::runs"]))
                self.set_macos_step("cargo test -p orbit-types --locked update:: --test process")
                result = self.run_guard("check-ci-macos.sh", *workspace_build)
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn("matched zero tests: orbit-types update:: --test process", result.stderr)

    def test_macos_check_rejects_filter_matching_only_as_substring_under_exact(self):
        for workspace_build in ([], ["--workspace-build"]):
            with self.subTest(workspace_build=bool(workspace_build)):
                self.prepare_ci()
                self.set_targets(("tool", "test", ["plugin_cli_group::lockfile_upgrade_renamed"]))
                self.set_macos_step("cargo test -p orbit-types --locked plugin_cli_group::lockfile_upgrade"
                                    " --test tool -- --exact")
                result = self.run_guard("check-ci-macos.sh", *workspace_build)
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn("matched zero tests", result.stderr)

    def test_macos_check_accepts_filters_that_the_selected_target_runs(self):
        for workspace_build in ([], ["--workspace-build"]):
            with self.subTest(workspace_build=bool(workspace_build)):
                self.prepare_ci()
                self.set_targets(("process", "test", ["update::runs"]),
                                 ("tool", "test", ["plugin_cli_group::lockfile_upgrade"]))
                self.set_macos_step("cargo test -p orbit-types --locked update:: --test process\n"
                                    "      - run: cargo test -p orbit-types --locked"
                                    " plugin_cli_group::lockfile_upgrade --test tool -- --exact")
                result = self.run_guard("check-ci-macos.sh", *workspace_build)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_macos_check_rejects_missing_selected_target_in_workspace_build(self):
        self.prepare_ci()
        self.set_targets(("tool", "test", ["update::runs"]))
        self.set_macos_step("cargo test -p orbit-types --locked update:: --test process")
        result = self.run_guard("check-ci-macos.sh", "--workspace-build")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("no test binary matching --test process", result.stderr)

    def test_workspace_build_failure_names_the_rendered_lint_diagnostic(self):
        # `--message-format json` moves rustc's diagnostics to stdout as
        # `compiler-message` objects, and stderr keeps only cargo's summary. A
        # failed all-targets lint must still name its lint, file and line.
        self.prepare_ci()
        rendered = ("error: this expression creates a reference which is immediately dereferenced\n"
                    "  --> crates/orbit-types/tests/fixture.rs:3:13\n"
                    "  = note: `#[deny(clippy::needless_borrow)]` on by default")
        self.env["GUARD_TEST_RENDERED"] = rendered
        self.write_executable(self.bin / "cargo", '''#!/usr/bin/env python3
import json, os, sys
if sys.argv[1] == "metadata":
    print(open(os.environ["GUARD_TEST_METADATA"]).read())
    raise SystemExit(0)
print(json.dumps({"reason": "compiler-message", "message": {
    "level": "error", "rendered": os.environ["GUARD_TEST_RENDERED"]}}))
print("error: could not compile `orbit-types` (lib test) due to 1 previous error", file=sys.stderr)
raise SystemExit(101)
''')
        result = self.run_guard("check-ci-macos.sh", "--workspace-build")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn(rendered, result.stderr)

    def test_macos_check_rejects_unknown_flags(self):
        self.prepare_ci()
        for arguments in (["--fast"], ["--packages", "orbit-types"]):
            with self.subTest(arguments=arguments):
                result = self.run_guard("check-ci-macos.sh", *arguments)
                self.assertEqual(result.returncode, 2)
                self.assertIn("usage:", result.stderr)

    def test_macos_check_lists_only_the_filters_of_an_affected_build(self):
        # A filter naming a crate outside the build set lists nothing: that
        # crate's tests did not change, and is not built.
        self.prepare_ci()
        result = self.run_guard("check-ci-macos.sh", "--workspace-build", "--packages", "orbit-web")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("orbit-types fixture_test names a crate outside this build; not listed", result.stdout)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertIn(["test", "-p", "orbit-web", "--bins", "--tests", "--examples", "--locked", "--no-run", "--timings",
                       "--message-format", "json"], calls)
        self.assertFalse(any(call[:1] == ["fixture-test-bin"] for call in calls), calls)

    def test_full_invokes_cargo_deny_guard(self):
        self.prepare_ci()
        # The gate is soft-presence: stub the tool so the test does not depend
        # on the host having cargo-deny installed.
        self.write_executable(self.bin / "cargo-deny", "#!/bin/bash\nexit 0\n")
        self.write_executable(
            self.scripts / "release/cargo-deny.sh",
            '''#!/usr/bin/env python3
import json, os, sys
with open(os.environ["GUARD_TEST_LOG"], "a") as log:
    log.write(json.dumps(["cargo-deny.sh"] + sys.argv[1:]) + "\\n")
''',
        )
        result = self.run_guard("ci-guardrails.sh")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertIn(["cargo-deny.sh", "check"], calls)

    def dependency_result(self, owner, dependency, kind=None):
        # The guard fails closed on an absent scan path; the empty layout is
        # shared with test-check-dependency-direction.py, each suite keeping its
        # own temporary root.
        dependency_guard_fixture.create_scan_layout(self.root)
        (self.root / "Cargo.toml").write_text(
            '[workspace]\n[workspace.dependencies]\ntempfile = "3"\n'
        )
        manifests = {}
        for name in {owner, dependency}:
            path = self.root / f"{name}.toml"
            path.touch()
            manifests[name] = str(path)
        packages = [dict(id=name, name=name, manifest_path=manifest,
                         dependencies=([dict(name=dependency, kind=kind)] if name == owner else []))
                    for name, manifest in manifests.items()]
        self.metadata.write_text(json.dumps(dict(workspace_members=list(manifests), packages=packages)))
        return self.run_guard("check-dependency-direction.sh")

    def test_dependency_direction_fails_when_ripgrep_is_missing(self):
        without_rg = self.root / "without-rg"
        without_rg.mkdir()
        shutil.copy(shutil.which("dirname"), without_rg / "dirname")

        result = self.run_guard("check-dependency-direction.sh",
                                env_overrides={"PATH": str(without_rg)})

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("ripgrep (rg) is required; install it before running", result.stderr)
        self.assertNotIn("dependency direction guard passed", result.stdout)

    def test_allowed_dependency_on_native_bash(self):
        result = self.dependency_result("orbit-common", "orbit-types")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("dependency direction guard passed", result.stdout)

    def test_forbidden_dependency_names_owning_manifest(self):
        result = self.dependency_result("orbit-types", "orbit-common")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"forbidden dependency 'orbit-common' found in {self.root}/orbit-types.toml", result.stdout)

    def test_dev_only_dependency_rejects_production_edge(self):
        result = self.dependency_result("orbit-cli", "orbit-exec")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("must remain dev-only", result.stdout)

    def test_dev_only_dependency_accepts_test_edge(self):
        result = self.dependency_result("orbit-cli", "orbit-exec", "dev")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_workspace_dependency_must_be_inherited(self):
        self.dependency_result("orbit-common", "orbit-types")
        manifest = self.root / "orbit-common.toml"
        manifest.write_text('[dev-dependencies]\ntempfile = "3"\n')
        result = self.run_guard("check-dependency-direction.sh")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("dev-dependencies.tempfile must inherit", result.stdout)

        manifest.write_text('[dev-dependencies]\ntempfile.workspace = true\n')
        result = self.run_guard("check-dependency-direction.sh")
        self.assertEqual(result.returncode, 0, result.stderr)

    def stub_host_os(self, host_os):
        """Stub `uname -s` for check-goldens.sh. None makes uname fail."""
        if host_os is None:
            self.write_executable(self.bin / "uname", "#!/bin/sh\nexit 1\n")
        else:
            self.write_executable(
                self.bin / "uname",
                f"#!/bin/sh\nprintf '%s\\n' {shlex.quote(host_os)}\n")

    def stub_goldens_cargo(self):
        """Install a cargo stub whose leg outcome env vars select.

        GUARD_TEST_ZERO_LEGS / GUARD_TEST_FAIL_LEGS hold one leg per line as
        comma-separated argv tokens that must all appear for the leg to match;
        GUARD_TEST_NO_SUMMARY=1 prints no harness summary."""
        self.write_executable(self.bin / "cargo", '''#!/usr/bin/env python3
import json, os, sys
with open(os.environ["GUARD_TEST_LOG"], "a") as log:
    log.write(json.dumps(sys.argv[1:]) + "\\n")
def legs(name):
    return [line.split(",") for line in os.environ.get(name, "").splitlines() if line]
def matches(spec):
    return any(all(token in sys.argv for token in leg) for leg in legs(spec))
if matches("GUARD_TEST_FAIL_LEGS"):
    print("test golden_case ... FAILED")
    print("test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; "
          "0 filtered out; finished in 0.00s")
    raise SystemExit(101)
if os.environ.get("GUARD_TEST_NO_SUMMARY") == "1":
    raise SystemExit(0)
passed = 0 if matches("GUARD_TEST_ZERO_LEGS") else 1
print(f"test result: ok. {passed} passed; 0 failed; 0 ignored; "
      "0 measured; 0 filtered out; finished in 0.00s")
''')

    def test_goldens_runs_mcp_conformance_and_cli_snapshot_tests(self):
        self.stub_host_os("Linux")
        result = self.run_guard("check-goldens.sh")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        # Every leg carries a single filter: libtest runs the union of its
        # filters, so a second filter would mask a dead first one (ORB-24436).
        self.assertEqual(
            calls,
            [
                [
                    "test",
                    "-p",
                    "orbit-core",
                    "-p",
                    "orbit-cli",
                    "--test",
                    "ci_failure_goldens",
                    "ci_failure_fixture_goldens",
                    "--",
                    "--exact",
                ],
                [
                    "test",
                    "-p",
                    "orbit-tools",
                    "-p",
                    "orbit-cli",
                    "--test",
                    "tools",
                    "--",
                    "public_tool_surface::github_log_goldens::",
                ],
                [
                    "test",
                    "-p",
                    "orbit-tools",
                    "-p",
                    "orbit-cli",
                    "--test",
                    "tools",
                    "--",
                    "mcp_definitions::",
                ],
                ["test", "-p", "orbit-cli", "--test", "output", "--", "help_goldens::"],
                ["test", "-p", "orbit-cli", "--test", "output", "--", "output_goldens::"],
                [
                    "test",
                    "-p",
                    "orbit-cli",
                    "--test",
                    "mcp",
                    "mcp_roundtrip::mcp_serve_tools_list_matches_production_snapshot",
                    "--",
                    "--exact",
                ],
                [
                    "test",
                    "-p",
                    "orbit-mcp",
                    "-p",
                    "orbit-cli",
                    "--test",
                    "boundary",
                    "role_surface::role_surface_budget",
                    "--",
                    "--exact",
                ],
                [
                    "test",
                    "-p",
                    "orbit-cli",
                    "--bin",
                    "orbit",
                    "entry::tests::help_row::every_short_help_row_fits_one_short_line",
                    "--",
                    "--exact",
                ],
                [
                    "test",
                    "-p",
                    "orbit-cli",
                    "--bin",
                    "orbit",
                    "entry::tests::help_row::every_option_shares_one_line_with_its_text",
                    "--",
                    "--exact",
                ],
                [
                    "test",
                    "-p",
                    "orbit-mcp",
                    "-p",
                    "orbit-cli",
                    "--test",
                    "boundary",
                    "property_description::advertised_property_descriptions_stay_within_length_bound",
                    "--",
                    "--exact",
                ],
                [
                    "test",
                    "-p",
                    "orbit-cli",
                    "--test",
                    "mcp",
                    "mcp_roundtrip::role_tools_list_descriptions_and_byte_budgets",
                    "--",
                    "--exact",
                ],
                [
                    "test",
                    "-p",
                    "orbit-exec",
                    "-p",
                    "orbit-cli",
                    "--test",
                    "sandbox_profile_goldens",
                ],
                [
                    "test",
                    "-p",
                    "orbit-core",
                    "-p",
                    "orbit-cli",
                    "--test",
                    "sandbox_profile_goldens",
                ],
                ["test", "-p", "orbit-store", "-p", "orbit-cli", "--lib",
                 "driver::sqlite::host::schema::tests::ledger::registry::store_schema_prefix_goldens",
                 "--", "--exact"],
                ["test", "-p", "orbit-store", "-p", "orbit-cli", "--lib",
                 "driver::sqlite::host::schema::tests::ledger::registry::task_registry_schema_prefix_goldens",
                 "--", "--exact"],
            ],
        )

    def test_goldens_update_sets_regeneration_env_vars(self):
        self.stub_host_os("Linux")
        self.write_executable(
            self.bin / "cargo",
            '''#!/usr/bin/env python3
import json, os, sys
with open(os.environ["GUARD_TEST_LOG"], "a") as log:
    log.write(json.dumps({
        "argv": sys.argv[1:],
        "help": os.environ.get("ORBIT_UPDATE_HELP_GOLDENS"),
        "output": os.environ.get("ORBIT_UPDATE_OUTPUT_GOLDENS"),
        "mcp": os.environ.get("ORBIT_MCP_UPDATE_SNAPSHOT"),
        "sandbox": os.environ.get("ORBIT_UPDATE_SANDBOX_GOLDENS"),
        "logs": os.environ.get("ORBIT_UPDATE_LOG_GOLDENS"),
        "store_schema": os.environ.get("ORBIT_UPDATE_STORE_SCHEMA_GOLDENS"),
    }) + "\\n")
print("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s")
''',
        )
        result = self.run_guard("check-goldens.sh", "--update")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertEqual(len(calls), 15)
        for call in calls:
            self.assertEqual(call["help"], "1")
            self.assertEqual(call["output"], "1")
            self.assertEqual(call["mcp"], "1")
            self.assertEqual(call["sandbox"], "1")
            self.assertEqual(call["logs"], "1")
            self.assertEqual(call["store_schema"], "1")

    def test_goldens_rejects_unknown_flags(self):
        result = self.run_guard("check-goldens.sh", "--fast")
        self.assertEqual(result.returncode, 2)
        self.assertIn("usage: check-goldens.sh [--update]", result.stderr)

    def test_goldens_without_summary_fails(self):
        # A successful cargo with no harness summary is missing evidence,
        # not a pass. check-goldens.sh runs under `set -euo pipefail`, so
        # the first summary-less leg's refusal exits the script: only that
        # first refusal is exercised here, not all fourteen legs.
        self.write_executable(
            self.bin / "cargo",
            '#!/usr/bin/env python3\nimport json, os, sys\n'
            'with open(os.environ["GUARD_TEST_LOG"], "a") as log:\n'
            '    log.write(json.dumps(sys.argv[1:]) + "\\n")\n',
        )
        result = self.run_guard("check-goldens.sh")
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("no test-result summary", result.stderr)

    def test_goldens_dead_filter_beside_live_filter_fails(self):
        """A dead filter must fail even when a sibling filter matches (ORB-24436).

        libtest runs the union of its filters and prints one aggregate
        summary per binary, so a leg passing two filters to one invocation
        reports passes while one filter matches nothing. The fake cargo
        below emulates that union: every golden filter matches a canned
        test except ``mcp_definitions::``."""
        self.write_executable(
            self.bin / "cargo",
            '''#!/usr/bin/env python3
import json, os, sys
with open(os.environ["GUARD_TEST_LOG"], "a") as log:
    log.write(json.dumps(sys.argv[1:]) + "\\n")
LIVE = [
    "ci_failure_fixture_goldens",
    "public_tool_surface::github_log_goldens::case_one",
    "help_goldens::case_help",
    "output_goldens::case_output",
    "mcp_roundtrip::mcp_serve_tools_list_matches_production_snapshot",
    "entry::tests::help_row::every_short_help_row_fits_one_short_line",
    "entry::tests::help_row::every_option_shares_one_line_with_its_text",
    "property_description::advertised_property_descriptions_stay_within_length_bound",
    "mcp_roundtrip::role_tools_list_descriptions_and_byte_budgets",
    "sandbox_profile_goldens_case",
    "driver::sqlite::host::schema::tests::ledger::registry::store_schema_prefix_goldens",
    "driver::sqlite::host::schema::tests::ledger::registry::task_registry_schema_prefix_goldens",
]
args = sys.argv[2:]
split = args.index("--") if "--" in args else len(args)
cargo_args, libtest_args = args[:split], args[split + 1:]
exact = "--exact" in libtest_args
filters = []
index = 0
while index < len(cargo_args):
    token = cargo_args[index]
    if token in ("-p", "--test", "--bin"):
        index += 2
        continue
    if not token.startswith("-"):
        filters.append(token)
    index += 1
filters += [token for token in libtest_args if not token.startswith("-")]
if not filters:
    matched = list(LIVE)
elif exact:
    matched = [test for test in LIVE if test in filters]
else:
    matched = [test for test in LIVE if any(f in test for f in filters)]
for test in matched:
    print(f"test {test} ... ok")
print(f"test result: ok. {len(matched)} passed; 0 failed; 0 ignored; "
      "0 measured; 0 filtered out; finished in 0.00s")
''',
        )
        result = self.run_guard("check-goldens.sh")
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("matched zero tests", result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertIn(
            ["test", "-p", "orbit-tools", "-p", "orbit-cli",
             "--test", "tools", "--", "mcp_definitions::"],
            calls,
            "the dead filter must run in its own invocation to be judged alone",
        )

    def test_goldens_dead_length_bound_filter_fails(self):
        """A dead length-bound filter must fail the golden script (F2026-12-361).

        Mirrors the dead-filter test above with the new short-help bound
        filter removed from the live set: the script must refuse the
        zero-match leg instead of passing vacuously."""
        self.write_executable(
            self.bin / "cargo",
            '''#!/usr/bin/env python3
import json, os, sys
with open(os.environ["GUARD_TEST_LOG"], "a") as log:
    log.write(json.dumps(sys.argv[1:]) + "\\n")
LIVE = [
    "ci_failure_fixture_goldens",
    "public_tool_surface::github_log_goldens::case_one",
    "mcp_definitions::case_live",
    "help_goldens::case_help",
    "output_goldens::case_output",
    "mcp_roundtrip::mcp_serve_tools_list_matches_production_snapshot",
    "role_surface::role_surface_budget",
    "property_description::advertised_property_descriptions_stay_within_length_bound",
    "mcp_roundtrip::role_tools_list_descriptions_and_byte_budgets",
    "sandbox_profile_goldens_case",
    "driver::sqlite::host::schema::tests::ledger::registry::store_schema_prefix_goldens",
    "driver::sqlite::host::schema::tests::ledger::registry::task_registry_schema_prefix_goldens",
]
args = sys.argv[2:]
split = args.index("--") if "--" in args else len(args)
cargo_args, libtest_args = args[:split], args[split + 1:]
exact = "--exact" in libtest_args
filters = []
index = 0
while index < len(cargo_args):
    token = cargo_args[index]
    if token in ("-p", "--test", "--bin"):
        index += 2
        continue
    if not token.startswith("-"):
        filters.append(token)
    index += 1
filters += [token for token in libtest_args if not token.startswith("-")]
if not filters:
    matched = list(LIVE)
elif exact:
    matched = [test for test in LIVE if test in filters]
else:
    matched = [test for test in LIVE if any(f in test for f in filters)]
for test in matched:
    print(f"test {test} ... ok")
print(f"test result: ok. {len(matched)} passed; 0 failed; 0 ignored; "
      "0 measured; 0 filtered out; finished in 0.00s")
''',
        )
        result = self.run_guard("check-goldens.sh")
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("matched zero tests", result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertIn(
            ["test", "-p", "orbit-cli",
             "--bin", "orbit",
             "entry::tests::help_row::every_short_help_row_fits_one_short_line",
             "--", "--exact"],
            calls,
            "the dead length-bound filter must run in its own invocation to be judged alone",
        )

    def test_goldens_missing_sandbox_target_fails(self):
        """A deleted sandbox golden target must fail even if the other package still has one.

        Cargo exits 0 when any selected package has the named --test target, so
        one invocation of both packages would pass after either file was removed.
        The stub below reproduces that: a combined orbit-exec and orbit-core
        invocation still reports a pass, and an invocation whose only non-anchor
        package is the missing one exits the way Cargo does.
        """
        self.stub_host_os("Linux")
        self.write_executable(
            self.bin / "cargo",
            '''#!/usr/bin/env python3
import json, os, sys
with open(os.environ["GUARD_TEST_LOG"], "a") as log:
    log.write(json.dumps(sys.argv[1:]) + "\\n")
args = sys.argv[1:]
packages = []
index = 0
while index < len(args):
    if args[index] == "-p" and index + 1 < len(args):
        packages.append(args[index + 1])
        index += 2
        continue
    index += 1
missing = os.environ["MISSING_SANDBOX_PACKAGE"]
owners = {"orbit-exec", "orbit-core"}
if ("sandbox_profile_goldens" in args and missing in packages
        and not owners <= set(packages)):
    print(f"error: no test target named `sandbox_profile_goldens` in `{missing}`", file=sys.stderr)
    raise SystemExit(101)
print("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s")
''',
        )
        for missing in ("orbit-exec", "orbit-core"):
            with self.subTest(missing=missing):
                self.log.write_text("")
                result = self.run_guard(
                    "check-goldens.sh",
                    env_overrides={"MISSING_SANDBOX_PACKAGE": missing},
                )
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn(
                    "no test target named `sandbox_profile_goldens`",
                    result.stdout + result.stderr,
                )

    def test_goldens_skips_linux_only_sandbox_target_on_darwin(self):
        """On Darwin the orbit-core sandbox golden has no tests (F2026-12-477).

        The script must say it skips that one target, still run the same-named
        orbit-exec target and both store schema goldens after it, and exit 0."""
        self.stub_host_os("Darwin")
        result = self.run_guard("check-goldens.sh")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(
            "skipping orbit-core sandbox_profile_goldens on Darwin",
            result.stdout)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertEqual(len(calls), 14)
        self.assertNotIn(
            ["test", "-p", "orbit-core", "-p", "orbit-cli",
             "--test", "sandbox_profile_goldens"],
            calls)
        self.assertIn(
            ["test", "-p", "orbit-exec", "-p", "orbit-cli",
             "--test", "sandbox_profile_goldens"],
            calls)
        for store_filter in (
                "driver::sqlite::host::schema::tests::ledger::registry::"
                "store_schema_prefix_goldens",
                "driver::sqlite::host::schema::tests::ledger::registry::"
                "task_registry_schema_prefix_goldens"):
            self.assertIn(
                ["test", "-p", "orbit-store", "-p", "orbit-cli", "--lib",
                 store_filter, "--", "--exact"],
                calls)

    def test_goldens_linux_only_sandbox_target_zero_tests_fails_on_linux(self):
        """On Linux a zero-test orbit-core sandbox golden still fails."""
        self.stub_host_os("Linux")
        self.stub_goldens_cargo()
        result = self.run_guard(
            "check-goldens.sh",
            env_overrides={
                "GUARD_TEST_ZERO_LEGS": "orbit-core,sandbox_profile_goldens"})
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("matched zero tests", result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertIn(
            ["test", "-p", "orbit-core", "-p", "orbit-cli",
             "--test", "sandbox_profile_goldens"],
            calls)
        self.assertNotIn(
            ["test", "-p", "orbit-store", "-p", "orbit-cli", "--lib",
             "driver::sqlite::host::schema::tests::ledger::registry::"
             "store_schema_prefix_goldens", "--", "--exact"],
            calls)

    def test_goldens_other_target_zero_tests_fails_on_darwin(self):
        """The Darwin skip covers only orbit-core: a zero-test orbit-exec
        sandbox golden (same target name, with macOS cases) still fails."""
        self.stub_host_os("Darwin")
        self.stub_goldens_cargo()
        result = self.run_guard(
            "check-goldens.sh",
            env_overrides={
                "GUARD_TEST_ZERO_LEGS": "orbit-exec,sandbox_profile_goldens"})
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("matched zero tests", result.stderr)
        self.assertNotIn("skipping orbit-core", result.stdout)

    def test_goldens_without_summary_fails_on_darwin(self):
        """A run with no test-result summary still fails on a non-Linux host."""
        self.stub_host_os("Darwin")
        self.stub_goldens_cargo()
        result = self.run_guard(
            "check-goldens.sh", env_overrides={"GUARD_TEST_NO_SUMMARY": "1"})
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("no test-result summary", result.stderr)

    def test_goldens_failing_golden_fails_on_darwin(self):
        """A failing golden still fails the script on a non-Linux host."""
        self.stub_host_os("Darwin")
        self.stub_goldens_cargo()
        result = self.run_guard(
            "check-goldens.sh",
            env_overrides={"GUARD_TEST_FAIL_LEGS": "ci_failure_goldens"})
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("FAILED", result.stdout)

    def test_goldens_unknown_host_os_runs_linux_only_target(self):
        """An unrecognised or unreadable host OS runs the target (fail closed):
        its zero-test result fails instead of being skipped."""
        self.stub_goldens_cargo()
        core_call = ["test", "-p", "orbit-core", "-p", "orbit-cli",
                     "--test", "sandbox_profile_goldens"]
        for host_os in ("BogusOS", None):
            with self.subTest(host_os=host_os):
                self.stub_host_os(host_os)
                self.log.write_text("")
                result = self.run_guard(
                    "check-goldens.sh",
                    env_overrides={
                        "GUARD_TEST_ZERO_LEGS":
                            "orbit-core,sandbox_profile_goldens"})
                self.assertNotEqual(result.returncode, 0,
                                    result.stdout + result.stderr)
                self.assertIn("matched zero tests", result.stderr)
                self.assertNotIn("skipping orbit-core",
                                 result.stdout + result.stderr)
                calls = [json.loads(line)
                         for line in self.log.read_text().splitlines()]
                self.assertIn(core_call, calls)

    def use_real_ripgrep(self):
        real_rg = shutil.which("rg")
        self.assertIsNotNone(real_rg, "ripgrep not installed")
        self.write_executable(self.bin / "rg", f'#!/bin/sh\nexec {shlex.quote(real_rg)} "$@"\n')

    def redaction_fixture_targets(self):
        # The targets block holds a parenthesised comment, so collect the
        # array line by line up to its closing `)` rather than splitting on
        # the first parenthesis.
        text = (SCRIPTS_ROOT / "architecture/check-artifact-redaction-guardrail.sh").read_text()
        lines = text.splitlines()
        start = next(i for i, line in enumerate(lines) if line.strip() == "targets=(")
        end = next(i for i in range(start, len(lines)) if lines[i].strip() == ")")
        return re.findall(r'"([^"]+)"', "\n".join(lines[start + 1:end]))

    def write_clean_redaction_tree(self, targets, skip=()):
        for target in targets:
            if target in skip:
                continue
            path = self.root / target
            if target.endswith(".rs"):
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("// clean fixture\n")
            else:
                path.mkdir(parents=True, exist_ok=True)
                (path / "clean.rs").write_text("// clean fixture\n")

    def test_artifact_redaction_guard_fails_closed(self):
        """A missing scan target must fail even when a violation is present."""
        if not shutil.which("rg"):
            self.skipTest("ripgrep not installed")
        self.use_real_ripgrep()
        targets = self.redaction_fixture_targets()
        self.assertGreaterEqual(len(targets), 2, "guard lists scan targets")
        missing = targets[1]
        present = next(t for t in targets if t != missing and t.endswith(".rs"))
        self.write_clean_redaction_tree(targets, skip=(missing,))
        (self.root / present).write_text("fn redact_local() {}\n")
        result = self.run_guard("check-artifact-redaction-guardrail.sh")
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(missing, result.stderr)
        # With every target present the violation still fails the guard.
        missing_path = self.root / missing
        missing_path.parent.mkdir(parents=True, exist_ok=True)
        missing_path.write_text("// clean fixture\n")
        result = self.run_guard("check-artifact-redaction-guardrail.sh")
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("redact", result.stdout + result.stderr)
        # A clean tree with all targets present passes.
        (self.root / present).write_text("// clean fixture\n")
        result = self.run_guard("check-artifact-redaction-guardrail.sh")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_artifact_redaction_guidance_names_existing_module(self):
        """A rejected local helper must be pointed at a redaction module that exists."""
        if not shutil.which("rg"):
            self.skipTest("ripgrep not installed")
        self.use_real_ripgrep()
        targets = self.redaction_fixture_targets()
        self.write_clean_redaction_tree(targets)
        present = next(t for t in targets if t.endswith(".rs"))
        (self.root / present).write_text("fn redact_local() {}\n")
        result = self.run_guard("check-artifact-redaction-guardrail.sh")
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        namespaces = re.findall(r"orbit_common::[\w:]+", result.stderr)
        self.assertTrue(namespaces, f"guidance names no orbit_common namespace:\n{result.stderr}")
        crate_src = SCRIPTS.parents[1] / "crates/orbit-common/src"
        for namespace in namespaces:
            module = crate_src.joinpath(*namespace.removeprefix("orbit_common::").split("::"))
            resolves = module.with_name(module.name + ".rs").is_file() or (module / "mod.rs").is_file()
            self.assertTrue(resolves, f"guidance names a module that does not exist: {namespace}")

    def write_clean_terminal_tree(self):
        cli_src = self.root / "crates/orbit-cli/src"
        (cli_src / "output/common/tests").mkdir(parents=True, exist_ok=True)
        (cli_src / "output/common/sink.rs").write_text("pub fn sink() {}\n")
        (cli_src / "output/common/tests/sink.rs").write_text("// clean fixture\n")
        (cli_src / "lib.rs").write_text("// clean fixture\n")
        return cli_src

    def test_terminal_state_guard_fails_closed(self):
        """A missing search root must fail instead of passing silently."""
        if not shutil.which("rg"):
            self.skipTest("ripgrep not installed")
        self.use_real_ripgrep()
        result = self.run_guard("check-terminal-state-guard.sh")
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("missing search root", result.stderr)
        cli_src = self.write_clean_terminal_tree()
        result = self.run_guard("check-terminal-state-guard.sh")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        (cli_src / "bad.rs").write_text("fn f() { let _ = IsTerminal; }\n")
        result = self.run_guard("check-terminal-state-guard.sh")
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("terminal state queried outside the output sink",
                      result.stdout + result.stderr)
        for source in ('fn f() { let _ = std::env::var("TERM"); }\n',
                       'fn f() { let _ = unsafe { libc::isatty(1) }; }\n'):
            with self.subTest(source=source):
                (cli_src / "bad.rs").write_text(source)
                result = self.run_guard("check-terminal-state-guard.sh")
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("terminal state queried outside the output sink",
                              result.stdout + result.stderr)
        (cli_src / "bad.rs").write_text('fn f() { let _ = Column::new("TERM"); }\n')
        result = self.run_guard("check-terminal-state-guard.sh")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


    def test_terminal_state_guard_cleans_scan_files_on_term(self):
        source = self.root / "crates/orbit-cli/src"
        source.mkdir(parents=True)
        temporary = self.root / "terminal-tmp"
        temporary.mkdir()
        self.write_executable(self.bin / "rg", '#!/bin/sh\nkill -TERM "$PPID"\n')
        result = self.run_guard("check-terminal-state-guard.sh", env_overrides={"TMPDIR": str(temporary)})
        self.assertEqual(result.returncode, 143, result.stdout + result.stderr)
        self.assertEqual(list(temporary.iterdir()), [])


class SelfTestSelectionTests(unittest.TestCase):
    """Table-driven check of per-self-test selection over the real declarations."""

    EVERY = frozenset(self_test_inventory.SELF_TEST_INPUTS)
    # (changed path, self-tests it must select, self-tests it must not select).
    # One row per self-test input class of ci-self-test-inputs.sh. EVERY means
    # the path selects every declared self-test.
    DEPENDENCY_DIRECTION = "architecture/test-check-dependency-direction.py"
    TABLE = (
        ("scripts/ci/ci-await-jobs.py", EVERY - {DEPENDENCY_DIRECTION}, {DEPENDENCY_DIRECTION}),
        ("scripts/docs/check-doc-links.py", EVERY - {DEPENDENCY_DIRECTION}, {DEPENDENCY_DIRECTION}),
        ("scripts/pilot-fixtures/cases.yaml", EVERY - {DEPENDENCY_DIRECTION}, {DEPENDENCY_DIRECTION}),
        *((path, {"architecture/test-check-dependency-direction.py"}, ()) for path in (
            "scripts/architecture/test-check-dependency-direction.py",
            "scripts/architecture/check-dependency-direction.sh",
            "scripts/architecture/dependency_guard_fixture.py",
            "scripts/architecture/dependency_guard_batches.py",
            "scripts/architecture/app_order.py",
            "scripts/architecture/rust_source.py",
            "scripts/architecture/check-architecture-ratchet.py",
            "scripts/ci/guard_scratch.py",
            "crates/orbit-engine/src/executor/automation/vcs/new/module.rs",
        )),
        (".github/workflows/ci.yml",
         {"ci/test-ci-download-verified.py", "ci/test-pr-state-workflows.py",
          "ci/test-ci-fast-guards.py", "ci/test-ci-test-affected.py",
          "release/test-release-readiness-adapter.py"},
         {"architecture/test-check-dependency-direction.py", "plugins/test-validate-agent-plugin.sh",
          "release/test-release-workflow.py", "ci/test-website-workflow.py"}),
        (".github/workflows/release.yml", {"release/test-release-workflow.py"},
         {"ci/test-ci-download-verified.py"}),
        (".github/workflows/smoke-npm-install.yml", {"release/test-release-workflow.py"}, ()),
        (".github/workflows/website-check.yml", {"ci/test-website-workflow.py"}, ()),
        (".github/workflows/publish-mcp-registry.yml",
         {"release/test-mcp-registry-publish-workflow.sh"}, ()),
        (".github/codeql/codeql-config.yml",
         {"codeql/test-codeql-rust-local.py", "codeql/test-codeql-production-paths.py",
          "codeql/test-codeql-extension-schema.py"},
         {"ci/test-pr-state-workflows.py"}),
        ("plugin/skills/orbit/references/tool-surface-decisions-acts.md",
         {"plugins/test-validate-agent-plugin.sh", "plugins/test-validate-codex-plugin.sh",
          "ci/test-ci-fast-guards.py"},
         {"architecture/test-check-dependency-direction.py", "ci/test-pr-state-workflows.py",
          "ci/test-ci-download-verified.py", "codeql/test-codeql-rust-local.py"}),
        ("plugin/skills/orbit-setup/references/configuration-review.md",
         {"codeql/test-codeql-rust-local.py"}, ()),
        ("npm/package.json",
         {"plugins/test-validate-agent-plugin.sh", "release/test-check-npm-package.py",
          "release/test-installer-security.sh", "release/test-release-workflow.py",
          "qa/test-qa-full-sweep.py"}, ()),
        (".agents/plugins/marketplace.json", {"plugins/test-validate-codex-plugin.sh"},
         {"plugins/test-validate-agent-plugin.sh"}),
        (".claude-plugin/marketplace.json", {"plugins/test-validate-agent-plugin.sh"},
         {"plugins/test-validate-codex-plugin.sh"}),
        ("docs/standards/STD-01-cli-surface/STD-01.md",
         {"ci/test-ci-fast-guards.py", "codeql/test-codeql-production-paths.py"},
         {"architecture/test-check-dependency-direction.py"}),
        ("docs/standards/check.sh", {"ci/test-ci-fast-guards.py"}, ()),
        ("AGENTS.md", {"ci/test-ci-fast-guards.py", "codeql/test-codeql-production-paths.py"}, ()),
        ("CLAUDE.md", {"ci/test-ci-fast-guards.py"}, ()),
        ("Cargo.toml",
         {"architecture/test-check-unused-dependencies.py", "rust-style/test-rust-source-order.py",
          "build/test-compiler-cache.sh", "ci/test-ci-test-affected.py",
          "ci/test-ci-lint-affected.py"},
         {"architecture/test-check-dependency-direction.py", "plugins/test-validate-agent-plugin.sh"}),
        ("Cargo.lock", {"build/test-compiler-cache.sh", "ci/test-ci-test-affected.py"}, ()),
        ("rust-toolchain.toml", {"ci/test-pr-state-workflows.py"}, ()),
        (".cargo/config.toml",
         {"build/test-compiler-cache.sh", "build/test-compiler-cache-namespaces.sh"}, ()),
        (".config/nextest.toml", {"build/test-cpu-utilisation.py"}, ()),
        ("clippy.toml", {"ci/test-ci-lint-affected.py", "rust-style/test-rust-source-order.py"}, ()),
        ("Makefile",
         {"build/test-build-budget.sh", "release/test-make-install.py", "ci/test-ci-fast-guards.py"},
         ()),
        (".gitignore", {"build/test-gitignore-bytecode.py"},
         {"ci/test-pr-state-workflows.py", "architecture/test-check-dependency-direction.py"}),
        ("install.sh", {"release/test-installer-security.sh"}, ()),
        ("RELEASING.md",
         {"release/test-release-promotion.py", "release/test-release-readiness-adapter.py"}, ()),
        ("docs/runbooks/RB-15-release.md", {"release/test-release-promotion.py"}, ()),
        ("crates/orbit-core/assets/activities/task_pilot.yaml",
         {"pilot-fixtures/test-pilot-fixtures.py"}, ()),
        ("docs/design/task-pilot/specs/instruction-core.md",
         {"pilot-fixtures/test-pilot-fixtures.py"}, ()),
        ("server.json",
         {"release/test-check-npm-package.py", "release/test-mcp-registry-publish-workflow.sh",
          "qa/test-qa-full-sweep.py"}, ()),
        ("docs/development/examples/release-readiness/scripts/release-readiness.yaml",
         {"release/test-release-readiness-adapter.py"}, ()),
        ("docs/development/examples/release-readiness/auto_tasks/release-prep.yaml",
         {"release/test-release-readiness-adapter.py"}, ()),
        ("crates/orbit-engine/tests/engine/pr_landing/infrastructure/fixtures/legacy-codeql.yml",
         {"ci/test-pr-state-workflows.py"}, ()),
    )

    def classify(self, paths):
        """Return which paths ci-self-test-inputs.sh classifies as self-test inputs."""
        script = 'source "$1"; shift; for path do is_self_test_input "$path" && echo yes || echo no; done'
        result = subprocess.run(["/bin/bash", "-c", script, "classify",
                                 str(SCRIPTS / "ci-self-test-inputs.sh"), *paths],
                                text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return dict(zip(paths, (line == "yes" for line in result.stdout.splitlines()), strict=True))

    def test_each_input_class_selects_exactly_its_declared_readers(self):
        paths = [row[0] for row in self.TABLE]
        self.assertTrue(all(self.classify(paths).values()), "every row is a self-test input")
        guarded = self_test_inventory.guarded_self_tests(SCRIPTS_ROOT)
        for path, required, forbidden in self.TABLE:
            with self.subTest(path=path):
                selected = self_test_inventory.select_self_tests([path], self_tests=guarded)
                self.assertIsNotNone(selected)
                readers = {name for name, patterns in self_test_inventory.SELF_TEST_INPUTS.items()
                           if any(fnmatch.fnmatchcase(path, pattern) for pattern in patterns)}
                self.assertEqual(selected, readers)
                self.assertLessEqual(set(required), selected)
                self.assertFalse(set(forbidden) & selected)
        # Several inputs select the union of their readers.
        union = self_test_inventory.select_self_tests(["install.sh", "AGENTS.md"])
        self.assertEqual(union, self_test_inventory.select_self_tests(["install.sh"])
                         | self_test_inventory.select_self_tests(["AGENTS.md"]))

    def test_unclaimed_inputs_and_undeclared_suites_select_everything(self):
        self.assertTrue(self.classify([".github/CODEOWNERS"])[".github/CODEOWNERS"])
        self.assertIsNone(self_test_inventory.select_self_tests([".github/CODEOWNERS"]))
        self.assertIsNone(self_test_inventory.select_self_tests(
            ["install.sh", ".github/dependabot.yml"]))
        self.assertIsNone(self_test_inventory.select_self_tests(
            [".github/workflows/ci.yml"],
            self_tests={*self_test_inventory.SELF_TEST_INPUTS, "ci/test-new-suite.py"}))
        # A suite is declared by its exact scripts/-relative path, not its basename.
        self.assertIsNone(self_test_inventory.select_self_tests(
            ["install.sh"], inputs={"release/test-installer-security.sh": ("install.sh",)},
            self_tests={"release/test-installer-security.sh", "qa/test-installer-security.sh"}))

    def test_every_guarded_suite_is_declared(self):
        guarded = self_test_inventory.guarded_self_tests(SCRIPTS_ROOT)
        self.assertEqual(set(self_test_inventory.SELF_TEST_INPUTS), guarded)


class DocLinkGuardrailTests(unittest.TestCase):
    """Exercise the checker through its executable boundary in real Git repos."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="doc-link-fixture-", dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.env = dict(os.environ)
        for name in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"):
            self.env.pop(name, None)
        subprocess.run(["git", "init", "-q", str(self.root)], env=self.env, check=True)
        self.write("scripts/docs/check-doc-links.py", (SCRIPTS_ROOT / "docs/check-doc-links.py").read_text())

    def write(self, name, text):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def run_checker(self):
        subprocess.run(["git", "add", "."], cwd=self.root, env=self.env, check=True)
        return subprocess.run(["python3", str(self.root / "scripts/docs/check-doc-links.py")],
                              env=self.env, text=True, capture_output=True)

    def test_desktop_source_paths_are_checked(self):
        self.write("docs/guide.md", "# Guide\n`desktop/src/missing.rs`\n")
        result = self.run_checker()
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("desktop/src/missing.rs", result.stderr + result.stdout)
        self.write("desktop/src/missing.rs", "// exists\n")
        result = self.run_checker()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_valid_links_slugs_and_examples(self):
        self.write("crates/demo/src/lib.rs", "// fixture source\n")
        self.write("docs/target.md", "# `snake_case` & *Details*\n# Repeat\n# Repeat\n"
                   "# Repeat-2\n# Repeat\nSetext title\n============\n"
                   "<a name=\"custom\"></a>\n# Ελληνικά\n")
        self.write("docs/asset (one).svg", "<svg/>\n")
        self.write("docs/guide.md", "# Guide\n[local](#guide)\n"
                   "[`code label`](target.md#snake_case--details)\n"
                   "[duplicate](target.md#repeat-3)\n[setext](target.md#setext-title)\n"
                   "[Unicode](target.md#%CE%B5%CE%BB%CE%BB%CE%B7%CE%BD%CE%B9%CE%BA%CE%AC)\n"
                   "[custom](target.md#custom)\n![image](<asset (one).svg> \"title\")\n"
                   "[reference][target]\n[target]: target.md#repeat-1\n"
                   "`crates/demo/src/lib.rs` and `crates/demo/src/lib.rs::item`\n"
                   "`[example](missing.md)`\n~~~md\n[example](missing.md)\n"
                   "`crates/missing.rs`\n~~~\n\n    [example](missing.md)\n"
                   "<!-- [comment](missing.md) -->\n"
                   "\\[escaped](missing.md)\n"
                   "[external](https://example.com/missing.md#missing)\n")
        result = self.run_checker()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("checked", result.stdout)

    def test_broken_link_anchor_and_source_path_name_each_line(self):
        self.write("docs/target.md", "# Existing heading\n")
        self.write("docs/guide.md", "[good](target.md#existing-heading)\n"
                   "[broken](missing.md)\n[anchor](target.md#missing)\n"
                   "`crates/demo/src/missing.rs`\n\n- List item\n"
                   "    [nested](missing-nested.md)\n")
        result = self.run_checker()
        self.assertEqual(result.returncode, 1, result.stderr)
        for line, reason, target in (
                (2, "missing link target", "missing.md"),
                (3, "missing heading anchor", "target.md#missing"),
                (4, "missing repository source path", "crates/demo/src/missing.rs"),
                (7, "missing link target", "missing-nested.md")):
            self.assertIn(f"docs/guide.md:{line}: {reason}: {target}", result.stderr)

    def test_untracked_source_is_accepted(self):
        self.write("docs/guide.md", "`crates/demo/src/untracked.rs`\n")
        subprocess.run(["git", "add", "."], cwd=self.root, env=self.env, check=True)
        self.write("crates/demo/src/untracked.rs", "// untracked\n")
        result = subprocess.run(["python3", str(self.root / "scripts/docs/check-doc-links.py")],
                                env=self.env, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("checked 1 Markdown files", result.stdout)

    def test_untracked_markdown_is_checked(self):
        self.run_checker()
        self.write("docs/untracked.md", "[broken](missing.md)\n")
        result = subprocess.run(["python3", str(self.root / "scripts/docs/check-doc-links.py")],
                                env=self.env, text=True, capture_output=True)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("docs/untracked.md:1: missing link target: missing.md", result.stderr)

    def test_ignored_source_is_rejected(self):
        self.write(".gitignore", "crates/demo/src/ignored.rs\n")
        self.write("docs/guide.md", "`crates/demo/src/ignored.rs`\n")
        self.run_checker()
        self.write("crates/demo/src/ignored.rs", "// ignored\n")
        result = subprocess.run(["python3", str(self.root / "scripts/docs/check-doc-links.py")],
                                env=self.env, text=True, capture_output=True)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("missing repository source path: crates/demo/src/ignored.rs", result.stderr)

    def test_relative_links_cannot_escape_or_target_ignored_files(self):
        self.write(".gitignore", "ignored.txt\n")
        self.write("ignored.txt", "ignored\n")
        self.write("docs/guide.md", "[ignored](../ignored.txt)\n[parent](../../)\n")
        (self.root / "escape").symlink_to(self.root.parent, target_is_directory=True)
        self.write("docs/alias.md", "[symlink](../escape/)\n")
        result = self.run_checker()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("link target is outside the repository file inventory: ../ignored.txt", result.stderr)
        self.assertIn("link target escapes repository: ../../", result.stderr)
        self.assertIn("link target escapes repository: ../escape/", result.stderr)

    def test_deleted_tracked_source_is_rejected(self):
        self.write("docs/guide.md", "`crates/demo/src/deleted.rs`\n")
        self.write("crates/demo/src/deleted.rs", "// tracked then deleted\n")
        self.run_checker()
        (self.root / "crates/demo/src/deleted.rs").unlink()
        result = subprocess.run(["python3", str(self.root / "scripts/docs/check-doc-links.py")],
                                env=self.env, text=True, capture_output=True)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("missing repository source path: crates/demo/src/deleted.rs", result.stderr)

    def test_excluded_documents_are_ignored_when_tracked_or_untracked(self):
        excluded = ("docs/design/demo/4_decisions.md", "docs/design/_templates/example.md",
                    "docs/design/CONVENTIONS.md", "docs/agents/records/rca/record.md", "CHANGELOG.md",
                    "crates/demo/tests/fixtures/example.md")
        for name in excluded:
            self.write(name, "[historical](missing.md)\n`crates/missing.rs`\n")
        tracked = self.run_checker()
        self.assertEqual(tracked.returncode, 0, tracked.stderr)
        self.assertIn("checked 0 Markdown files", tracked.stdout)
        subprocess.run(["git", "rm", "--cached", "--", *excluded], cwd=self.root,
                       env=self.env, check=True, capture_output=True, text=True)
        result = subprocess.run(["python3", str(self.root / "scripts/docs/check-doc-links.py")],
                                env=self.env, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("checked 0 Markdown files", result.stdout)

    def test_website_routes_resolve_to_source_and_validate_anchors(self):
        self.write("website/src/content/docs/how-to/guide.md",
                   "[page](../../reference/config/#snake_case)\n[index](../)\n")
        self.write("website/src/content/docs/how-to/index.md", "# How to\n")
        self.write("website/src/content/docs/reference/config.md", "# snake_case\n")
        result = self.run_checker()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.write("website/src/content/docs/reference/config.md", "# Renamed\n")
        result = self.run_checker()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("guide.md:1: missing heading anchor", result.stderr)

    def write_site(self):
        self.write("website/src/content/docs/reference/config.md", "# Settable keys\n<h2 id=\"custom\">x</h2>\n")
        self.write("website/src/content/docs/how-to/index.md", "# How to\n")
        self.write("website/src/content/docs/index.md", "# Home\n")
        self.write("website/src/pages/changelog.astro", "---\n---\n")
        self.write("website/src/pages/tasks/index.astro", "---\n---\n")
        self.write("website/src/pages/security/[ghsa].astro", "---\n---\n")
        self.write("website/public/robots.txt", "User-agent: *\n")
        self.write("website/public/media/tour.mp4", "video\n")
        self.write("website/public/_redirects", "# moved\n/how-to/old  /reference/config/  301\n"
                   "/tasks/:id  /tasks/?id=:id  302\n")

    def test_site_links_resolve_pages_routes_and_public_files(self):
        self.write_site()
        self.write("website/src/content/docs/how-to/guide.md",
                   "[page](/reference/config/#settable-keys)\n[html id](/reference/config/#custom)\n"
                   "[index](/how-to/)\n[home](/)\n[top](/reference/config/#_top)\n"
                   "[route](/changelog/#v1-0-0)\n[tasks](/tasks/?id=ORB-1)\n"
                   "[dynamic](/security/GHSA-1/)\n[file](/robots.txt)\n"
                   "<video src=\"/media/tour.mp4\"></video>\n")
        result = self.run_checker()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_site_links_report_missing_page_heading_and_redirect(self):
        self.write_site()
        self.write("website/src/content/docs/how-to/guide.md",
                   "[ok](/reference/config/#settable-keys)\n[gone](/how-to/gone/)\n"
                   "[heading](/reference/config/#missing)\n[moved](/how-to/old/)\n"
                   "[route](/changelog.astro)\n[file](/media/missing.mp4)\n[dir](/media/)\n")
        result = self.run_checker()
        self.assertEqual(result.returncode, 1, result.stderr)
        guide = "website/src/content/docs/how-to/guide.md"
        for line, reason in (
                (2, "missing link target: /how-to/gone/"),
                (3, "missing heading anchor: /reference/config/#missing"),
                (4, "link reaches only a redirect to /reference/config/; link the new address: /how-to/old/"),
                (5, "missing link target: /changelog.astro"),
                (6, "missing link target: /media/missing.mp4"),
                (7, "missing link target: /media/")):
            self.assertIn(f"{guide}:{line}: {reason}", result.stderr)
        self.assertNotIn(f"{guide}:1:", result.stderr)

    def test_site_links_outside_website_content_are_not_checked(self):
        self.write_site()
        self.write("docs/guide.md", "[site](/how-to/gone/)\n[root](/etc/missing)\n")
        self.write("website/README.md", "[site](/how-to/gone/)\n")
        result = self.run_checker()
        self.assertEqual(result.returncode, 0, result.stderr)


class WorkflowActionPinGuardrailTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="workflow-pins-", dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.scripts = self.root / "scripts"
        make_script_groups(self.scripts)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.log = self.root / "curl_calls.log"
        self.requests = self.root / "curl_requests.jsonl"
        self.status_map = self.root / "curl_status_map.json"
        self.status_map.write_text("{}")
        self.env = dict(
            os.environ,
            PATH=f"{self.bin}:{os.environ['PATH']}",
            FAKE_CURL_LOG=str(self.log),
            FAKE_CURL_REQUESTS=str(self.requests),
            FAKE_CURL_STATUS_MAP_FILE=str(self.status_map),
        )
        self.env.pop("ORBIT_STRICT_WORKFLOW_ACTION_PINS", None)
        self.env.pop("GITHUB_TOKEN", None)
        # Curl is already simulated. Record the real guard's requested waits
        # in the same log so ordering/backoff remain observable without sleep.
        self.write_executable(self.bin / "sleep",
                              '#!/bin/sh\nprintf "sleep %s\\n" "$*" >> "$FAKE_CURL_LOG"\n')
        self.write_executable(self.bin / "curl", '''#!/usr/bin/env python3
import json, os, sys
url = sys.argv[-1]
headers = []
if "-H" in sys.argv:
    header = sys.argv[sys.argv.index("-H") + 1]
    headers = sys.stdin.read().splitlines() if header == "@-" else [header]
with open(os.environ["FAKE_CURL_REQUESTS"], "a") as f:
    f.write(json.dumps({"argv": sys.argv[1:], "headers": headers,
                        "token_in_env": "GITHUB_TOKEN" in os.environ}) + "\\n")
log = os.environ.get("FAKE_CURL_LOG")
if log:
    with open(log, "a") as f:
        f.write(url + "\\n")
    with open(log) as f:
        attempt = sum(line.rstrip("\\n") == url for line in f)
else:
    attempt = 1
mapping = json.loads(open(os.environ["FAKE_CURL_STATUS_MAP_FILE"]).read())
status = mapping.get(url)
if isinstance(status, list):
    status = status[min(attempt - 1, len(status) - 1)]
if status is None:
    status = "000"
sys.stdout.write(status)
if status == "000":
    sys.exit(1)
''')

    def write_executable(self, path, content):
        path.write_text(content)
        path.chmod(0o755)

    def set_statuses(self, mapping):
        self.status_map.write_text(json.dumps(mapping))

    def write_workflow(self, name, uses_lines):
        workflows = self.root / ".github/workflows"
        workflows.mkdir(parents=True, exist_ok=True)
        body = "jobs:\n  job:\n    steps:\n" + "".join(
            f"      - uses: {line}\n" for line in uses_lines
        )
        (workflows / name).write_text(body)

    def run_guard(self, *arguments, env_overrides=None):
        shutil.copy2(SCRIPTS_ROOT / "ci/check-workflow-action-pins.sh", self.scripts / "ci/check-workflow-action-pins.sh")
        env = dict(self.env)
        if env_overrides:
            env.update(env_overrides)
        return subprocess.run(
            ["/bin/bash", str(self.scripts / "ci/check-workflow-action-pins.sh"), *arguments],
            env=env, text=True, capture_output=True,
        )

    def pin_url(self, owner, sha):
        return f"https://api.github.com/repos/{owner}/commits/{sha}"

    def pin_call_count(self, url):
        return sum(line == url for line in self.log.read_text().splitlines())

    def test_passes_when_all_pins_resolve(self):
        good_sha = "a" * 40
        self.write_workflow("check.yml", [f"actions/checkout@{good_sha} # v1"])
        self.set_statuses({
            self.pin_url("actions/checkout", good_sha): "200",
        })
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.log.read_text().splitlines(), [self.pin_url("actions/checkout", good_sha)])
        request = json.loads(self.requests.read_text())
        self.assertEqual(request["headers"], [])

    def test_authenticated_request_keeps_token_out_of_arguments_and_diagnostics(self):
        sha = "a" * 40
        token = "fixture-private-token"
        self.write_workflow("check.yml", [f"actions/checkout@{sha}"])
        self.set_statuses({self.pin_url("actions/checkout", sha): "404"})
        result = self.run_guard(env_overrides={"GITHUB_TOKEN": token})
        self.assertEqual(result.returncode, 1, result.stderr)
        request = json.loads(self.requests.read_text())
        self.assertEqual(request["headers"], [f"Authorization: Bearer {token}"])
        self.assertNotIn(token, json.dumps(request["argv"]))
        self.assertFalse(request["token_in_env"])
        self.assertNotIn(token, result.stdout + result.stderr)
        self.assertIn("status 404", result.stderr)

    def test_fails_when_a_pin_does_not_resolve(self):
        bad_sha = "b" * 40
        self.write_workflow("check.yml", [f"actions/setup-node@{bad_sha} # v7.0.0"])
        url = self.pin_url("actions/setup-node", bad_sha)
        for status in ("404", "422"):
            with self.subTest(status=status):
                self.log.write_text("")
                self.set_statuses({url: status})
                result = self.run_guard()
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn(f"actions/setup-node@{bad_sha} does not resolve (status {status})", result.stderr)
                self.assertIn(".github/workflows/check.yml:", result.stderr)
                self.assertEqual(self.pin_call_count(url), 1)
                self.assertEqual(self.log.read_text().splitlines(), [url])

    def test_retries_curl_000_then_skips_with_warning(self):
        bad_sha = "c" * 40
        self.write_workflow("check.yml", [f"actions/setup-node@{bad_sha} # v7.0.0"])
        url = self.pin_url("actions/setup-node", bad_sha)
        self.set_statuses({url: ["000", "000", "000"]})
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("inconclusive resolving", result.stderr)
        self.assertIn("status 000 after 3 attempts", result.stderr)
        self.assertIn("skipping", result.stderr)
        self.assertEqual(self.pin_call_count(url), 3)
        self.assertEqual(self.log.read_text().splitlines(), [url, "sleep 0.25", url, "sleep 0.5", url])

    def test_retries_rate_limits_and_server_errors_then_skips(self):
        sha = "e" * 40
        self.write_workflow("check.yml", [f"actions/checkout@{sha} # v1"])
        url = self.pin_url("actions/checkout", sha)
        for status in ("403", "429", "500", "503"):
            with self.subTest(status=status):
                self.log.write_text("")
                self.set_statuses({url: [status, status, status]})
                result = self.run_guard()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn(f"status {status} after 3 attempts", result.stderr)
                self.assertIn("skipping", result.stderr)
                self.assertEqual(self.pin_call_count(url), 3)
                self.assertEqual(self.log.read_text().splitlines(),
                                 [url, "sleep 0.25", url, "sleep 0.5", url])

    def test_strict_mode_fails_when_result_remains_inconclusive(self):
        sha = "f" * 40
        self.write_workflow("check.yml", [f"actions/checkout@{sha} # v1"])
        url = self.pin_url("actions/checkout", sha)
        self.set_statuses({url: ["403", "403", "403"]})
        result = self.run_guard(env_overrides={"ORBIT_STRICT_WORKFLOW_ACTION_PINS": "1"})
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("strict mode requires resolution", result.stderr)
        self.assertEqual(self.pin_call_count(url), 3)
        self.assertEqual(self.log.read_text().splitlines(), [url, "sleep 0.25", url, "sleep 0.5", url])

    def test_dedupes_repeated_pins(self):
        sha = "d" * 40
        self.write_workflow(
            "a.yml",
            [f"actions/checkout@{sha} # v1", f"actions/checkout@{sha} # v1"],
        )
        self.set_statuses({
            self.pin_url("actions/checkout", sha): "200",
        })
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = self.log.read_text().splitlines()
        commit_calls = [c for c in calls if c.endswith(f"/commits/{sha}")]
        self.assertEqual(len(commit_calls), 1)

    def test_zero_pins_succeed_without_requests(self):
        self.write_workflow("check.yml", ["./.github/actions/local", "actions/checkout@v4"])
        for strict in ("0", "1"):
            with self.subTest(strict=strict):
                result = self.run_guard(env_overrides={"ORBIT_STRICT_WORKFLOW_ACTION_PINS": strict})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("all workflow action pins resolved", result.stdout)
                self.assertFalse(self.log.exists())

    def test_discovery_fault_fails_in_both_modes(self):
        sha = "a" * 40
        self.write_workflow("check.yml", [f"actions/checkout@{sha} # v1"])
        self.set_statuses({self.pin_url("actions/checkout", sha): "200"})
        match = f".github/workflows/check.yml:4:      - uses: actions/checkout@{sha} # v1"
        faults = {
            # A scan error with no output, and one after a complete match.
            "grep": ("#!/bin/sh\nexit 2\n", "grep exited 2"),
            "grep-partial": (f"#!/bin/sh\nprintf '%s\\n' '{match}'\nexit 2\n", "grep exited 2"),
            "sed": ("#!/bin/sh\ncat >/dev/null\nexit 4\n", "sed exited 4"),
            "sort": ("#!/bin/sh\ncat\nexit 3\n", "sort exited 3"),
            # Output cut inside a record: no pin can be read from it.
            "sed-truncated": ("#!/bin/sh\ncat >/dev/null\nprintf 'actions/checkout\\n'\n",
                              "unreadable pin record"),
        }
        for name, (body, message) in faults.items():
            tool = name.split("-")[0]
            for strict in ("0", "1"):
                with self.subTest(fault=name, strict=strict):
                    self.log.write_text("")
                    self.write_executable(self.bin / tool, body)
                    self.addCleanup((self.bin / tool).unlink, missing_ok=True)
                    result = self.run_guard(
                        env_overrides={"ORBIT_STRICT_WORKFLOW_ACTION_PINS": strict})
                    (self.bin / tool).unlink()
                    self.assertEqual(result.returncode, 2, result.stderr)
                    self.assertIn("check-workflow-action-pins: discovery error: " + message,
                                  result.stderr)
                    self.assertNotIn("all workflow action pins resolved", result.stdout)
                    self.assertEqual(self.log.read_text(), "")


class WorkflowYamlGuardrailTests(unittest.TestCase):
    def setUp(self):
        try:
            import yaml  # noqa: F401
        except ImportError:
            self.skipTest("PyYAML not installed; the guard skips locally without it")
        self.temporary = tempfile.TemporaryDirectory(dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        make_script_groups(self.root / "scripts")
        self.workflows = self.root / ".github/workflows"
        self.workflows.mkdir(parents=True)
        shutil.copy2(SCRIPTS_ROOT / "ci/check-workflow-yaml.py", self.root / "scripts/ci")
        shutil.copy2(SCRIPTS_ROOT / "ci/smoke-publisher-step.sh", self.root / "scripts/ci")

    def write_workflow(self, name, run):
        (self.workflows / name).write_text(
            "on: push\njobs:\n  test:\n    steps:\n      - name: filtered tests\n"
            f"        run: {run}\n")

    def run_guard(self):
        return subprocess.run(
            ["python3", str(self.root / "scripts/ci/check-workflow-yaml.py")],
            text=True, capture_output=True,
        )

    def test_passes_when_every_workflow_parses(self):
        self.write_workflow("ci.yml", "cargo test -p orbit-cli --locked")
        self.write_workflow(
            "ci-macos.yaml", "|\n          cargo test -p orbit-cli --locked generation_root::")
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("2 workflow files parsed", result.stdout)

    def test_trailing_colon_filter_fails_with_its_line(self):
        # A plain scalar ending in `:` is a mapping key; GitHub then creates
        # no jobs for the workflow and the leg silently stops running.
        self.write_workflow("ci-macos.yml", "cargo test -p orbit-cli --locked generation_root::")
        result = self.run_guard()
        self.assertEqual(result.returncode, 1)
        self.assertIn(".github/workflows/ci-macos.yml:6: invalid YAML", result.stderr)

    def test_workflow_without_jobs_fails(self):
        (self.workflows / "empty.yml").write_text("on: push\n")
        result = self.run_guard()
        self.assertEqual(result.returncode, 1)
        self.assertIn("empty.yml: a workflow must be a mapping with a `jobs` mapping",
                      result.stderr)

    def test_bad_npm_smoke_steps_report_errors_and_scan_later_workflows(self):
        (self.workflows / "smoke-npm-install.yml").write_text(
            "name: npm smoke\non: push\npermissions:\n  contents: read\n"
            "jobs:\n  smoke:\n    steps: 7\n")
        (self.workflows / "z-empty.yml").write_text("on: push\n")
        result = self.run_guard()
        self.assertEqual(result.returncode, 1)
        self.assertNotIn("Traceback", result.stderr)
        self.assertIn("smoke-npm-install.yml: job smoke steps must be a sequence", result.stderr)
        self.assertIn("z-empty.yml: a workflow must be a mapping with a `jobs` mapping",
                      result.stderr)

    def test_well_formed_npm_smoke_workflow_keeps_reviewed_publisher_pin(self):
        import yaml

        reviewed = (self.root / "scripts/ci/smoke-publisher-step.sh").read_text(encoding="utf-8")
        workflow = {
            "name": "npm smoke",
            True: ["push"],
            "permissions": {"contents": "read"},
            "jobs": {
                "smoke": {
                    "name": "smoke",
                    "runs-on": "ubuntu-latest",
                    "strategy": {},
                    "steps": [{
                        "name": "Download and verify the pinned MCP publisher",
                        "shell": "bash",
                        "run": reviewed,
                    }],
                },
            },
        }
        (self.workflows / "smoke-npm-install.yml").write_text(yaml.safe_dump(workflow))
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 workflow files parsed", result.stdout)

    def test_bad_homebrew_shapes_report_errors_and_scan_later_workflows(self):
        for name, body in (
            ("a-null.yml", ""),
            ("b-scalar.yml", " skipped"),
            ("c-steps.yml", "\n    steps:"),
            ("d-steps.yml", "\n    steps: invalid"),
            ("e-item.yml", "\n    steps: [null, invalid]"),
        ):
            (self.workflows / name).write_text(f"jobs:\n  bump-homebrew-tap:{body}\n")
        self.write_workflow("z-invalid.yml", "cargo test x::")
        result = self.run_guard()
        self.assertEqual(result.returncode, 1)
        self.assertNotIn("Traceback", result.stderr)
        self.assertIn("a-null.yml: bump-homebrew-tap must be a mapping", result.stderr)
        self.assertIn("b-scalar.yml: bump-homebrew-tap must be a mapping", result.stderr)
        for name in ("c-steps.yml", "d-steps.yml"):
            self.assertIn(f"{name}: bump-homebrew-tap steps must be a sequence", result.stderr)
        self.assertIn("e-item.yml: bump-homebrew-tap step 2 must be a mapping", result.stderr)
        self.assertIn("z-invalid.yml:6: invalid YAML", result.stderr)

    def test_homebrew_run_expressions_fail_but_env_values_pass(self):
        import yaml

        expression = "${{ needs.publish-release.outputs.version }}"
        workflow = dict(jobs={"bump-homebrew-tap": dict(steps=[
            dict(env=dict(VERSION=expression), run='git commit -m "orbit v$VERSION"'),
        ])})
        path = self.workflows / "release.yml"
        path.write_text(yaml.safe_dump(workflow))
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stderr)

        for run in (f'VERSION="{expression}"', f'git commit -m "orbit v{expression}"',
                    f'echo safe\n# comment\necho "{expression}"'):
            with self.subTest(run=run):
                workflow["jobs"]["bump-homebrew-tap"]["steps"][0]["run"] = run
                path.write_text(yaml.safe_dump(workflow))
                result = self.run_guard()
                self.assertEqual(result.returncode, 1,
                                 "Homebrew scripts must reject expression substitution before "
                                 "Bash parses tag-derived metadata")
                self.assertIn("bump-homebrew-tap step 1", result.stderr)


class CargoDenyGuardrailTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.log = self.root / "cargo_deny.log"
        self.fake_deny = self.bin / "cargo-deny"
        self.write_fake_deny()
        self.env = dict(
            os.environ,
            PATH=f"{self.bin}:{os.environ['PATH']}",
            FAKE_DENY_LOG=str(self.log),
            FAKE_DENY_EXIT="0",
        )
        for key in (
            "CARGO_DENY_DB_PATH",
            "ORBIT_CARGO_DENY_DB_PATH",
            "CARGO_DENY_DISABLE_FETCH",
            "ORBIT_CARGO_DENY_DISABLE_FETCH",
            "CARGO_DENY_OFFLINE",
            "ORBIT_CARGO_DENY_OFFLINE",
        ):
            self.env.pop(key, None)

    def write_fake_deny(self):
        self.fake_deny.write_text('''#!/usr/bin/env python3
import json, os, sys, tomllib
log = os.environ.get("FAKE_DENY_LOG")
config_content = None
config_path = None
config_parse_error = None
parsed_db_path = None
if "--config" in sys.argv:
    idx = sys.argv.index("--config") + 1
    if idx < len(sys.argv):
        config_path = sys.argv[idx]
        if os.path.exists(config_path):
            config_content = open(config_path).read()
            try:
                parsed_db_path = tomllib.loads(config_content).get("advisories", {}).get("db-path")
            except Exception as error:
                config_parse_error = f"{type(error).__name__}: {error}"
entry = {
    "argv": sys.argv[1:],
    "config_path": config_path,
    "config_content": config_content,
    "config_parse_error": config_parse_error,
    "parsed_db_path": parsed_db_path,
}
if log:
    with open(log, "a") as f:
        f.write(json.dumps(entry) + "\\n")
sys.exit(int(os.environ.get("FAKE_DENY_EXIT", "0")))
''')
        self.fake_deny.chmod(0o755)

    def run_script(self, *args, env_overrides=None):
        env = dict(self.env)
        if env_overrides:
            env.update(env_overrides)
        return subprocess.run(
            ["/bin/bash", str(SCRIPTS_ROOT / "release/cargo-deny.sh"), *args],
            env=env,
            text=True,
            capture_output=True,
        )

    def test_default_invocation_passes_through(self):
        result = self.run_script("check")
        self.assertEqual(result.returncode, 0, result.stderr)
        entries = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertEqual(entries[0]["argv"], ["check"])
        self.assertIsNone(entries[0]["config_path"])

    def test_writable_override_injects_db_path_and_cleans_up(self):
        override_dir = self.root / "writable_dbs"
        override_dir.mkdir()
        result = self.run_script("check", env_overrides={"CARGO_DENY_DB_PATH": str(override_dir)})
        self.assertEqual(result.returncode, 0, result.stderr)
        entries = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertIn("--config", entries[0]["argv"])
        self.assertIn(f'db-path = "{override_dir}"', entries[0]["config_content"])
        # Temporary config file must be cleaned up on exit
        self.assertFalse(os.path.exists(entries[0]["config_path"]))

    def test_orbit_prefix_override_supported(self):
        override_dir = self.root / "orbit_writable_dbs"
        override_dir.mkdir()
        result = self.run_script("check", env_overrides={"ORBIT_CARGO_DENY_DB_PATH": str(override_dir)})
        self.assertEqual(result.returncode, 0, result.stderr)
        entries = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertIn(f'db-path = "{override_dir}"', entries[0]["config_content"])

    def test_override_paths_with_quotes_and_literal_backslashes_round_trip(self):
        for variable in ("CARGO_DENY_DB_PATH", "ORBIT_CARGO_DENY_DB_PATH"):
            with self.subTest(variable=variable):
                override_dir = self.root / f'{variable}-quote"-literal\\n-backslash'
                override_dir.mkdir()
                result = self.run_script("check", env_overrides={variable: str(override_dir)})
                self.assertEqual(result.returncode, 0, result.stderr)
                entry = json.loads(self.log.read_text().splitlines()[-1])
                self.assertIsNone(entry["config_parse_error"], entry["config_content"])
                self.assertEqual(entry["parsed_db_path"], str(override_dir))

    def test_explicit_config_is_not_rewritten_for_database_override(self):
        config_path = self.root / "explicit.toml"
        config_path.write_text('[advisories]\ndb-path = "explicit"\n')
        override_dir = self.root / "ignored_override"
        override_dir.mkdir()
        result = self.run_script(
            "check", "--config", str(config_path),
            env_overrides={"CARGO_DENY_DB_PATH": str(override_dir)},
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        entry = json.loads(self.log.read_text().splitlines()[-1])
        self.assertEqual(entry["config_path"], str(config_path))
        self.assertIsNone(entry["config_parse_error"], entry["config_content"])
        self.assertEqual(entry["parsed_db_path"], "explicit")
        self.assertTrue(config_path.exists())

    def test_direct_repo_path_resolves_container(self):
        repo_dir = self.root / "advisory-db-3157b0e258782691"
        (repo_dir / "crates").mkdir(parents=True)
        result = self.run_script("check", env_overrides={"CARGO_DENY_DB_PATH": str(repo_dir)})
        self.assertEqual(result.returncode, 0, result.stderr)
        entries = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertIn(f'db-path = "{self.root}"', entries[0]["config_content"])

    def test_offline_mode_appends_disable_fetch(self):
        result = self.run_script("check", env_overrides={"CARGO_DENY_OFFLINE": "1"})
        self.assertEqual(result.returncode, 0, result.stderr)
        entries = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertIn("--disable-fetch", entries[0]["argv"])

    def test_explicit_failure_propagated_without_skip(self):
        result = self.run_script("check", env_overrides={"FAKE_DENY_EXIT": "42"})
        self.assertEqual(result.returncode, 42)

    def test_term_exits_with_signal_status_and_cleans_temporary_config(self):
        database = self.root / "database"
        database.mkdir()
        temporary = self.root / "temp"
        temporary.mkdir()
        self.fake_deny.write_text('#!/bin/sh\nkill -TERM "$PPID"\n')
        result = self.run_script("check", env_overrides={
            "CARGO_DENY_DB_PATH": str(database), "TMPDIR": str(temporary),
        })
        self.assertEqual(result.returncode, 143, result.stdout + result.stderr)
        self.assertEqual(list(temporary.iterdir()), [])

    def _require_real_cargo_deny(self):
        if not shutil.which("cargo-deny"):
            if os.environ.get("GITHUB_ACTIONS") == "true":
                self.fail("cargo-deny must be installed in CI")
            self.skipTest("cargo-deny not installed")

    def _isolated_cargo_env(self):
        env = {
            key: value for key, value in os.environ.items()
            if not key.startswith(("CARGO_DENY_", "ORBIT_CARGO_DENY_", "GIT_"))
            and key not in {
                "CARGO_HOME", "HOME",
                "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY",
                "http_proxy", "https_proxy", "all_proxy", "no_proxy",
            }
        }
        isolated_home = self.root / "isolated-home"
        isolated_home.mkdir(exist_ok=True)
        cargo_home = self.root / "cargo-home"
        cargo_home.mkdir(exist_ok=True)
        if "RUSTUP_HOME" not in env and os.environ.get("HOME"):
            env["RUSTUP_HOME"] = str(Path(os.environ["HOME"]) / ".rustup")
        env.update(
            HOME=str(isolated_home),
            CARGO_HOME=str(cargo_home),
            CARGO_NET_OFFLINE="true",
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_CONFIG_NOSYSTEM="1",
            GIT_CEILING_DIRECTORIES=str(self.root),
        )
        return env

    def _create_isolated_workspace(self, name, env):
        workspace = self.root / name
        (workspace / "src").mkdir(parents=True)
        (workspace / "src/lib.rs").write_text("")
        (workspace / "Cargo.toml").write_text(
            '[workspace]\n[package]\nname = "deny-fixture"\nversion = "0.1.0"\n'
            'edition = "2021"\n'
        )
        lock = subprocess.run(
            ["cargo", "generate-lockfile", "--offline", "--manifest-path",
             str(workspace / "Cargo.toml")],
            env=env,
            capture_output=True, text=True,
        )
        self.assertEqual(lock.returncode, 0, lock.stdout + lock.stderr)
        return workspace

    def _write_minimal_advisory_db(self, fixture):
        db = fixture / "advisory-db-3157b0e258782691"
        advisory_dir = db / "crates" / "fixture-unused-crate"
        advisory_dir.mkdir(parents=True)
        (advisory_dir / "RUSTSEC-2099-0001.md").write_text(
            '```toml\n[advisory]\nid = "RUSTSEC-2099-0001"\npackage = "fixture-unused-crate"\n'
            'date = "2099-01-01"\nurl = "https://example.invalid/advisory"\n```\n\n'
            "# Fixture\n\nUnused offline fixture advisory.\n"
        )
        git_env = self._isolated_cargo_env()
        for args in (
            ("init", "-q"),
            ("config", "user.name", "Guard fixture"),
            ("config", "user.email", "guard@example.invalid"),
            ("remote", "add", "origin", "https://github.com/RustSec/advisory-db"),
            ("add", "."),
            ("-c", "commit.gpgsign=false", "commit", "-qm", "fixture advisory db"),
        ):
            subprocess.run(["git", "-C", str(db), *args], env=git_env,
                           check=True, capture_output=True, text=True)

    def test_real_cargo_deny_with_writable_fixture(self):
        self._require_real_cargo_deny()
        fixture = self.root / "fixture-advisory-dbs"
        self._write_minimal_advisory_db(fixture)
        env = self._isolated_cargo_env()
        workspace = self._create_isolated_workspace("fixture-workspace", env)
        env.update(
            CARGO_DENY_DB_PATH=str(fixture),
            CARGO_DENY_DISABLE_FETCH="1",
        )
        res = subprocess.run(
            ["/bin/bash", str(SCRIPTS_ROOT / "release/cargo-deny.sh"), "check", "advisories"],
            env=env,
            cwd=workspace,
            capture_output=True,
            text=True,
        )
        self.assertEqual(res.returncode, 0, f"stdout: {res.stdout}\nstderr: {res.stderr}")
        self.assertTrue((fixture / "db.lock").exists())

    def test_real_cargo_deny_missing_data_fails_without_skip(self):
        self._require_real_cargo_deny()
        empty_fixture = self.root / "empty-dbs"
        empty_fixture.mkdir()
        env = self._isolated_cargo_env()
        workspace = self._create_isolated_workspace("empty-fixture-workspace", env)
        env.update(
            CARGO_DENY_DB_PATH=str(empty_fixture),
            CARGO_DENY_DISABLE_FETCH="1",
        )
        res = subprocess.run(
            ["/bin/bash", str(SCRIPTS_ROOT / "release/cargo-deny.sh"), "check", "advisories"],
            env=env,
            cwd=workspace,
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("error", res.stderr.lower())


class ErrorTranslationGuardTests(unittest.TestCase):
    """Run check-error-translation.sh against a generated miniature crates tree."""

    SCRIPT = SCRIPTS_ROOT / "architecture/check-error-translation.sh"

    def setUp(self):
        if not shutil.which("rg"):
            self.skipTest("ripgrep not installed")
        self.temporary = tempfile.TemporaryDirectory(dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.script = self.root / "check-error-translation.sh"
        self.write_script(self.SCRIPT.read_text())
        text = self.SCRIPT.read_text()
        crates = self.root / "crates"
        for err_type, crate, translator in re.findall(r'^  "(\w+):([\w-]+):(\w+)"$', text, re.M):
            self.write_source(crate, f"{translator}.rs", f"pub enum {err_type} {{}}\npub fn {translator}() {{}}\n")
        for err_type, crate in re.findall(r'^  "(\w+):([\w-]+)"$', text, re.M):
            self.write_source(crate, f"{err_type}.rs", f"pub enum {err_type} {{}}\n")
            self.write_source("orbit-common", f"from_{err_type}.rs",
                              f"impl From<{err_type}> for OrbitError {{}}\n")
        self.assertTrue(crates.is_dir())

    def write_script(self, text):
        self.script.write_text(text)
        self.script.chmod(0o755)

    def write_source(self, crate, name, text):
        path = self.root / "crates" / crate / "src" / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def run_guard(self):
        return subprocess.run(["/bin/bash", str(self.script), str(self.root)],
                              text=True, capture_output=True)

    def test_empty_allowlist_passes_a_clean_tree(self):
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("unbound variable", result.stderr)
        self.assertIn("error translation guard passed", result.stdout)

    def test_unallowlisted_translator_outside_registry_fails(self):
        self.write_source("orbit-cli", "stray.rs", "fn stray_error_to_orbit() {}\n")
        result = self.run_guard()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("defines unregistered translator 'stray_error_to_orbit'", result.stdout)

    def test_single_rust_file_diagnostic_includes_its_path(self):
        root = self.root / "single"
        source = root / "crates/orbit-cli/src/main.rs"
        source.parent.mkdir(parents=True)
        source.write_text("fn stray_error_to_orbit() {}\n")
        result = subprocess.run(["/bin/bash", str(self.script), str(root)],
                                text=True, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertRegex(result.stdout,
                         r"(?m)^.*orbit-cli/src/main\.rs:1 defines unregistered translator 'stray_error_to_orbit'")

    def test_checkout_beneath_tests_directory_is_scanned(self):
        root = self.root / "tests" / "checkout"
        shutil.copytree(self.root / "crates", root / "crates")
        bad = root / "crates/orbit-cli/src/stray.rs"
        bad.parent.mkdir(parents=True, exist_ok=True)
        bad.write_text("fn stray_error_to_orbit() {}\n")
        result = subprocess.run(["/bin/bash", str(self.script), str(root)], text=True, capture_output=True)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("stray_error_to_orbit", result.stdout)

    def test_space_root_and_spaced_quoted_filenames_are_scanned(self):
        spaced = self.root / "space root"
        shutil.copytree(self.root / "crates", spaced / "crates")
        script = spaced / "check-error-translation.sh"
        script.write_text(self.SCRIPT.read_text())
        script.chmod(0o755)
        clean = subprocess.run(["/bin/bash", str(script), str(spaced)],
                               text=True, capture_output=True)
        self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)
        # An unregistered translator in a spaced, quoted filename.
        stray = spaced / "crates/orbit-cli/src/quo'te stray.rs"
        stray.parent.mkdir(parents=True, exist_ok=True)
        stray.write_text("fn stray_error_to_orbit() {}\n")
        # Ad-hoc mappings for both registry kinds in spaced filenames.
        mapping = spaced / "crates/orbit-cli/src/ad hoc.rs"
        mapping.write_text(
            "fn f() { let _ = AutomationError::X => OrbitError::Y; }\n"
            "fn g() { let _ = TaskError::X => OrbitError::Y; }\n")
        result = subprocess.run(["/bin/bash", str(script), str(spaced)],
                                text=True, capture_output=True)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("stray_error_to_orbit", result.stdout)
        self.assertIn("maps 'AutomationError' to OrbitError ad hoc", result.stdout)
        self.assertIn("maps 'TaskError' to OrbitError ad hoc", result.stdout)
        self.assertNotIn("error translation guard passed", result.stdout)

    def test_failed_rust_discovery_rejects_each_scan_scope(self):
        bindir = self.root / "bin"
        bindir.mkdir()
        find = bindir / "find"
        env = dict(os.environ, PATH=str(bindir) + os.pathsep + os.environ["PATH"])
        for partial in (False, True):
            find.write_text("#!/bin/bash\n" + ("printf './orbit-cli/src/partial.rs\\0'\n" if partial else "") + "exit 2\n")
            find.chmod(0o755)
            result = subprocess.run(["/bin/bash", str(self.script), str(self.root)], env=env,
                                    text=True, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertGreaterEqual(result.stderr.count("failed to discover Rust sources"), 3)
            self.assertNotIn("error translation guard passed", result.stdout)

    def test_scan_failure_cannot_yield_success(self):
        broken = self.root / "crates/orbit-cli/src/broken.rs"
        broken.parent.mkdir(parents=True, exist_ok=True)
        broken.symlink_to(self.root / "crates/orbit-cli/src/missing-target.rs")
        result = self.run_guard()
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("error translation guard passed", result.stdout)

    def test_allowlisted_translator_outside_registry_passes(self):
        self.write_source("orbit-cli", "stray.rs", "fn stray_error_to_orbit() {}\n")
        text = self.SCRIPT.read_text()
        self.assertIn("allowlist=()", text)
        self.write_script(text.replace("allowlist=()", "allowlist=(stray_error_to_orbit)"))
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


class OrphanModuleTests(unittest.TestCase):
    """Run the public orphan guard against disposable Rust source trees."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="orphan-guard-", dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        make_script_groups(self.root / "scripts")
        self.guard = self.root / "scripts/rust-style/check-orphan-modules.sh"
        shutil.copy2(SCRIPTS_ROOT / script_path(self.guard.name), self.guard)
        self.source = self.root / "crates/fixture/src"

    def write_source(self, path, content):
        target = self.source / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content)

    def run_guard(self):
        return subprocess.run(["bash", str(self.guard)], cwd=self.root,
                              text=True, capture_output=True, check=False, timeout=30)

    def test_lifetime_before_char_literal_preserves_module_declarations(self):
        self.write_source("lib.rs",
                          "fn run<'a>() { accept::<'a>('\"'); }\n"
                          "fn accept<'a: 'a>(_: char) {}\n"
                          "mod declared;\n")
        self.write_source("declared.rs", "fn fixture() {}\n")
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def compile_and_execute(self, expected, entrypoint="lib.rs"):
        binary = self.root / "fixture-test"
        compiled = subprocess.run(["rustc", "--edition=2024", "--test",
                                   str(self.source / entrypoint), "-o", str(binary)],
                                  text=True, capture_output=True, timeout=60)
        self.assertEqual(compiled.returncode, 0, compiled.stdout + compiled.stderr)
        listing = subprocess.run([str(binary), "--list"], text=True,
                                 capture_output=True, timeout=30)
        self.assertEqual(listing.returncode, 0, listing.stdout + listing.stderr)
        self.assertEqual(set(re.findall(r"^(.*): test$", listing.stdout, re.MULTILINE)),
                         expected)
        executed = subprocess.run([str(binary), "--nocapture"], text=True,
                                  capture_output=True, timeout=30)
        self.assertEqual(executed.returncode, 0, executed.stdout + executed.stderr)
        self.assertEqual(set(re.findall(r"^test (.*) \.\.\. ok$", executed.stdout,
                                        re.MULTILINE)), expected)

    def test_disconnected_directory_modules_and_sibling_tests_are_rejected(self):
        self.write_source("lib.rs", "mod foo;\n#[cfg(test)] mod tests;\n")
        self.write_source("foo/mod.rs", "mod child;\n")
        self.write_source("foo/child.rs", "#[test] fn child_runs() {}\n")
        self.write_source("tests/mod.rs", "mod case;\n")
        self.write_source("tests/case.rs", "#[test] fn case_runs() {}\n")
        self.assertEqual(self.run_guard().returncode, 0)
        self.write_source("lib.rs", "// both declarations removed\n")
        self.compile_and_execute(set())
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(set(re.findall(r"^orphan(?: test)? module: (\S+)",
                                        result.stdout, re.MULTILINE)), {
            "crates/fixture/src/foo/mod.rs", "crates/fixture/src/foo/child.rs",
            "crates/fixture/src/tests/mod.rs", "crates/fixture/src/tests/case.rs",
        })

    def test_spaced_and_escaped_paths_register_only_compiler_destinations(self):
        # Source spellings are Rust escapes, not Python's decoded strings.
        variants = (
            ("spaced", '#[ path = "checks/spaced.rs"]', "checks/spaced.rs"),
            ("hex", r'#[path = "checks/probe\x2ers"]', "checks/probe.rs"),
            ("unicode", r'#[ path = "checks/\u{e_9}.rs" ]', "checks/é.rs"),
            ("quoted", r'''#[path = "checks/quo\"te\\apos\'trophe.rs"]''',
             'checks/quo"te\\apos\'trophe.rs'),
            ("continued", '#[path = "checks/\\\n \tcontinued.rs"]', "checks/continued.rs"),
            ("controls", r'#[path = "checks/tab\tline\nreturn\r.rs"]',
             "checks/tab\tline\nreturn\r.rs"),
        )
        expected = set()
        orphans = set()
        for directory, prefix in (("", ""), ("tests/", "tests::")):
            owner = '#[cfg(test)] mod tests;\n' if not directory else ""
            for name, attribute, destination in variants:
                owner += f'{attribute} mod {name};\n'
                self.write_source(directory + destination,
                                  "#[test] fn registered() { assert_eq!(2 + 2, 4); }\n")
                expected.add(f"{prefix}{name}::registered")
                orphans.add(directory + name + ".rs")
            owner += ('/* #[ path = "comment.rs"] mod comment; */\n'
                      'const TEXT: &str = r#"#[ path = "string.rs"] mod string;"#;\n')
            orphans.update({directory + "comment.rs", directory + "string.rs"})
            self.write_source(directory + ("mod.rs" if directory else "lib.rs"), owner)

        self.compile_and_execute(expected)
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for path in orphans:
            self.write_source(path, '#[test] fn unregistered() { panic!("orphan"); }\n')
        self.compile_and_execute(expected)
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(set(re.findall(r"^orphan(?: test)? module: (\S+)",
                                        result.stdout, re.MULTILINE)),
                         {f"crates/fixture/src/{path}" for path in orphans})

    def test_separated_attribute_openings_match_compiler_destinations(self):
        variants = (
            ("space", '# [path = "checks/space.rs"]', "checks/space.rs"),
            ("multiline", '#\t\r\n[ path = "checks/multiline.rs" ]',
             "checks/multiline.rs"),
            ("block", '#/* outer /* nested [ ] */ comment */[path = "checks/block.rs"]',
             "checks/block.rs"),
            ("line", '#// ignored [ ]\n[path = r#"checks/line.rs"#]', "checks/line.rs"),
            ("escaped", r'# /* gap */ [path = "checks/escaped\x2ers" /* trailing */]',
             "checks/escaped.rs"),
            ("raw", '# /* gap */ [path = r"checks/mod.rs" // trailing ]\n]',
             "checks/mod.rs"),
        )
        expected = set()
        orphans = set()
        for directory, prefix in (("", ""), ("tests/", "tests::")):
            owner = '#[cfg(test)] mod tests;\n' if not directory else ""
            for name, attribute, destination in variants:
                owner += f'{attribute} mod {name};\n'
                self.write_source(directory + destination,
                                  "#[test] fn registered() { assert_eq!(3_u32.checked_add(4), Some(7)); }\n")
                expected.add(f"{prefix}{name}::registered")
                orphans.add(directory + name + ".rs")
            owner += ('// # [path = "line_text.rs"] mod line_text;\n'
                      '/* # /* gap */ [path = "block_text.rs"] mod block_text; */\n'
                      'const TEXT: &str = "# [path = \\"string_text.rs\\"] mod string_text;";\n'
                      'const RAW: &str = r##"# /* gap */ [path = r#"raw_text.rs"#] '
                      'mod raw_text;"##;\n')
            orphans.update(directory + name + ".rs" for name in (
                "line_text", "block_text", "string_text", "raw_text", "unregistered"))
            self.write_source(directory + ("mod.rs" if directory else "lib.rs"), owner)

        self.compile_and_execute(expected)
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for path in orphans:
            self.write_source(path, '#[test] fn unregistered() { panic!("orphan"); }\n')
        # rustc must still execute only the redirected files after the default
        # destinations, inert lookalikes and a genuine orphan appear.
        self.compile_and_execute(expected)
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(set(re.findall(r"^orphan(?: test)? module: (\S+)",
                                        result.stdout, re.MULTILINE)),
                         {f"crates/fixture/src/{path}" for path in orphans})

    def check_trailing_comment_paths(self, destination):
        variants = (
            ("plain", '"{}" /* explanation */'),
            ("raw", 'r"{}" /* explanation */'),
            ("hashed", 'r#"{}"# /* outer /* nested ] */ comment */'),
            ("multi_hash", 'r###"{}"### // closing ] is in a comment\n'),
        )
        expected = set()
        orphans = set()
        for directory, prefix in (("", ""), ("tests/", "tests::")):
            owner = '#[cfg(test)] mod tests;\n' if not directory else ""
            for name, literal in variants:
                # Comment-like text inside the literal must remain path data.
                path = f"{name}//{destination}"
                owner += f'#[path = {literal.format(path)}] mod {name};\n'
                self.write_source(directory + path, "#[test] fn registered() {}\n")
                expected.add(f"{prefix}{name}::registered")
                orphans.add(directory + name + ".rs")
            owner += ('/* #[path = "comment.rs" /* trailing */] mod comment; */\n'
                      'const TEXT: &str = r##"#[path = r#"string.rs"# '
                      '/* trailing */] mod string;"##;\n')
            orphans.update({directory + "comment.rs", directory + "string.rs"})
            self.write_source(directory + ("mod.rs" if directory else "lib.rs"), owner)

        self.compile_and_execute(expected)
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for path in orphans:
            self.write_source(path, '#[test] fn unregistered() { panic!("orphan"); }\n')
        self.compile_and_execute(expected)
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(set(re.findall(r"^(orphan(?: test)? module): (\S+)",
                                        result.stdout, re.MULTILINE)), {
            ("orphan test module" if path.startswith("tests/") else "orphan module",
             f"crates/fixture/src/{path}") for path in orphans
        })

    def test_trailing_comment_paths_accept_compiler_registered_files(self):
        self.check_trailing_comment_paths("live.rs")

    def test_trailing_comment_paths_reject_uncompiled_default_files(self):
        # A directory owner is registered only by its actual declaring path;
        # a missed override must not license the default sibling.
        self.check_trailing_comment_paths("mod.rs")

    def test_symlinked_crate_roots_register_only_their_logical_children(self):
        physical = self.root / "owner.rs"
        physical.write_text('#[path="tests/case.rs"] mod case;\nmod ordinary;\n')
        entrypoints = ("lib.rs", "main.rs", "bin/secondary/main.rs")
        for entrypoint in entrypoints:
            link = self.source / entrypoint
            link.parent.mkdir(parents=True, exist_ok=True)
            link.symlink_to(os.path.relpath(physical, link.parent))
            for child in ("tests/case.rs", "ordinary.rs"):
                self.write_source(str(Path(entrypoint).parent / child),
                                  "#[test] fn registered() { "
                                  "assert_eq!(3_u32.checked_add(4), Some(7)); }\n")
        # Shared physical roots must each keep their own logical directory,
        # even when another root has already populated the source cache.
        expected = {"case::registered", "ordinary::registered"}
        for entrypoint in entrypoints:
            self.compile_and_execute(expected, entrypoint)
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        self.write_source("tests/lost.rs", '#[test] fn unregistered() { panic!("orphan"); }\n')
        for entrypoint in entrypoints:
            self.compile_and_execute(expected, entrypoint)
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(result.stdout.splitlines(), [
            "orphan test module: crates/fixture/src/tests/lost.rs — no module declaration resolves to this file",
        ])

    def test_symlinked_owners_preserve_each_logical_child_directory(self):
        # Three logical owners share one physical file outside the src scan.
        physical = self.root / "shared/owner.rs"
        physical.parent.mkdir()
        physical.write_text('mod child;\nmod inner { mod leaf; }\n'
                            '#[path="relative.rs"] mod relative;\n')
        self.write_source("lib.rs", 'mod parent;\nmod alternate;\n'
                          '#[path="redirect/alias.rs"] mod redirected;\nmod repeated;\n')
        for path in ("parent.rs", "alternate.rs", "redirect/alias.rs"):
            link = self.source / path
            link.parent.mkdir(parents=True, exist_ok=True)
            link.symlink_to(os.path.relpath(physical, link.parent))
        expected = set()
        for directory, prefix in (("parent/", "parent"), ("alternate/", "alternate"),
                                  ("redirect/", "redirected")):
            for child, module in (("child.rs", "child"), ("inner/leaf.rs", "inner::leaf")):
                self.write_source(directory + child, "#[test] fn registered() {}\n")
                expected.add(f"{prefix}::{module}::registered")
        for path in ("relative.rs", "redirect/relative.rs"):
            self.write_source(path, "#[test] fn registered() {}\n")
        expected.update(f"{prefix}::relative::registered"
                        for prefix in ("parent", "alternate", "redirected"))
        # Rust also permits nested reuse of one physical owner when each
        # logical directory eventually leads to a different leaf file.
        repeated = physical.parent / "repeated.rs"
        repeated.write_text("mod child;\n")
        for path in ("repeated.rs", "repeated/child.rs"):
            link = self.source / path
            link.parent.mkdir(parents=True, exist_ok=True)
            link.symlink_to(os.path.relpath(repeated, link.parent))
        self.write_source("repeated/child/child.rs", "#[test] fn registered() {}\n")
        expected.add("repeated::child::child::registered")
        self.compile_and_execute(expected)
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        self.write_source("parent/lost.rs", '#[test] fn unregistered() { panic!("orphan"); }\n')
        self.compile_and_execute(expected)
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(result.stdout.splitlines(), [
            "orphan module: crates/fixture/src/parent/lost.rs — no module declaration resolves to this file",
        ])

        # A declared directory symlink can grow logical paths indefinitely.
        # The public guard must terminate without registering unrelated files.
        self.write_source("cycle.rs", '#[path="loop/cycle.rs"] mod again;\n')
        (self.source / "loop").symlink_to(".", target_is_directory=True)
        self.write_source("lib.rs", (self.source / "lib.rs").read_text() + "mod cycle;\n")
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(result.stdout.splitlines(), [
            "orphan module: crates/fixture/src/parent/lost.rs — no module declaration resolves to this file",
        ])

    def test_redirected_parent_children_inherit_the_resolved_module_directory(self):
        self.write_source("lib.rs", '#[path="other.rs"] mod renamed;\n'
                          '#[cfg(test)] mod tests;\n'
                          'mod shared;\n#[path="shared.rs"] mod alias;\n')
        self.write_source("tests/mod.rs", '#[path="other.rs"] mod renamed;\n')
        # One physical file may have both ordinary and redirected ownership.
        self.write_source("shared.rs", "mod dual;\n")
        for path in ("dual.rs", "shared/dual.rs"):
            self.write_source(path, "#[test] fn live() {}\n")
        expected = {"shared::dual::live", "alias::dual::live"}
        orphans = set()
        for directory, prefix in (("", ""), ("tests/", "tests::")):
            self.write_source(directory + "other.rs", 'mod child;\n'
                              'mod inner { mod leaf; }\n'
                              '#[path="nested/redirect.rs"] mod redirected;\n')
            self.write_source(directory + "child.rs", 'mod deep;\n'
                              '#[test] fn live() {}\n')
            self.write_source(directory + "nested/redirect.rs", 'mod child;\n'
                              'mod inner { mod leaf; }\n')
            destinations = {
                "child/deep.rs": "renamed::child::deep",
                "inner/leaf.rs": "renamed::inner::leaf",
                "nested/child.rs": "renamed::redirected::child",
                "nested/inner/leaf.rs": "renamed::redirected::inner::leaf",
            }
            expected.add(prefix + "renamed::child::live")
            for path, module in destinations.items():
                self.write_source(directory + path, "#[test] fn live() {}\n")
                expected.add(prefix + module + "::live")
            # Neither the declared name nor the redirected source's stem
            # licenses an ordinary destination or a child directory.
            orphans.update(directory + path for path in (
                "renamed.rs", "other/child.rs", "other/inner/leaf.rs",
                "nested/redirected.rs", "nested/redirect/child.rs",
            ))

        binary = self.root / "fixture-test"
        compiled = subprocess.run(["rustc", "--edition=2024", "--test",
                                   str(self.source / "lib.rs"), "-o", str(binary)],
                                  text=True, capture_output=True)
        self.assertEqual(compiled.returncode, 0, compiled.stdout + compiled.stderr)
        listing = subprocess.run([str(binary), "--list"], text=True, capture_output=True)
        self.assertEqual(listing.returncode, 0, listing.stdout + listing.stderr)
        self.assertEqual(set(re.findall(r"^(.*): test$", listing.stdout, re.MULTILINE)),
                         expected)
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        for path in orphans:
            self.write_source(path, '#[test] fn never_registered() { panic!("lost test"); }\n')
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(set(re.findall(r"^orphan(?: test)? module: (\S+)",
                                        result.stdout, re.MULTILINE)),
                         {f"crates/fixture/src/{path}" for path in orphans})

    def test_ignored_module_owners_still_register_their_children(self):
        # Candidate files are checked regardless of ignore rules, so owners
        # must remain visible too, including directories named like outputs.
        (self.root / ".ignore").write_text("build/\n")
        self.write_source("lib.rs", "mod build;\n#[cfg(test)] mod tests;\n")
        self.write_source("tests/mod.rs", "mod build;\n")
        for directory in ("build/", "tests/build/"):
            self.write_source(f"{directory}mod.rs", "mod live;\n")
            self.write_source(f"{directory}live.rs", "#[test] fn registered() {}\n")

        binary = self.root / "fixture-test"
        compiled = subprocess.run(["rustc", "--edition=2024", "--test",
                                   str(self.source / "lib.rs"), "-o", str(binary)],
                                  text=True, capture_output=True)
        self.assertEqual(compiled.returncode, 0, compiled.stdout + compiled.stderr)
        listing = subprocess.run([str(binary), "--list"], text=True, capture_output=True)
        self.assertEqual(listing.returncode, 0, listing.stdout + listing.stderr)
        self.assertEqual(set(re.findall(r"^(.*): test$", listing.stdout, re.MULTILINE)), {
            "build::live::registered", "tests::build::live::registered",
        })
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        for directory in ("build/", "tests/build/"):
            self.write_source(f"{directory}lost.rs", "#[test] fn never_runs() {}\n")
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(set(re.findall(r"^(orphan(?: test)? module): (\S+)",
                                        result.stdout, re.MULTILINE)), {
            ("orphan module", "crates/fixture/src/build/lost.rs"),
            ("orphan test module", "crates/fixture/src/tests/build/lost.rs"),
        })

    def test_path_override_does_not_register_same_name_files(self):
        self.write_source("lib.rs", '#[path="other.rs"] mod lost;\n'
                          'mod ordinary;\n#[cfg(test)] mod tests;\n')
        self.write_source("tests/mod.rs", '#[path="other.rs"] mod lost;\n'
                          'mod ordinary;\n')
        for directory in ("", "tests/"):
            self.write_source(f"{directory}other.rs", "#[test] fn live() {}\n")
            self.write_source(f"{directory}ordinary.rs", "#[test] fn plain() {}\n")

        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        for directory in ("", "tests/"):
            self.write_source(f"{directory}lost.rs",
                              '#[test] fn never_runs() { panic!("lost test"); }\n')
        binary = self.root / "fixture-test"
        compiled = subprocess.run(["rustc", "--edition=2024", "--test",
                                   str(self.source / "lib.rs"), "-o", str(binary)],
                                  text=True, capture_output=True)
        self.assertEqual(compiled.returncode, 0, compiled.stdout + compiled.stderr)
        listing = subprocess.run([str(binary), "--list"], text=True, capture_output=True)
        self.assertEqual(listing.returncode, 0, listing.stdout + listing.stderr)
        self.assertEqual(set(re.findall(r"^(.*): test$", listing.stdout, re.MULTILINE)), {
            "lost::live", "ordinary::plain", "tests::lost::live", "tests::ordinary::plain",
        })

        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(set(re.findall(r"^(orphan(?: test)? module): (\S+)",
                                        result.stdout, re.MULTILINE)), {
            ("orphan module", "crates/fixture/src/lost.rs"),
            ("orphan test module", "crates/fixture/src/tests/lost.rs"),
        })

    def test_path_attribute_only_registers_its_resolved_file(self):
        self.write_source("lib.rs", '#[path = "feature.rs"] mod production;\n'
                          '#[cfg(test)] mod tests;\n')
        self.write_source("feature.rs", "pub fn feature() {}\n")
        self.write_source("tests/mod.rs", "")
        self.write_source("tests/feature.rs", '#[test] fn lost_coverage() { panic!("must run"); }\n')
        self.write_source("unregistered/feature.rs", "pub fn unregistered() {}\n")

        # The compiler proves the colliding test is absent, rather than merely
        # relying on the guard's interpretation of module registration.
        binary = self.root / "fixture-test"
        compiled = subprocess.run(["rustc", "--test", str(self.source / "lib.rs"),
                                   "-o", str(binary)], text=True, capture_output=True)
        self.assertEqual(compiled.returncode, 0, compiled.stdout + compiled.stderr)
        listing = subprocess.run([str(binary), "--list"], text=True, capture_output=True)
        self.assertEqual(listing.returncode, 0, listing.stdout + listing.stderr)
        self.assertIn("0 tests, 0 benchmarks", listing.stdout)

        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(set(re.findall(r"^(orphan(?: test)? module): (\S+)",
                                        result.stdout, re.MULTILINE)), {
            ("orphan test module", "crates/fixture/src/tests/feature.rs"),
            ("orphan module", "crates/fixture/src/unregistered/feature.rs"),
        })

    def test_genuine_paths_and_lexical_declarations_still_register(self):
        self.write_source("lib.rs", '#[path = "feature.rs"] mod production;\n'
                          'mod nested;\n#[cfg(test)] mod tests;\n')
        self.write_source("feature.rs", "")
        self.write_source("nested/mod.rs", '#[path = "./../relative.rs"] mod relocated;\n'
                          '#[cfg(any())]\n#[path = "disabled.rs"] mod inactive;\n')
        self.write_source("relative.rs", "")
        self.write_source("nested/disabled.rs", "")
        self.write_source("tests/mod.rs", '#[path = "../nested/../tests/feature.rs"] mod renamed;\n'
                          'mod r#type;\n/* mod lost; */\n'
                          'const TEXT: &str = r#"mod lost;"#;\n')
        self.write_source("tests/feature.rs", "")
        self.write_source("tests/type.rs", "")

        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        # Neither a comment nor a raw string declares the test. Conditional
        # declarations above remain accepted without evaluating their cfg.
        self.write_source("tests/lost.rs", "")
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("orphan test module: crates/fixture/src/tests/lost.rs", result.stdout)

    def test_raw_path_literals_match_compiler_and_reject_false_registrations(self):
        variants = {
            "plain": lambda path: f'"{path}"',
            "raw": lambda path: f'r"{path}"',
            "hashed": lambda path: f'r#"{path}"#',
            "multi_hash": lambda path: f'r###"{path}"###',
        }
        expected = set()
        orphans = set()
        for directory, module_prefix in (("", ""), ("tests/", "tests::")):
            owner = '#[cfg(test)] mod tests;\n' if not directory else ""
            for name, literal in variants.items():
                owner += (f'#[path = {literal(f"{name}/direct.rs")}] mod direct_{name};\n'
                          f'mod {name} {{ #[path = {literal("chosen.rs")}] mod renamed; }}\n'
                          f'#[path = {literal(f"relocated_{name}")}] mod override_{name} {{\n'
                          f'    #[path = {literal("chosen.rs")}] mod renamed;\n'
                          '}\n')
                for path, module in (
                    (f"{name}/direct.rs", f"direct_{name}"),
                    (f"{name}/chosen.rs", f"{name}::renamed"),
                    (f"relocated_{name}/chosen.rs", f"override_{name}::renamed"),
                ):
                    self.write_source(directory + path, "#[test] fn registered() {}\n")
                    expected.add(f"{module_prefix}{module}::registered")
                # A path override must not license the default same-name file
                # or an unrelated file with the destination's basename.
                for path in (f"{name}/renamed.rs", f"unregistered/{name}/chosen.rs"):
                    orphans.add(directory + path)
            owner += ('/* #[path = r#"comment.rs"#] mod comment_only; */\n'
                      'const TEXT: &str = r####"#[path = r###"raw_text.rs"###] '
                      'mod string_only;"####;\n')
            orphans.update({directory + "comment.rs", directory + "raw_text.rs"})
            self.write_source(directory + ("mod.rs" if directory else "lib.rs"), owner)

        binary = self.root / "fixture-test"
        compiled = subprocess.run(["rustc", "--edition=2024", "--test",
                                   str(self.source / "lib.rs"), "-o", str(binary)],
                                  text=True, capture_output=True)
        self.assertEqual(compiled.returncode, 0, compiled.stdout + compiled.stderr)
        listing = subprocess.run([str(binary), "--list"], text=True, capture_output=True)
        self.assertEqual(listing.returncode, 0, listing.stdout + listing.stderr)
        self.assertEqual(set(re.findall(r"^(.*): test$", listing.stdout, re.MULTILINE)), expected)
        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        for path in orphans:
            self.write_source(path, '#[test] fn never_registered() { panic!("lost test"); }\n')
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(set(re.findall(r"^orphan(?: test)? module: (\S+)",
                                        result.stdout, re.MULTILINE)),
                         {f"crates/fixture/src/{path}" for path in orphans})

    def test_inline_path_directories_match_compiler_and_reject_collisions(self):
        self.write_source("lib.rs", 'mod external;\nmod directory;\n'
                          'mod inner {\n'
                          '    #[path = "chosen.rs"] pub(crate) mod renamed;\n'
                          '    mod r#type { #[path = "chosen.rs"] mod renamed; }\n'
                          '}\n'
                          'mod sibling { #[path = "chosen.rs"] mod renamed; }\n')
        # Both mod.rs and ordinary file modules contain nested inline modules.
        # An explicit inline path overrides the ordinary file's stem directory.
        owner = ('const TEXT: &str = r#"mod misleading { }"#;\n'
                 '/* mod misleading { */\n'
                 'mod inner {\n'
                 '    fn braces() { let _ = "}"; }\n'
                 '    #[path = "chosen.rs"] mod renamed;\n'
                 '    mod deep { #[path = "./chosen.rs"] mod renamed; }\n'
                 '}\n'
                 '#[path = "relocated"] mod overridden {\n'
                 '    #[path = "chosen.rs"] mod renamed;\n'
                 '    mod deep { #[path = "chosen.rs"] mod renamed; }\n'
                 '}\n'
                 '#[path = "after.rs"] mod after;\n')
        self.write_source("external.rs", owner)
        self.write_source("directory/mod.rs", owner)
        destinations = {
            "inner/chosen.rs": "inner::renamed",
            "inner/type/chosen.rs": "inner::r#type::renamed",
            "sibling/chosen.rs": "sibling::renamed",
            "external/inner/chosen.rs": "external::inner::renamed",
            "external/inner/deep/chosen.rs": "external::inner::deep::renamed",
            "relocated/chosen.rs": "external::overridden::renamed",
            "relocated/deep/chosen.rs": "external::overridden::deep::renamed",
            "after.rs": "external::after",
            "directory/inner/chosen.rs": "directory::inner::renamed",
            "directory/inner/deep/chosen.rs": "directory::inner::deep::renamed",
            "directory/relocated/chosen.rs": "directory::overridden::renamed",
            "directory/relocated/deep/chosen.rs": "directory::overridden::deep::renamed",
            "directory/after.rs": "directory::after",
        }
        for path in destinations:
            self.write_source(path, "#[test] fn registered_inline_path() {}\n")

        binary = self.root / "fixture-test"
        compiled = subprocess.run(["rustc", "--test", str(self.source / "lib.rs"),
                                   "-o", str(binary)], text=True, capture_output=True)
        self.assertEqual(compiled.returncode, 0, compiled.stdout + compiled.stderr)
        listing = subprocess.run([str(binary), "--list"], text=True, capture_output=True)
        self.assertEqual(listing.returncode, 0, listing.stdout + listing.stderr)
        self.assertEqual(set(re.findall(r"^(.*): test$", listing.stdout, re.MULTILINE)),
                         {f"{module}::registered_inline_path" for module in destinations.values()})

        result = self.run_guard()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

        # Neither a root-relative guess nor another same-basename file may be
        # mistaken for one of the compiler-verified inline destinations.
        for path in ("chosen.rs", "unregistered/chosen.rs", "tests/chosen.rs"):
            self.write_source(path, '#[test] fn lost_coverage() { panic!("must run"); }\n')
        result = self.run_guard()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(set(re.findall(r"^(orphan(?: test)? module): (\S+)",
                                        result.stdout, re.MULTILINE)), {
            ("orphan module", "crates/fixture/src/chosen.rs"),
            ("orphan module", "crates/fixture/src/unregistered/chosen.rs"),
            ("orphan test module", "crates/fixture/src/tests/chosen.rs"),
        })


class ScriptFailClosedTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="script-fail-closed-", dir=SCRATCH_ROOT)
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        make_script_groups(self.root / "scripts")

    def test_history_note_producers_cannot_use_qualified_or_literal_event(self):
        guard = self.root / "scripts/history/check-history-note-size.sh"
        shutil.copy2(SCRIPTS_ROOT / script_path(guard.name), guard)
        owner = self.root / "crates/orbit-engine/src/context/outcome.rs"
        owner.parent.mkdir(parents=True)
        shutil.copy2(SCRIPTS.parents[1] / "crates/orbit-engine/src/context/outcome.rs", owner)
        other = self.root / "crates/probe/src/lib.rs"
        other.parent.mkdir(parents=True)
        for event in ("orbit_engine::WORKFLOW_RUN_FAILED_EVENT", '"workflow_run_failed"'):
            with self.subTest(event=event):
                other.write_text(f"let value = Record {{ status_event: Some({event}.to_string()) }};\n")
                result = subprocess.run(["/bin/bash", str(guard)], capture_output=True, text=True)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("notes must be built", result.stdout)

    def test_ci_failure_patterns_must_be_in_the_report_step(self):
        guard = self.root / "scripts/ci/check-ci-failure-reporting.sh"
        shutil.copy2(SCRIPTS_ROOT / script_path(guard.name), guard)
        workflow = self.root / ".github/workflows/ci.yml"
        workflow.parent.mkdir(parents=True)
        source = (SCRIPTS.parents[1] / ".github/workflows/ci.yml").read_text()
        workflow.write_text(source)
        result = subprocess.run(["/bin/bash", str(guard)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for old, replacement in (("        if: failure()\n        env:", "        if: always()\n        env:"),
                                 ("          exit 0\n\n  # [ORB-20394]", "          true\n\n  # [ORB-20394]")):
            with self.subTest(pattern=old):
                self.assertIn(old, source)
                workflow.write_text(source.replace(old, replacement, 1) + "\n# if: failure()\n# exit 0\n")
                result = subprocess.run(["/bin/bash", str(guard)], capture_output=True, text=True)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_ci_failure_final_scan_fails_closed(self):
        guard = self.root / "scripts/ci/check-ci-failure-reporting.sh"
        shutil.copy2(SCRIPTS_ROOT / script_path(guard.name), guard)
        workflow = self.root / ".github/workflows/ci.yml"
        workflow.parent.mkdir(parents=True)
        source = (SCRIPTS.parents[1] / ".github/workflows/ci.yml").read_text()
        workflow.write_text(source)
        bindir = self.root / "bin"
        bindir.mkdir()
        rg = bindir / "rg"
        real_rg = shutil.which("rg")
        self.assertIsNotNone(real_rg)
        rg.write_text(f'#!/bin/bash\nif [[ "$1" == "-n" ]]; then echo reader-error >&2; exit 2; fi\nexec "{real_rg}" "$@"\n')
        rg.chmod(0o755)
        env = os.environ.copy()
        env["PATH"] = str(bindir) + os.pathsep + env["PATH"]
        result = subprocess.run(["/bin/bash", str(guard)], env=env, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(str(workflow), result.stderr)
        self.assertIn("failed to scan", result.stderr)
        result = subprocess.run(["/bin/bash", str(guard)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        workflow.write_text(source + "\n# github-actions\n")
        result = subprocess.run(["/bin/bash", str(guard)], capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("must not create", result.stderr)

    def test_public_ids_after_test_only_non_module_items_are_rejected(self):
        guard = self.root / "scripts/rust-style/check-public-artifact-ids.py"
        shutil.copy2(SCRIPTS_ROOT / script_path(guard.name), guard)
        source = self.root / "crates/fixture/src/lib.rs"
        source.parent.mkdir(parents=True)
        for item in ("use std::fmt;", "fn helper() {}", "const HELPER: u8 = 0;"):
            with self.subTest(item=item):
                source.write_text('#[cfg(test)]\n' + item + '\nmod production {\n'
                                  '    pub const LABEL: &str = "ORB-12345";\n}\n')
                result = subprocess.run([sys.executable, str(guard)], capture_output=True, text=True)
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("ORB-12345", result.stderr)

    def test_checkout_under_tests_directory_still_scans_crate_sources(self):
        checkout = self.root / "tests" / "orbit"
        guard = checkout / "scripts/rust-style/check-public-artifact-ids.py"
        guard.parent.mkdir(parents=True)
        shutil.copy2(SCRIPTS_ROOT / script_path(guard.name), guard)
        source = checkout / "crates/example/src/lib.rs"
        source.parent.mkdir(parents=True)
        source.write_text('pub const LABEL: &str = "ORB-123";\n')
        skipped = checkout / "crates/example/src/tests/hidden.rs"
        skipped.parent.mkdir(parents=True)
        skipped.write_text('pub const LABEL: &str = "ORB-999";\n')
        result = subprocess.run([sys.executable, str(guard)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("ORB-123", result.stderr)
        self.assertNotIn("ORB-999", result.stderr)
        self.assertIn("crates/example/src/lib.rs", result.stderr)

    def test_public_ids_after_multiline_test_module_text_are_rejected(self):
        guard = self.root / "scripts/rust-style/check-public-artifact-ids.py"
        shutil.copy2(SCRIPTS_ROOT / script_path(guard.name), guard)
        source = self.root / "crates/fixture/src/lib.rs"
        source.parent.mkdir(parents=True)
        source.write_text('''#[cfg(test)]
mod actual_tests {
    const _LABEL: &str = "ORB-123456";
}

pub fn production() {
    {
        let _example = "
#[cfg(test)]
mod fixtures {
";
    }
    println!("ORB-999999");
}
''')
        result = subprocess.run([sys.executable, str(guard)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("crates/fixture/src/lib.rs:13:", result.stderr)
        self.assertIn("ORB-999999", result.stderr)
        self.assertNotIn("ORB-123456", result.stderr)

    def test_public_ids_after_restricted_visibility_test_module_only_flag_production(self):
        guard = self.root / "scripts/rust-style/check-public-artifact-ids.py"
        shutil.copy2(SCRIPTS_ROOT / script_path(guard.name), guard)
        source = self.root / "crates/fixture/src/lib.rs"
        source.parent.mkdir(parents=True)
        test_module = '#[cfg(test)]\npub(crate)mod tests { const LABEL: &str = "ORB-999"; }\n'
        source.write_text(test_module)
        ignored_test_id = subprocess.run([sys.executable, str(guard)], capture_output=True, text=True)
        self.assertEqual(ignored_test_id.returncode, 0,
                         ignored_test_id.stdout + ignored_test_id.stderr)

        source.write_text(test_module + 'pub const LABEL: &str = "ORB-999";\n')
        binary = self.root / "fixture-tests"
        compiled = subprocess.run(["rustc", "--test", str(source), "-o", str(binary)],
                                 capture_output=True, text=True)
        self.assertEqual(compiled.returncode, 0, compiled.stdout + compiled.stderr)

        production_id = subprocess.run([sys.executable, str(guard)], capture_output=True, text=True)
        self.assertEqual(production_id.returncode, 1, production_id.stdout + production_id.stderr)
        self.assertIn("crates/fixture/src/lib.rs:3:", production_id.stderr)
        self.assertIn("ORB-999", production_id.stderr)
        self.assertNotIn("crates/fixture/src/lib.rs:2:", production_id.stderr)

    def test_public_ids_inside_multiline_strings_are_rejected(self):
        guard = self.root / "scripts/rust-style/check-public-artifact-ids.py"
        shutil.copy2(SCRIPTS_ROOT / script_path(guard.name), guard)
        source = self.root / "crates/fixture/src/lib.rs"
        source.parent.mkdir(parents=True)
        rejected = {
            "raw": 'fn schema() {\n    let _sql = r#"\n        -- note ORB-10021\n    "#;\n}\n',
            "normal": 'fn note() {\n    let _text = "\n        ADR-004\n    ";\n}\n',
            "raw hashes": 'fn note() {\n    let _text = r##"\n        F2026-01-001\n    "##;\n}\n',
        }
        for name, text in rejected.items():
            with self.subTest(name=name):
                source.write_text(text)
                result = subprocess.run([sys.executable, str(guard)], capture_output=True, text=True)
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("concrete artifact ID", result.stderr)
        accepted = {
            "comment": 'fn note() {\n    // ORB-10021\n    let _text = r#"\n        fine\n    "#;\n}\n',
            "block": 'fn note() {\n    /*\n    ORB-10021\n    */\n    let _text = r#"fine"#;\n}\n',
            "block comment beside a string": 'fn note() { /* " ORB-10021 */ let _text = "fine"; }\n',
            "char": "fn note() {\n    let _quote = '\"';\n    // ORB-1\n    let _text = r#\"fine\"#;\n}\n",
        }
        for name, text in accepted.items():
            with self.subTest(name=name):
                source.write_text(text)
                result = subprocess.run([sys.executable, str(guard)], capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_crate_guides_require_ripgrep(self):
        guard = self.root / "scripts/docs/check-crate-agent-guides.sh"
        shutil.copy2(SCRIPTS_ROOT / script_path(guard.name), guard)
        crates = self.root / "crates"
        for name in ("orbit-cli", "orbit-cmd", "orbit-common", "orbit-core", "orbit-engine",
                     "orbit-mcp", "orbit-runtime", "orbit-store", "orbit-types"):
            directory = crates / name
            directory.mkdir(parents=True)
            (directory / "AGENTS.md").write_text("Guide\n")
            (directory / "CLAUDE.md").write_text("@AGENTS.md\n")
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        for tool in ("dirname", "find", "sort", "readlink"):
            (bin_dir / tool).symlink_to(shutil.which(tool))
        result = subprocess.run(["/bin/bash", str(guard)], capture_output=True, text=True,
                                env=dict(os.environ, PATH=str(bin_dir)))
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("ripgrep", result.stderr)

    def test_crate_guides_reject_failed_discovery_and_link_scans(self):
        guard = self.root / "scripts/docs/check-crate-agent-guides.sh"
        shutil.copy2(SCRIPTS_ROOT / script_path(guard.name), guard)
        for name in ("orbit-cli", "orbit-cmd", "orbit-common", "orbit-core", "orbit-engine",
                     "orbit-mcp", "orbit-runtime", "orbit-store", "orbit-types"):
            directory = self.root / "crates" / name
            directory.mkdir(parents=True)
            (directory / "AGENTS.md").write_text("Guide\n")
            (directory / "CLAUDE.md").write_text("@AGENTS.md\n")
        (self.root / "AGENTS.md").write_text("# Guide\n")
        (self.root / "CLAUDE.md").write_text("@AGENTS.md\n")
        bindir = self.root / "bin"
        bindir.mkdir()
        env = dict(os.environ, PATH=str(bindir) + os.pathsep + os.environ["PATH"])
        for tool, diagnostic in (("find", "failed to discover guides"), ("rg", "failed to scan links")):
            stub = bindir / tool
            stub.write_text("#!/bin/sh\necho partial\nexit 2\n")
            stub.chmod(0o755)
            result = subprocess.run(["/bin/bash", str(guard)], env=env, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn(diagnostic, result.stderr)
            stub.unlink()
        (self.root / "AGENTS.md").write_text("[missing](missing.md)\n")
        result = subprocess.run(["/bin/bash", str(guard)], env=env, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not resolve", result.stdout)

    def test_crate_guides_reject_empty_root_guide(self):
        guard = self.root / "scripts/docs/check-crate-agent-guides.sh"
        shutil.copy2(SCRIPTS_ROOT / script_path(guard.name), guard)
        for name in ("orbit-cli", "orbit-cmd", "orbit-common", "orbit-core", "orbit-engine",
                     "orbit-mcp", "orbit-runtime", "orbit-store", "orbit-types"):
            directory = self.root / "crates" / name
            directory.mkdir(parents=True)
            (directory / "AGENTS.md").write_text("Guide\n")
            (directory / "CLAUDE.md").write_text("@AGENTS.md\n")
        (self.root / "CLAUDE.md").write_text("@AGENTS.md\n")
        root_guide = self.root / "AGENTS.md"
        root_guide.write_text("")
        result = subprocess.run(["/bin/bash", str(guard)], capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("AGENTS.md is empty", result.stdout)
        root_guide.write_text("# Workspace rules\n")
        result = subprocess.run(["/bin/bash", str(guard)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("crate agent guide guard passed", result.stdout)
        nested = self.root / "crates/orbit-core/src/nested/AGENTS.md"
        nested.parent.mkdir(parents=True)
        nested.write_text("# Nested guide\n")
        result = subprocess.run(["/bin/bash", str(guard)], capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("CLAUDE.md", result.stdout + result.stderr)

    def test_crate_guides_handle_empty_discovery_and_reject_directories(self):
        guard = self.root / "scripts/docs/check-crate-agent-guides.sh"
        shutil.copy2(SCRIPTS_ROOT / script_path(guard.name), guard)
        (self.root / "AGENTS.md").write_text("# Workspace rules\n")
        (self.root / "CLAUDE.md").write_text("@AGENTS.md\n")
        crates = self.root / "crates"
        crates.mkdir()
        result = subprocess.run(["bash", str(guard)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn("crates/orbit-cli/AGENTS.md must exist", result.stdout)
        self.assertEqual(result.stderr, "")
        guide = crates / "optional/AGENTS.md"
        guide.mkdir(parents=True)
        (guide.parent / "CLAUDE.md").write_text("@AGENTS.md\n")
        result = subprocess.run(["bash", str(guard)], capture_output=True, text=True)
        self.assertIn("crates/optional/AGENTS.md must be a regular file", result.stdout)

    def test_cache_rejects_unset_or_empty_home_before_any_path_operation(self):
        guard = SCRIPTS_ROOT / "build/compiler-cache.sh"
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        marker = self.root / "path-operation"
        # Never let a regressed HOME check actually touch /compiler or /bin.
        for tool in ("mkdir", "rm", "curl", "dirname", "sccache"):
            stub = bin_dir / tool
            stub.write_text('#!/bin/sh\n: > "$PATH_OPERATION"\nexit 99\n')
            stub.chmod(0o755)
        for home in (None, ""):
            for command in (("status",), ("setup", "--install"), ("remove", "--yes")):
                with self.subTest(home=home, command=command):
                    env = dict(os.environ, PATH=str(bin_dir), PATH_OPERATION=str(marker))
                    env.pop("HOME", None)
                    env.pop("SCCACHE_DIR", None)
                    if home is not None:
                        env["HOME"] = home
                    marker.unlink(missing_ok=True)
                    result = subprocess.run(["/bin/bash", str(guard), *command], env=env,
                                            text=True, capture_output=True)
                    self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertIn("HOME is unset", result.stderr)
                    self.assertEqual(result.stdout, "")
                    self.assertFalse(marker.exists(), "derived a path before rejecting HOME")

    def test_smoke_npm_registry_isolation_rejects_scratch_allocation_failure(self):
        script = SCRIPTS_ROOT / "release/smoke-npm-install.sh"
        bin_dir = self.root / "bin"
        bin_dir.mkdir(parents=True, exist_ok=True)
        real_mktemp = shutil.which("mktemp")
        self.assertIsNotNone(real_mktemp)
        mktemp_stub = bin_dir / "mktemp"
        mktemp_stub.write_text(f"""#!/bin/sh
for arg in "$@"; do
    case "$arg" in
        *registry-check*)
            exit 1
            ;;
    esac
done
exec {shlex.quote(real_mktemp)} "$@"
""")
        mktemp_stub.chmod(0o755)

        env = dict(os.environ, PATH=f"{bin_dir}:{os.environ['PATH']}")
        result = subprocess.run(
            ["/bin/bash", str(script), "--dry-run-registry-isolation"],
            env=env,
            text=True,
            capture_output=True,
        )
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("FAIL:", result.stderr)
        self.assertIn("diagnostic scratch allocation failed", result.stderr)
        self.assertNotIn("refused workspace init still registered a workspace", result.stderr)
        self.assertNotIn("empty registry was reported as registered", result.stderr)
        self.assertFalse(Path("/out").exists(), "opened /out on the host")
        self.assertFalse(Path("/err").exists(), "opened /err on the host")


class StabilityCheckTests(unittest.TestCase):
    """Drive scripts/architecture/check-stability.sh against recorded `cargo metadata`."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="stability-", dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        make_script_groups(self.root / "scripts")
        shutil.copy2(SCRIPTS_ROOT / "architecture/check-stability.sh", self.root / "scripts/architecture")
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        cargo = bin_dir / "cargo"
        cargo.write_text('#!/bin/sh\n[ "$1" = metadata ] || exit 64\ncat "$STABILITY_METADATA"\n')
        cargo.chmod(0o755)
        self.env = dict(os.environ, PATH=f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
                        STABILITY_METADATA=str(self.root / "metadata.json"))

    def run_check(self, packages):
        """`packages` maps a crate name to its `[package.metadata]` value."""
        (self.root / "metadata.json").write_text(json.dumps({
            "workspace_members": [f"path+file:///w/{name}#0.1.0" for name in packages],
            "packages": [{"id": f"path+file:///w/{name}#0.1.0", "name": name, "metadata": metadata}
                         for name, metadata in packages.items()],
        }))
        return subprocess.run(["bash", str(self.root / "scripts/architecture/check-stability.sh")],
                              env=self.env, text=True, capture_output=True)

    @staticmethod
    def tier(value):
        return {"orbit": {"stability": value}}

    def test_valid_tiers_print_the_table(self):
        result = self.run_check({"orbit-web": self.tier("experimental"), "orbit-core": self.tier("stable"),
                                 "orbit-cli": self.tier("internal"), "helper": None})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([line.split() for line in result.stdout.splitlines()],
                         [["crate", "tier"], ["orbit-cli", "internal"], ["orbit-core", "stable"],
                          ["orbit-web", "experimental"]])
        self.assertEqual(result.stderr, "")

    def test_each_invalid_tier_is_one_named_error(self):
        invalid = {
            "orbit-array": ["stable"],
            "orbit-empty-array": [],
            "orbit-map": {"tier": "stable"},
            "orbit-number": 1,
            "orbit-bool": True,
            "orbit-unknown": "beta",
        }
        packages = {name: self.tier(value) for name, value in invalid.items()}
        packages.update({"orbit-core": self.tier("stable"), "orbit-missing": {"orbit": {}},
                         "orbit-no-metadata": None})
        result = self.run_check(packages)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertNotIn("Traceback", result.stderr)
        expected = [f"stability check failed: {name}: invalid stability {json.dumps(value)} "
                    "(allowed: ['experimental', 'internal', 'stable'])"
                    for name, value in invalid.items()]
        expected += [f'stability check failed: {name}: missing [package.metadata.orbit] stability = "<tier>"'
                     for name in ("orbit-missing", "orbit-no-metadata")]
        self.assertEqual(sorted(result.stderr.splitlines()), sorted(expected))


class DoctestFenceGuardTests(unittest.TestCase):
    """Script boundary for runnable fences in line and block doc comments."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="doctest-fences-", dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        guard = self.root / "scripts" / "docs/check-doctest-fences.sh"
        guard.parent.mkdir(parents=True)
        shutil.copy2(SCRIPTS_ROOT / "docs/check-doctest-fences.sh", guard)
        self.guard = guard
        self.source = self.root / "crates" / "probe" / "src" / "lib.rs"
        self.source.parent.mkdir(parents=True)

    def run_guard(self, source):
        self.source.write_text(source)
        return subprocess.run(["/bin/bash", str(self.guard)], text=True, capture_output=True)

    def assert_fence_at(self, source, line):
        result = self.run_guard(source)
        diagnostic = f"crates/probe/src/lib.rs:{line}:"
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(result.stderr.count(diagnostic), 1, result.stderr)
        self.assertIn("runnable Rust doc fence", result.stderr)
        self.assertEqual(result.stdout, "")
        return result

    def assert_clean(self, source):
        result = self.run_guard(source + "pub fn value() {}\n")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(result.stdout, "check-doctest-fences: no runnable Rust doc fences\n")
        self.assertEqual(result.stderr, "")

    def test_target_specific_ignore_fences_are_runnable_on_other_targets(self):
        for info in ("ignore-windows", "ignore-linux", "rust,ignore-windows"):
            with self.subTest(info=info):
                self.assert_fence_at(f"/// ```{info}\n/// let value = 1;\n/// ```\n", 1)
        self.assert_clean("/// ```ignore\n/// ignored\n/// ```\n")

    def test_block_doc_runnable_rust_fences_report_path_and_line(self):
        # The observed false negative: a block doc rustdoc runs and the guard missed.
        cases = {
            "outer": "/**\n```rust\nassert_eq!(1, 2);\n```\n*/\npub fn value() {}\n",
            "inner": "/*!\n```rust\nassert_eq!(1, 2);\n```\n*/\npub fn value() {}\n",
            "starred-outer": "/**\n * ```rust\n * assert_eq!(1, 2);\n * ```\n */\npub fn value() {}\n",
            "starred-inner": "/*!\n * ```rust\n * assert_eq!(1, 2);\n * ```\n */\npub fn value() {}\n",
        }
        for name, source in cases.items():
            with self.subTest(name=name):
                self.assert_fence_at(source, 2)

    def test_block_doc_fence_content_is_not_a_second_fence(self):
        source = "/**\n```rust\nlet marker = \"```\";\n```\n*/\npub fn value() {}\n"
        result = self.assert_fence_at(source, 2)
        self.assertNotIn("crates/probe/src/lib.rs:3:", result.stderr)

    def test_line_doc_runnable_rust_fences_still_fail(self):
        outer = "/// ```rust\n/// assert_eq!(1, 2);\n/// ```\npub fn value() {}\n"
        inner = "//! ```rust\n//! assert_eq!(1, 2);\n//! ```\npub fn value() {}\n"
        with self.subTest(name="outer"):
            self.assert_fence_at(outer, 1)
        with self.subTest(name="inner"):
            self.assert_fence_at(inner, 1)

    def test_long_runnable_fences_fail_in_line_and_block_docs(self):
        cases = {
            "line-four-backtick": ("/// ````rust\n/// assert_eq!(1, 2);\n/// ````\npub fn value() {}\n", 1),
            "line-five-backtick": ("/// `````rust\n/// assert_eq!(1, 2);\n/// `````\npub fn value() {}\n", 1),
            "line-four-tilde": ("/// ~~~~rust\n/// assert_eq!(1, 2);\n/// ~~~~\npub fn value() {}\n", 1),
            "block-four-backtick": ("/**\n````rust\nassert_eq!(1, 2);\n````\n*/\npub fn value() {}\n", 2),
            "block-four-tilde": ("/**\n~~~~rust\nassert_eq!(1, 2);\n~~~~\n*/\npub fn value() {}\n", 2),
        }
        for name, (source, line) in cases.items():
            with self.subTest(name=name):
                self.assert_fence_at(source, line)

    def test_long_fence_closes_only_on_long_run_without_info(self):
        short_stays = "/**\n````rust\n```\nassert_eq!(1, 2);\n````\n*/\npub fn value() {}\n"
        result = self.assert_fence_at(short_stays, 2)
        self.assertNotIn("crates/probe/src/lib.rs:3:", result.stderr)
        longer_closes = "/**\n````rust\nassert_eq!(1, 2);\n`````\n*/\npub fn value() {}\n"
        self.assert_fence_at(longer_closes, 2)
        info_stays = "/// ````rust\n/// assert_eq!(1, 2);\n/// ```` rust\n/// ````\npub fn value() {}\n"
        result = self.assert_fence_at(info_stays, 1)
        self.assertNotIn("crates/probe/src/lib.rs:3:", result.stderr)

    def test_embedded_close_inside_long_ignore_stays_clean(self):
        cases = {
            "line-ignore": "/// ````ignore\n/// ```\n/// not rust\n/// ````\npub fn value() {}\n",
            "block-text": "/**\n````text\n```\nnot rust\n````\n*/\npub fn value() {}\n",
        }
        for name, source in cases.items():
            with self.subTest(name=name):
                self.assert_clean(source)

    def test_unterminated_fence_does_not_hide_a_later_items_runnable_fence(self):
        # Each item has its own docs: item A's unclosed text fence cannot
        # swallow item B's runnable fence.
        source = (
            "/// ```text\n"
            "/// unclosed\n"
            "pub fn first() {}\n"
            "\n"
            "/// ```rust\n"
            "/// assert_eq!(1, 2);\n"
            "/// ```\n"
            "pub fn second() {}\n"
        )
        self.assert_fence_at(source, 5)
        block = "/// ```text\npub fn first() {}\n/**\n```rust\nassert_eq!(1, 2);\n```\n*/\npub fn second() {}\n"
        self.assert_fence_at(block, 4)

    def test_fence_spans_attributes_and_plain_comments_within_one_item(self):
        self.assert_clean(
            "/// ```rust,ignore\n"
            "#[cfg(\n    test\n)]\n"
            "// a plain comment\n"
            "/// assert_eq!(1, 2);\n"
            "/// ```\n"
        )

    def test_ignored_and_non_rust_fences_pass(self):
        cases = {
            "line-ignore": "/// ```rust,ignore\n/// assert_eq!(1, 2);\n/// ```\n",
            "line-text": "/// ```text\n/// not rust\n/// ```\n",
            "inner-line-json": "//! ```json\n//! {}\n//! ```\n",
            "block-ignore": "/**\n```rust,ignore\nassert_eq!(1, 2);\n```\n*/\n",
            "block-text": "/*!\n```yaml\nkey: true\n```\n*/\n",
            "ignore-closed-in-block": "/// ```rust,ignore\n/**\nstill ignored\n```\n*/\n",
            "banner-not-doc": "/***\n```rust\nassert_eq!(1, 2);\n```\n*/\n",
            "raw-string": (
                'const SAMPLE: &str = r#"\n'
                "/**\n"
                "```rust\n"
                "assert_eq!(1, 2);\n"
                "```\n"
                "*/\n"
                '"#;\n'
            ),
            # Literal and ordinary-comment lines shaped like line docs are
            # not docs: rustdoc never sees them.
            "raw-string-line-doc": (
                'const SAMPLE: &str = r#"\n'
                "    /// ```rust\n"
                "    /// assert_eq!(1, 2);\n"
                "    /// ```\n"
                "    //! ```\n"
                '"#;\n'
            ),
            "cooked-string-line-doc": 'const SAMPLE: &str = "\n/// ```rust\n\\\n//! ```\n";\n',
            "block-comment-line-doc": "/*\n/// ```rust\n/// assert_eq!(1, 2);\n//! ```\n*/\n",
            "nested-block-comment-line-doc": "/* outer /* inner */\n/// ```rust\n*/\n",
        }
        for name, source in cases.items():
            with self.subTest(name=name):
                self.assert_clean(source)

    def test_real_docs_beside_literals_and_plain_comments_still_fail(self):
        # The literal or comment ends on the line before; the next line is a
        # real doc again and keeps its own source position.
        cases = {
            "after-raw-string": (
                'const SAMPLE: &str = r#"\n/// ```rust\n"#;\n'
                "/// ```rust\n/// assert_eq!(1, 2);\n/// ```\npub fn value() {}\n", 4),
            "after-block-comment": (
                "/*\n/// ```text\n*/\n/// ```rust\n/// assert_eq!(1, 2);\n/// ```\npub fn value() {}\n", 4),
            "block-doc-after-raw-string": (
                'const SAMPLE: &str = r#"\n//! ```rust\n"#;\n'
                "/**\n```rust\nassert_eq!(1, 2);\n```\n*/\npub fn value() {}\n", 5),
        }
        for name, (source, line) in cases.items():
            with self.subTest(name=name):
                result = self.assert_fence_at(source, line)
                self.assertNotIn("crates/probe/src/lib.rs:2:", result.stderr)


class PythonPreflightTests(unittest.TestCase):
    """Drive scripts/ci/require-python.sh and the make gates with a stub python3."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="python-preflight-", dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.scripts = self.root / "scripts"
        make_script_groups(self.scripts)
        (self.root / ".github/workflows").mkdir(parents=True)
        shutil.copy2(SCRIPTS.parents[1] / "Makefile", self.root / "Makefile")
        shutil.copy2(SCRIPTS_ROOT / "ci/require-python.sh", self.scripts / "ci/require-python.sh")
        shutil.copy2(SCRIPTS_ROOT / "ci/ci-guardrails.sh", self.scripts / "ci/ci-guardrails.sh")
        shutil.copy2(SCRIPTS / "ci-self-test-inputs.sh", self.scripts / "ci")
        self.stub_script("check-dependency-direction.sh",
                         '#!/bin/sh\necho "check-dependency-direction.sh $*" >> "$GUARD_TEST_LOG"\n')
        self.stub_script("build-budget.py",
                         '#!/bin/sh\necho "build-budget.py $*" >> "$GUARD_TEST_LOG"\n')
        self.log = self.root / "gate.log"

    def stub(self, name, text):
        path = self.bin / name
        path.write_text(text)
        path.chmod(0o755)

    def stub_script(self, name, text):
        path = self.scripts / script_path(name)
        path.write_text(text)
        path.chmod(0o755)

    def stub_python(self, version):
        self.stub("python3", f"#!/bin/sh\necho {version}\n")

    def env(self):
        # The stub directory comes first; /usr/bin:/bin keep the shell tools.
        return dict(os.environ, PATH=f"{self.bin}:/usr/bin:/bin", GUARD_TEST_LOG=str(self.log))

    def run_command(self, *command):
        return subprocess.run(list(command), env=self.env(), text=True, capture_output=True,
                              cwd=self.root)

    def test_python_39_fails_naming_minimum_and_interpreter(self):
        self.stub_python("3.9.6")
        result = self.run_command("/bin/bash", str(self.scripts / "ci/require-python.sh"))
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertEqual(len(result.stderr.strip().splitlines()), 1, result.stderr)
        self.assertIn("Python >= 3.11", result.stderr)
        self.assertIn(f"python3 3.9.6 at {self.bin}/python3", result.stderr)

    def test_python_311_and_newer_pass_silently(self):
        for version in ("3.11.0", "3.12.4", "3.14.4", "4.0.0"):
            with self.subTest(version=version):
                self.stub_python(version)
                result = self.run_command("/bin/bash", str(self.scripts / "ci/require-python.sh"))
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout + result.stderr, "")

    def test_unreadable_version_and_missing_python_fail(self):
        self.stub("python3", "#!/bin/sh\nexit 1\n")
        result = self.run_command("/bin/bash", str(self.scripts / "ci/require-python.sh"))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unknown version", result.stderr)
        (self.bin / "python3").unlink()
        result = subprocess.run(["/bin/bash", str(self.scripts / "ci/require-python.sh")],
                                env=dict(self.env(), PATH=str(self.bin)),
                                text=True, capture_output=True, cwd=self.root)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no python3 is on PATH", result.stderr)

    def test_make_gates_stop_before_running_anything_else(self):
        self.stub_python("3.9.6")
        self.stub("cargo", '#!/bin/sh\necho "$@" >> "$GUARD_TEST_LOG"\n')
        self.stub("rg", "#!/bin/sh\nexit 0\n")
        for target in ("ci-fast", "ci-lint", "ci-lint-affected"):
            with self.subTest(target=target):
                result = self.run_command("make", target, f"CARGO={self.bin}/cargo")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("python3 3.9.6", result.stderr)
                self.assertIn("Python >= 3.11", result.stderr)
                self.assertFalse(self.log.exists(), "a gate ran before the Python preflight")

    def test_ci_guardrails_runs_preflight_before_any_gate(self):
        self.stub_python("3.9.6")
        self.stub("rg", "#!/bin/sh\nexit 1\n")
        self.stub("cargo", '#!/bin/sh\necho "$@" >> "$GUARD_TEST_LOG"\n')
        result = self.run_command("/bin/bash", str(self.scripts / "ci/ci-guardrails.sh"), "--fast")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Python >= 3.11", result.stderr)
        self.assertFalse(self.log.exists(), "a gate ran before the Python preflight")


class RemovedDashboardLabelTests(unittest.TestCase):
    """Drive scripts/docs/check-removed-dashboard-labels.py in a miniature repo."""

    LABEL = "Old Panel Title"
    PANEL = "crates/orbit-web/assets/dashboard/js/panel.js"
    DOC = "docs/design/user-interface/1_overview.md"

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="removed-labels-", dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        scripts = self.root / "scripts"
        make_script_groups(scripts)
        shutil.copy2(SCRIPTS_ROOT / "docs/check-removed-dashboard-labels.py", scripts / "docs")
        shutil.copy2(SCRIPTS_ROOT / "docs/dashboard-js-strings.cjs", scripts / "docs")
        shutil.copy2(SCRIPTS_ROOT / "docs/removal_diff_base.py", scripts / "docs")
        (scripts / "docs/removed-dashboard-labels-allowlist.json").write_text("[]\n")
        self.panel = self.root / self.PANEL
        self.panel.parent.mkdir(parents=True)
        self.panel.write_text(f'export const title = "{self.LABEL}";\n')
        self.doc = self.root / self.DOC
        self.doc.parent.mkdir(parents=True)
        self.doc.write_text(f"# Overview\n\nThe {self.LABEL} panel lists things.\n")
        self.env = dict(os.environ, GIT_CEILING_DIRECTORIES=str(self.root.parent))
        for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "CI_TEST_BASE"):
            self.env.pop(key, None)
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "Guard fixture")
        self.git("config", "user.email", "guard@example.invalid")
        self.git("add", ".")
        self.git("commit", "-qm", "fixture base")
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()

    def git(self, *arguments):
        result = subprocess.run(["git", "-C", str(self.root), *arguments],
                                env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result

    def run_check(self):
        return subprocess.run(
            [sys.executable, str(self.root / "scripts/docs/check-removed-dashboard-labels.py")],
            env=self.env, text=True, capture_output=True)

    def write_allowlist(self, entries):
        (self.root / "scripts/docs/removed-dashboard-labels-allowlist.json").write_text(
            json.dumps(entries))

    def test_comment_context_in_both_versions(self):
        for replacement in (f'export const title = "New Panel"; // "{self.LABEL}"\n',
                            f'/*\n"{self.LABEL}"\n*/\nexport const title = "New Panel";\n'):
            with self.subTest(replacement=replacement):
                self.panel.write_text(replacement)
                result = self.run_check()
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn(self.LABEL, result.stderr)
        self.panel.write_text(f'export const title = "{self.LABEL}"; // retained\n')
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def guard_module(self):
        import importlib.util
        spec = importlib.util.spec_from_file_location(
            "dashboard_labels", self.root / "scripts/docs/check-removed-dashboard-labels.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    def test_first_party_comment_context_is_consistent_by_file_type(self):
        module = self.guard_module()
        for path, visible, hidden in (
            ("panel.js", 'const title = "Old Panel";', '/* hidden\n"Old Panel"\n*/'),
            ("panel.css", 'a::after { content: "Old Panel"; }', '/* hidden\ncontent: "Old Panel";\n*/'),
            ("panel.html", '<div aria-label="Old Panel"></div>', '<!-- hidden\n<div aria-label="Old Panel">\n-->'),
        ):
            with self.subTest(path=path):
                before = "visible(); " if path.endswith(".js") else "visible text "
                shown, commented, trailing = module.source_labels(
                    [(path, visible), (path, hidden), (path, before + hidden)])
                self.assertIn("Old Panel", shown)
                self.assertNotIn("Old Panel", commented)
                self.assertNotIn("Old Panel", trailing)

    def test_unreadable_surviving_source_or_doc_fails(self):
        self.panel.write_text("export const title = 'New Panel';\n")
        for target in (self.panel, self.doc):
            with self.subTest(target=target):
                code = """import pathlib, runpy, sys
original = pathlib.Path.read_text
def read(self, *args, **kwargs):
    if str(self) == sys.argv[2]:
        raise OSError(13, 'fixture read failure', str(self))
    return original(self, *args, **kwargs)
pathlib.Path.read_text = read
sys.path.insert(0, str(pathlib.Path(sys.argv[1]).parent))
runpy.run_path(sys.argv[1], run_name='__main__')
"""
                result = subprocess.run([sys.executable, "-c", code,
                                         str(self.root / "scripts/docs/check-removed-dashboard-labels.py"),
                                         str(target)], env=self.env, text=True, capture_output=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(str(target), result.stderr)
                self.assertIn("fixture read failure", result.stderr)

    def test_removed_label_still_named_in_doc_fails(self):
        self.panel.write_text("export const title = 'New Panel';\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(f'"{self.LABEL}"', result.stderr)
        self.assertIn(self.PANEL, result.stderr)
        self.assertIn(f"{self.DOC}:3", result.stderr)

    def test_binary_dashboard_assets_are_skipped_not_decoded(self):
        fonts = self.root / "crates/orbit-web/assets/dashboard/fonts"
        fonts.mkdir(parents=True)
        # Not valid UTF-8, and a quoted multi-word run a text reader would take as a label.
        kept = fonts / "kept.woff2"
        gone = fonts / "gone.woff2"
        kept.write_bytes(b'wOF2\x00\x01\xff\xfe\x80"Hidden Font Label"\x00')
        gone.write_bytes(b'wOF2\x00\x02\xff\xfe\x80"Gone Font Label"\x00')
        self.git("add", ".")
        self.git("commit", "-qm", "add fonts")
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        # Modify one binary asset and delete the other: neither may crash the guard.
        kept.write_bytes(b'wOF2\x00\x03\xff\xfe\x80\x00')
        gone.unlink()
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("Font Label", result.stdout + result.stderr)
        # A text label removal in the same diff is still reported.
        self.panel.write_text("export const title = 'New Panel';\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(f'"{self.LABEL}"', result.stderr)
        self.assertIn(f"{self.DOC}:3", result.stderr)
        self.assertNotIn("Font Label", result.stderr)

    def test_removed_label_with_doc_updated_passes(self):
        self.panel.write_text("export const title = 'New Panel';\n")
        self.doc.write_text("# Overview\n\nThe New Panel lists things.\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_readded_label_passes(self):
        self.panel.write_text(f"export const heading = \"{self.LABEL}\";\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_allowlisted_label_passes_and_bad_entries_fail(self):
        self.panel.write_text("export const title = 'New Panel';\n")
        self.write_allowlist([{"label": self.LABEL, "doc": self.DOC,
                                "reason": "Historical note keeps the old name."}])
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.write_allowlist([{"label": self.LABEL, "doc": self.DOC, "reason": " "}])
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("needs a reason", result.stderr)
        self.write_allowlist([
            {"label": self.LABEL, "doc": self.DOC,
             "reason": "Historical note keeps the old name."},
            {"label": "Never Removed Label", "doc": self.DOC,
             "reason": "Kept for history."},
        ])
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("stale allowlist entry", result.stderr)
        self.doc.write_text("# Overview\n\nThe New Panel lists things.\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("stale allowlist entry", result.stderr)
        self.assertIn(self.LABEL, result.stderr)
        self.assertNotIn("Never Removed Label", result.stderr)

    def test_wildcard_allowlist_entry_keeps_a_label_in_every_doc(self):
        self.panel.write_text("export const title = 'New Panel';\n")
        self.write_allowlist([{"label": self.LABEL, "doc": "*",
                                "reason": "Ordinary phrase used across the docs."}])
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.doc.write_text("# Overview\n\nThe New Panel lists things.\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("stale allowlist entry", result.stderr)

    def test_earlier_allowlist_entry_survives_an_unrelated_removal(self):
        self.panel.write_text(
            'export const title = "New Panel";\n'
            'export const drawer = "Side Drawer Title";\n')
        self.doc.write_text(f"# Overview\n\nThe {self.LABEL} panel lists things.\n")
        self.write_allowlist([{"label": self.LABEL, "doc": self.DOC,
                                "reason": "Delivery A kept the historical name."}])
        self.git("add", ".")
        self.git("commit", "-qm", "delivery A merged")
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        self.panel.write_text('export const title = "New Panel";\n')
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("stale", result.stderr)
        self.assertNotIn(self.LABEL, result.stderr)

    def test_removed_lowercase_visible_label_still_named_in_doc_fails(self):
        # Lowercase copy such as `text: "hide unconfirmed successes"` is a
        # visible label, not a class list. The class list beside it must not
        # be reported.
        label = "hide unconfirmed successes"
        self.panel.write_text(
            f'el("button", {{ class: "action approve", text: "{label}" }});\n')
        self.doc.write_text(
            f"# Overview\n\nThe {label} control lists things.\n\nThe action approve class styles it.\n")
        self.git("add", ".")
        self.git("commit", "-qm", "lowercase label base")
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        self.panel.write_text("export const title = 'New Panel';\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(f'"{label}"', result.stderr)
        self.assertIn(self.PANEL, result.stderr)
        self.assertIn(f"{self.DOC}:3", result.stderr)
        self.assertNotIn("action approve", result.stderr)

    def test_cli_command_in_both_shipped_maintenance_copies_is_not_a_label(self):
        label = "orbit host"
        self.panel.write_text(f'export const title = "{label}";\n')
        self.git("add", ".")
        self.git("commit", "-qm", "dashboard label base")
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        self.panel.write_text("export const title = 'New Panel';\n")

        command_reference = "The owner must be registered with `orbit host add`.\n"
        maintenance_paths = (
            "crates/orbit-core/assets/skills/orbit-setup/references/maintenance-diagnose.md",
            "plugin/skills/orbit-setup/references/maintenance-diagnose.md",
        )
        for relative in maintenance_paths:
            path = self.root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(command_reference)

        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn(label, result.stderr)

    def test_code_command_prefix_is_ignored_but_exact_code_and_prose_still_count(self):
        label = "orbit host"
        self.panel.write_text(f'export const title = "{label}";\n')
        self.git("add", ".")
        self.git("commit", "-qm", "dashboard label base")
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        self.panel.write_text("export const title = 'New Panel';\n")
        self.doc.write_text(
            f"The exact UI label is `{label}`.\n"
            f"The CLI reference is `{label} add`.\n"
            "```sh\n"
            f"{label} add\n"
            "```\n"
            f"The {label} panel title is still visible prose.\n")

        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(f"{self.DOC}:1", result.stderr)
        self.assertIn(f"{self.DOC}:6", result.stderr)
        self.assertNotIn(f"{self.DOC}:2", result.stderr)
        self.assertNotIn(f"{self.DOC}:4", result.stderr)

    def test_ended_at_matches_only_at_word_boundaries(self):
        label = "ended at"
        self.panel.write_text(f'export const title = "{label}";\n')
        self.git("add", ".")
        self.git("commit", "-qm", "ended at label base")
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        cases = (
            # Triggering input: the label is only the suffix of a longer word.
            ("word-suffix false positive",
             "# Overview\n\nConsent is suspended at the recorded digest.\n", True),
            # Near variant on the other edge: the label's last word is only
            # the prefix of a longer word.
            ("word-prefix false positive",
             "# Overview\n\nThe run ended atomically, without a crash.\n", True),
            # Genuine reference adjacent to punctuation on both sides.
            ("punctuation-adjacent genuine reference",
             "# Overview\n\nThe tooltip said (ended at) noon.\n", False),
            # Unrelated control: neither the label nor its suffix word appears.
            ("unrelated control",
             "# Overview\n\nThe channel resumed at dawn.\n", True),
        )
        for name, text, passes in cases:
            with self.subTest(name=name):
                self.git("reset", "-q", "--hard", "HEAD")
                self.git("clean", "-qfd")
                self.panel.write_text("export const title = 'New Panel';\n")
                self.doc.write_text(text)
                result = self.run_check()
                if passes:
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertNotIn(label, result.stderr)
                else:
                    self.assertNotEqual(result.returncode, 0, result.stdout)
                    self.assertIn(f'"{label}"', result.stderr)
                    self.assertIn(self.PANEL, result.stderr)
                    self.assertIn(f"{self.DOC}:3", result.stderr)

    def remove_label_keeping(self, retained):
        """Remove the panel's label while other first-party files keep `retained`."""
        # Start from the last committed base even when a previous subtest
        # failed before its own reset: otherwise the uncommitted label
        # removal would be committed here and cascade into every later case.
        self.git("reset", "-q", "--hard", "HEAD")
        self.git("clean", "-qfd")
        dashboard = self.root / "crates/orbit-web/assets/dashboard"
        for path in sorted(dashboard.rglob("*")):
            if path.is_file() and path != self.panel:
                path.unlink()
        for name, text in retained.items():
            path = dashboard / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        self.git("add", ".")
        self.git("commit", "-qm", "fixture base with other dashboard files")
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        self.panel.write_text("export const title = 'New Panel';\n")
        return self.run_check()

    def test_label_still_rendered_elsewhere_is_not_a_removal(self):
        rendered = {
            "JS string": {"js/other.js": f'export const heading = "{self.LABEL}";\n'},
            "JS after a block comment": {
                "js/other.js": f'/* heading\n   copy */ export const heading = "{self.LABEL}";\n'},
            "HTML attribute": {"index.html": f'<button class="btn wide" aria-label="{self.LABEL}">+</button>\n'},
        }
        for case, retained in rendered.items():
            with self.subTest(case):
                result = self.remove_label_keeping(retained)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.git("reset", "-q", "--hard", "HEAD")

    def test_label_remaining_only_as_non_label_text_is_a_removal(self):
        # None of these is a label where the diff removes or adds it, so none
        # keeps a removed label alive either.
        not_rendered = {
            "JS line comment": {"js/other.js": f'// was "{self.LABEL}"\nexport const n = 1;\n'},
            "JS block comment": {
                "js/other.js": f'/*\n * formerly "{self.LABEL}"\n */\nexport const n = 1;\n'},
            "HTML comment": {"index.html": f'<!-- "{self.LABEL}" -->\n<main></main>\n'},
            "HTML multi-line comment": {
                "index.html": f'<!--\n  title="{self.LABEL}"\n-->\n<main></main>\n'},
            "HTML class list": {"index.html": f'<div class="{self.LABEL}"></div>\n'},
            "JS class list": {"js/other.js": f'node.className = "{self.LABEL}";\n'},
            "longer string": {"js/other.js": f'export const tip = "{self.LABEL} details";\n'},
            "JS and HTML together": {
                "js/other.js": f'// "{self.LABEL}"\nnode.className = "{self.LABEL}";\n',
                "index.html": f'<!-- "{self.LABEL}" -->\n<div class="{self.LABEL}"></div>\n'},
        }
        for case, retained in not_rendered.items():
            with self.subTest(case):
                result = self.remove_label_keeping(retained)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(f'"{self.LABEL}"', result.stderr)
                self.assertIn(f"{self.DOC}:3", result.stderr)
                self.git("reset", "-q", "--hard", "HEAD")
                self.git("clean", "-qfd")

    def test_regex_before_surviving_label_and_comments(self):
        for pattern in (r'/[/*]/', r'/[\/\*]/g', r'/["/*]/'):
            with self.subTest(pattern=pattern):
                result = self.remove_label_keeping({
                    "js/other.js": f'const pattern = {pattern};\n'
                                   f'export const heading = "{self.LABEL}";\n',
                })
                self.assertEqual(result.returncode, 0, result.stderr)
                self.git("reset", "-q", "--hard", "HEAD")

    def test_strings_are_read_from_the_syntax_tree(self):
        # Each source renders exactly the listed labels.
        label = self.LABEL
        after = f'node.textContent = "{label}"; /* "Commented Out Label" */\n'
        cases = {
            "regex after newline-terminated break":
                (f'while (on) {{ break\n/"Regex Body Label"/.test(value); }}\n{after}', {label}),
            "regex after newline-terminated labelled continue":
                (f'outer: while (on) {{ continue outer\n/"Regex Body Label"/.test(value); }}\n{after}',
                 {label}),
            "nested double quotes in a continued string":
                (f"log('note \\\n \"Nested Text Label\" end');\n{after}",
                 {label, 'note "Nested Text Label" end'}),
            "nested single quotes in a continued string":
                (f'log("note \\\n \'Nested Text Label\' end");\n{after}',
                 {label, "note 'Nested Text Label' end"}),
            "escaped characters": ("show('Can\\'t open the task');\n", {"Can't open the task"}),
            "string inside a substitution":
                (f'show(`${{count}} ${{open ? "{label}" : ""}} rows`);\n', {label}),
            "class lists": (
                'el({ class: on\n  ? "one two"\n  : `three four` });\n'
                'const rowClass = (on) => on ? "one two" : "three four";\n'
                'node.className += " one two"; node.classList.add("one two");\n', set()),
            "property names": ('use({ "lower case key": 1, "Shown Column Title": 2 });\n',
                               {"Shown Column Title"}),
            "classic script": (f'with (node) {{ title = "{label}"; }}\n', {label}),
        }
        for expression in ("a.do", "a?.if(b)", "a.\u2118in", "a\u30fbdo", "a\uff65do", "a\u0301do",
                           "a\u200cdo", "\\u{03b1}in", "x\u037ain", "x\u309bin", "x\u309cin",
                           "x\ufc5ein", "x\ufdfain", "x\ufe70in", "$do", "count++", "(a\n+ b)"):
            cases[f"division after {expression!a}"] = (f"{expression} / 2; {after}", {label})
        found = self.guard_module().source_labels(
            [(f"{name}.js", source) for name, (source, _) in cases.items()])
        for (name, (_, expected)), labels in zip(cases.items(), found, strict=True):
            with self.subTest(name):
                self.assertEqual(labels, expected)

    def test_unparseable_source_or_missing_node_fails(self):
        self.doc.write_text("# Overview\n")
        self.panel.write_text("export const title = ;\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(f"{self.PANEL}: cannot parse JavaScript", result.stderr)
        self.panel.write_text("export const title = 'New Panel';\n")
        self.assertEqual(self.run_check().returncode, 0)
        binaries = self.root / "bin"
        binaries.mkdir()
        (binaries / "git").symlink_to(shutil.which("git"))
        self.env["PATH"] = str(binaries)
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("node", result.stderr)

    def test_id_continue_division_keeps_documented_label_through_guard(self):
        # `in` after an ID_Continue-only code point is an identifier tail, so the
        # `/` that follows divides and the label stays rendered.
        for character in ("\u309b", "\u309c"):
            with self.subTest(code_point=f"U+{ord(character):04X}"):
                self.panel.write_text(
                    f"const x{character}in = 4;\n"
                    f'x{character}in / 2; node.textContent = "{self.LABEL}"; /* note */\n')
                result = self.run_check()
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertNotIn(self.LABEL, result.stderr)
                self.git("reset", "-q", "--hard", "HEAD")

    def test_regex_and_division_do_not_hide_actual_comments(self):
        for source in (
            f'const pattern = /[/*]/; /* "{self.LABEL}" */\n',
            f'const pattern = /[/*]/; // "{self.LABEL}"\n',
            f'const ratio = total / count; /* "{self.LABEL}" */\n',
        ):
            with self.subTest(source=source):
                result = self.remove_label_keeping({"js/other.js": source})
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(f'"{self.LABEL}"', result.stderr)
                self.git("reset", "-q", "--hard", "HEAD")

    def test_regex_in_unbraced_control_body_keeps_visible_label(self):
        for body in (
            "if (ready) /[/*]/.test(input) && showWarning();",
            "if(ready) /[/*]/.test(input) && showWarning();",
            "while (ready) /[/*]/.test(input) && showWarning();",
            "if (ready) hide(); else /[/*]/.test(input) && showWarning();",
            "do /[/*]/.test(input); while (ready);",
            "if (ready) {hide()}else /[/*]/.test(input) && showWarning();",
        ):
            with self.subTest(body=body):
                result = self.remove_label_keeping({
                    "js/other.js": f'{body}\n'
                                   f'node.textContent = "{self.LABEL}";\n',
                })
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.git("reset", "-q", "--hard", "HEAD")

    def test_regex_after_multiline_control_header_keeps_visible_label(self):
        for header in (
            "if (ready\n    && pending) /[/*]/.test(input);",
            "if (ready\n    && pending\n    && open) /[/*]/.test(input);",
            "while (ready\n    && pending) /[/*]/.test(input) && showWarning();",
            "for (const item of items\n    .filter(keep)) /[/*]/.test(item);",
        ):
            with self.subTest(header=header):
                result = self.remove_label_keeping({
                    "js/other.js": f'{header}\n'
                                   f'node.textContent = "{self.LABEL}";\n',
                })
                self.git("reset", "-q", "--hard", "HEAD")
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_regex_after_control_header_survives_truncated_earlier_expression(self):
        # The bounded previous-code buffer can start inside an earlier
        # parenthesized expression, leaving a `)` with no opener.
        source = ("consume(\n" + "a" * 2100 + "\n);\n"
                  "if (ready) /[/*]/.test(input);\n"
                  f'node.textContent = "{self.LABEL}";\n')
        result = self.remove_label_keeping({"js/other.js": source})
        self.git("reset", "-q", "--hard", "HEAD")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_division_after_clipped_quoted_context_keeps_visible_label(self):
        source = (
            "const description = '" + "a" * 2100 + ") if (';\n"
            + r'''const ratio = ("'\"".length
) / count; node.textContent = "Old Panel Title"; const share = total / 2;'''
            + "\n"
        )
        result = self.remove_label_keeping({"js/retained.js": source})
        self.git("reset", "-q", "--hard", "HEAD")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_regex_after_clipped_continued_string_keeps_visible_label(self):
        # A line continuation keeps the string open, so a leading `//` on the
        # next line is string content, not a comment that drops the closing quote.
        for continuation in ("'", '"'):
            with self.subTest(quote=continuation):
                source = (
                    f"const note = {continuation}continued\\\n"
                    f"// text{continuation};\n"
                    "const filler = 1" + " " * 2100 + ";\n"
                    "if (ready) /[/*]/.test(input);\n"
                    f'node.textContent = "{self.LABEL}";\n'
                )
                result = self.remove_label_keeping({"js/retained.js": source})
                self.git("reset", "-q", "--hard", "HEAD")
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def nested_quote_diagnostic(self, outer, inner, nested):
        return f"console.debug({outer}diagnostic: \\\n/* {inner}{nested}{inner} */{outer});\n"

    def test_nested_quotes_in_continued_string_are_not_a_surviving_label(self):
        # The text after a line continuation is string content, so quotes nested
        # in it neither render the label elsewhere nor hide the stale doc.
        for outer, inner in (("'", '"'), ('"', "'")):
            with self.subTest(outer=outer):
                result = self.remove_label_keeping({
                    "js/diagnostic.js": self.nested_quote_diagnostic(outer, inner, self.LABEL),
                })
                self.git("reset", "-q", "--hard", "HEAD")
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(f'"{self.LABEL}"', result.stderr)
                self.assertIn(f"{self.DOC}:3", result.stderr)

    def test_editing_continued_string_with_nested_quotes_is_not_a_removal(self):
        diagnostic = "js/diagnostic.js"
        for outer, inner in (("'", '"'), ('"', "'")):
            with self.subTest(outer=outer):
                path = self.root / self.PANEL.rsplit("/", 2)[0] / diagnostic
                path.write_text(self.nested_quote_diagnostic(outer, inner, self.LABEL))
                self.panel.write_text("export const title = 'New Panel';\n")
                self.doc.write_text("# Overview\n\nThe New Panel lists things.\n")
                self.git("add", ".")
                self.git("commit", "-qm", "diagnostic base")
                self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
                path.write_text(self.nested_quote_diagnostic(outer, inner, "unrelated text"))
                self.doc.write_text(f"# Overview\n\nThe {self.LABEL} panel lists things.\n")
                result = self.run_check()
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.git("reset", "-q", "--hard", "HEAD")

    def test_division_across_lines_before_block_comment_does_not_keep_label(self):
        for source in (
            f'const ratio = (ready\n    && pending) / 2; /* "{self.LABEL}" */\n',
            f'const ratio = (ready\n    && pending) / count /* "{self.LABEL}" */;\n',
            f'if (ready) total = (a\n    + b) / 2; /* "{self.LABEL}" */\n',
        ):
            with self.subTest(source=source):
                result = self.remove_label_keeping({"js/other.js": source})
                self.git("reset", "-q", "--hard", "HEAD")
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(f'"{self.LABEL}"', result.stderr)

    def test_division_after_keyword_named_member_or_identifier_keeps_block_comment(self):
        for expression in (
            "controls.if(total) / count",
            "controls?.while(total) / count",
            "controls.else / count",
            "controls.do / count",
            "controls . in / count",
            "℘in / count",
            "a・do / count",
            "a\uff65do / count",
            "\\u{03b1}in / count",
            "$do / count",
            "αdo / count",
            "a\u0301do / count",
            "a\u200cdo / count",
        ):
            with self.subTest(expression=expression):
                result = self.remove_label_keeping({
                    "js/other.js": f'const ratio = {expression}; /* "{self.LABEL}" */\n',
                })
                try:
                    self.assertNotEqual(result.returncode, 0, result.stdout)
                    self.assertIn(f'"{self.LABEL}"', result.stderr)
                finally:
                    self.git("reset", "-q", "--hard", "HEAD")

    def test_division_after_parenthesized_expression_still_reports_comment(self):
        for source in (
            f'const ratio = (total) / count; /* "{self.LABEL}" */\n',
            f'const ratio = foo(total) / count; /* "{self.LABEL}" */\n',
        ):
            with self.subTest(source=source):
                result = self.remove_label_keeping({"js/other.js": source})
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(f'"{self.LABEL}"', result.stderr)
                self.git("reset", "-q", "--hard", "HEAD")

    def test_postfix_increment_division_keeps_visible_label(self):
        source = (
            f'const rate = count++ / 2; node.textContent = "{self.LABEL}"; '
            f'const share = total / 2;\n'
        )
        result = self.remove_label_keeping({"js/other.js": source})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.git("reset", "-q", "--hard", "HEAD")

    def test_postfix_increment_and_split_division_do_not_hide_block_comment(self):
        for source in (
            f'const rate = count++ / 2; /* "{self.LABEL}" */\n',
            'const rate = count\n'
            f'/ 2; /* "{self.LABEL}" */\n',
        ):
            with self.subTest(source=source):
                result = self.remove_label_keeping({"js/other.js": source})
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(f'"{self.LABEL}"', result.stderr)
                self.git("reset", "-q", "--hard", "HEAD")

    def test_regex_after_break_or_continue_is_not_a_label(self):
        for source in (
            'while (true) {\n'
            ' break\n'
            f' /"{self.LABEL}"/.test(value);\n'
            '}\n',
            'while (true) {\n'
            ' continue\n'
            f' /"{self.LABEL}"/.test(value);\n'
            '}\n',
            'outer: while (true) {\n'
            ' break outer\n'
            f' /"{self.LABEL}"/.test(value);\n'
            '}\n',
        ):
            with self.subTest(source=source):
                result = self.remove_label_keeping({"js/other.js": source})
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(f'"{self.LABEL}"', result.stderr)
                self.git("reset", "-q", "--hard", "HEAD")
                self.git("clean", "-qfd")

    def test_removed_dashboard_comments_do_not_supply_labels(self):
        comment_labels = (
            ("js-comments.js", '// `JavaScript comment label`\n'),
            ("css-comments.css", '/* "CSS comment label" */\n'),
            ("html-comments.html", '<!-- "HTML comment label" -->\n'),
        )
        for name, content in comment_labels:
            path = self.root / self.PANEL.replace("panel.js", name)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content)
        self.doc.write_text(
            "JavaScript comment label, CSS comment label, and HTML comment label.\n")
        self.git("add", ".")
        self.git("commit", "-qm", "comment-only dashboard labels base")
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()

        self.panel.write_text("export const title = 'New Panel';\n")
        for name, _ in comment_labels:
            path = self.root / self.PANEL.replace("panel.js", name)
            path.write_text("")

        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_removed_dashboard_label_in_html_class_attribute_is_not_a_mention(self):
        label = "fleet-phase visually-hidden"
        self.panel.write_text(f'export const title = "{label}";\n')
        self.git("add", ".")
        self.git("commit", "-qm", "class-list label base")
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        self.panel.write_text("export const title = 'New Panel';\n")
        self.doc.write_text(f'<span class="{label}">idle</span>\n')

        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def branch_behind_a_base_that_adds(self, label):
        """Cut `pr` where a doc already names `label`, then move main on with
        the dashboard `label` it describes, and leave `pr` checked out with main's tip
        as the CI base: a pull request whose head predates that base commit."""
        self.doc.write_text(
            f"# Overview\n\nThe {self.LABEL} panel lists things.\n\n"
            f"The {label} panel is described here.\n")
        self.git("add", ".")
        self.git("commit", "-qm", "doc names base label")
        self.git("checkout", "-qb", "pr")
        self.git("checkout", "-q", "main")
        self.panel.write_text(
            f'export const title = "{self.LABEL}";\n'
            f'export const extra = "{label}";\n')
        self.git("add", ".")
        self.git("commit", "-qm", "base adds dashboard label")
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()
        self.git("checkout", "-q", "pr")

    def test_label_the_base_added_after_the_branch_point_passes(self):
        label = "Base Added Panel"
        self.branch_behind_a_base_that_adds(label)
        unrelated = self.root / "crates/orbit-web/assets/dashboard/js/unrelated.js"
        unrelated.write_text('export const extra = "Unrelated Panel Label";\n')
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_label_a_stale_head_removes_still_fails(self):
        label = "Base Added Panel"
        self.branch_behind_a_base_that_adds(label)
        self.panel.write_text("export const title = 'New Panel';\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(f'"{self.LABEL}"', result.stderr)
        self.assertIn(f"{self.DOC}:3", result.stderr)
        self.assertNotIn(label, result.stderr)


class RemovedCodeIdentifierTests(unittest.TestCase):
    """Drive scripts/docs/check-removed-code-identifiers.py in a miniature repo."""

    CONST = "LOCAL_ROUTE_JOB"
    SOURCE = "crates/demo-core/src/contracts.rs"
    REEXPORT = "crates/demo-policy/src/lib.rs"
    CSS = "crates/demo-web/assets/dashboard/css/base.css"
    DOC = "docs/design/orbit-core/1_overview.md"

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="removed-identifiers-", dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        scripts = self.root / "scripts"
        make_script_groups(scripts)
        shutil.copy2(SCRIPTS_ROOT / "docs/check-removed-code-identifiers.py", scripts / "docs")
        shutil.copy2(SCRIPTS_ROOT / "docs/removal_diff_base.py", scripts / "docs")
        (scripts / "docs/removed-code-identifiers-allowlist.json").write_text("[]\n")
        self.write(self.SOURCE, f'pub(crate) const {self.CONST}: &str = "task_local_pipeline";\n')
        self.write(self.REEXPORT, "pub use demo_common::fs::resolve_symlinks;\n")
        self.write(self.CSS, ".ws-badge { color: red; }\n")
        self.write(self.DOC, f"# Overview\n\nThe `{self.CONST}` job name is owned by contracts.\n")
        self.env = dict(os.environ, GIT_CEILING_DIRECTORIES=str(self.root.parent))
        for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "CI_TEST_BASE"):
            self.env.pop(key, None)
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "Guard fixture")
        self.git("config", "user.email", "guard@example.invalid")
        self.commit_base()

    def write(self, name, text):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def git(self, *arguments):
        result = subprocess.run(["git", "-C", str(self.root), *arguments],
                                env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result

    def commit_base(self):
        self.git("add", ".")
        self.git("commit", "-qm", "fixture base")
        self.env["CI_TEST_BASE"] = self.git("rev-parse", "HEAD").stdout.strip()

    def run_check(self):
        return subprocess.run(
            [sys.executable, str(self.root / "scripts/docs/check-removed-code-identifiers.py")],
            env=self.env, text=True, capture_output=True)

    def write_allowlist(self, entries):
        (self.root / "scripts/docs/removed-code-identifiers-allowlist.json").write_text(
            json.dumps(entries))

    def test_unreadable_source_document_and_base_blob_fail(self):
        self.write(self.SOURCE, "// removed\n")
        script = self.root / "scripts/docs/check-removed-code-identifiers.py"
        code = '''import pathlib, runpy, sys
original = pathlib.Path.read_text
def read(self, *args, **kwargs):
    if str(self) == sys.argv[2]:
        raise OSError(13, "fixture read failure", str(self))
    return original(self, *args, **kwargs)
pathlib.Path.read_text = read
sys.path.insert(0, str(pathlib.Path(sys.argv[1]).parent))
runpy.run_path(sys.argv[1], run_name="__main__")
'''
        for target in (self.root / self.SOURCE, self.root / self.DOC):
            result = subprocess.run([sys.executable, "-c", code, str(script), str(target)],
                                    env=self.env, text=True, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(str(target), result.stderr)
        bindir = self.root / "bin"
        bindir.mkdir()
        real_git = shutil.which("git")
        shim = bindir / "git"
        shim.write_text(f'#!/bin/sh\ncase "$*" in *" show "*) echo blob-failure >&2; exit 2;; esac\nexec "{real_git}" "$@"\n')
        shim.chmod(0o755)
        env = dict(self.env, PATH=str(bindir) + os.pathsep + self.env["PATH"])
        result = subprocess.run([sys.executable, str(script)], env=env, text=True, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(self.SOURCE, result.stderr)
        self.assertIn("blob-failure", result.stderr)

    def test_removed_const_still_named_in_doc_fails(self):
        self.write(self.SOURCE, "// constant moved out of this module\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(f'"{self.CONST}"', result.stderr)
        self.assertIn(self.SOURCE, result.stderr)
        self.assertIn(f"{self.DOC}:3", result.stderr)

    def branch_behind_a_base_that_adds(self, name):
        """Cut `pr` where a doc already names `name`, then move main on with
        the `fn name` it describes, and leave `pr` checked out with main's tip
        as the CI base: a pull request whose head predates that base commit."""
        self.write("docs/design/audit/2_design.md", f"Every write goes through `{name}`.\n")
        self.commit_base()
        self.git("checkout", "-qb", "pr")
        self.git("checkout", "-q", "main")
        self.write("crates/demo-core/src/audit.rs", f"pub fn {name}() {{}}\n")
        self.commit_base()
        self.git("checkout", "-q", "pr")

    def test_identifier_the_base_added_after_the_branch_point_passes(self):
        self.branch_behind_a_base_that_adds("audit_event")
        self.write("crates/demo-core/src/unrelated.rs", "pub fn unrelated() {}\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_identifier_a_stale_head_removes_still_fails(self):
        self.branch_behind_a_base_that_adds("audit_event")
        self.write(self.SOURCE, "// constant moved out of this module\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(f'"{self.CONST}"', result.stderr)
        self.assertIn(f"{self.DOC}:3", result.stderr)
        self.assertNotIn("audit_event", result.stderr)

    def test_shallow_checkout_without_common_ancestor_reports_insufficient_history(self):
        # The base tip adds audit_event after the head's branch point. A clone that
        # keeps only the two tips cannot reach their merge-base, so the guard must
        # stop with an insufficient-history report instead of reading the base's
        # addition as a removal from the tip.
        self.branch_behind_a_base_that_adds("audit_event")
        clone_parent = tempfile.TemporaryDirectory(
            prefix="removed-identifiers-shallow-", dir=self.root.parent)
        self.addCleanup(clone_parent.cleanup)
        clone = Path(clone_parent.name) / "clone"
        clone_result = subprocess.run(
            ["git", "clone", "-q", "--depth", "1", "--branch", "pr",
             f"file://{self.root}", str(clone)],
            env=self.env, capture_output=True, text=True)
        self.assertEqual(clone_result.returncode, 0, clone_result.stderr)
        fetch_result = subprocess.run(
            ["git", "-C", str(clone), "fetch", "-q", "--depth", "1",
             f"file://{self.root}", "main"],
            env=self.env, capture_output=True, text=True)
        self.assertEqual(fetch_result.returncode, 0, fetch_result.stderr)
        base_tip = subprocess.run(
            ["git", "-C", str(clone), "rev-parse", "FETCH_HEAD"],
            env=self.env, capture_output=True, text=True).stdout.strip()
        # The fixture must really lack a merge-base, or it proves nothing.
        fork = subprocess.run(
            ["git", "-C", str(clone), "merge-base", base_tip, "HEAD"],
            env=self.env, capture_output=True, text=True)
        self.assertNotEqual(fork.returncode, 0, fork.stdout)
        result = subprocess.run(
            [sys.executable, str(clone / "scripts/docs/check-removed-code-identifiers.py")],
            env=dict(self.env, CI_TEST_BASE=base_tip), text=True, capture_output=True)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("insufficient history", result.stderr)
        self.assertNotIn("audit_event", result.stderr)
        subprocess.run(["git", "-C", str(clone), "update-ref",
                        "refs/heads/agent-main", base_tip], env=self.env, check=True)
        env = dict(self.env)
        env.pop("CI_TEST_BASE", None)
        fallback = subprocess.run(
            [sys.executable, str(clone / "scripts/docs/check-removed-code-identifiers.py")],
            env=env, text=True, capture_output=True)
        self.assertNotEqual(fallback.returncode, 0, fallback.stdout)
        self.assertIn("insufficient history", fallback.stderr)
        self.assertNotIn("cannot resolve agent-main", fallback.stderr)

    def test_removed_const_named_through_a_path_prefix_fails(self):
        self.write(self.SOURCE, "// constant moved out of this module\n")
        self.write(self.DOC, f"# Overview\n\nThe `orbit_core::{self.CONST}` job name.\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(f"{self.DOC}:3", result.stderr)

    def test_removed_const_with_doc_updated_passes(self):
        self.write(self.SOURCE, "// constant moved out of this module\n")
        self.write(self.DOC, "# Overview\n\nThe contracts module owns the job name.\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_removed_identifier_readded_by_the_diff_passes(self):
        self.write(self.SOURCE, "// constant moved\n")
        self.write("crates/demo-core/src/jobs.rs",
                   f'pub(crate) const {self.CONST}: &str = "task_local_pipeline";\n')
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_removed_identifier_still_defined_in_tree_passes(self):
        self.write("crates/demo-core/src/other.rs",
                   f'pub const {self.CONST}: &str = "task_local_pipeline";\n')
        self.commit_base()
        self.write(self.SOURCE, "// constant moved\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_removed_reexport_path_named_in_doc_fails(self):
        self.write("docs/design/policy-sandbox/2_design.md",
                   "Callers use `demo_policy::resolve_symlinks` for paths.\n")
        self.commit_base()
        self.write(self.REEXPORT, "pub fn check() {}\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("demo_policy::resolve_symlinks", result.stderr)
        self.assertIn("docs/design/policy-sandbox/2_design.md:1", result.stderr)

    def test_doc_attribute_reexport_spelling_does_not_hide_removed_path(self):
        self.write(self.REEXPORT,
                   'mod exports { pub struct Removed; }\n'
                   '#[doc = "Use pub use path as Example"]\n'
                   'pub use exports::Removed;\n')
        self.write("docs/demo.md", "Use `demo_policy::Removed`.\n")
        self.commit_base()
        self.write(self.REEXPORT,
                   'mod exports { pub struct Removed; }\n'
                   '#[doc = "Use pub use path as Example"]\n'
                   'pub struct Replacement;\n')
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('"demo_policy::Removed"', result.stderr)
        self.assertIn("docs/demo.md:1", result.stderr)

    def test_quoted_reexport_spelling_alone_does_not_create_a_path(self):
        self.write(self.REEXPORT,
                   '#[doc = "Use pub use exports::Removed;"]\n'
                   'pub struct Retained;\n')
        self.write("docs/demo.md", "Use `demo_policy::Removed`.\n")
        self.commit_base()
        self.write(self.REEXPORT, "pub struct Retained;\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    GROUP_BASE = "pub use exports::{\n    KEPT,\n    REMOVED,\n    OTHER,\n};\n"

    def test_commented_group_member_removed_and_retained(self):
        self.write(self.REEXPORT,
                   "pub use exports::{\n    KEPT,\n    // Old spelling; {,}\n"
                   "    /* note /* nested */ comment */ REMOVED,\n};\n")
        self.write("docs/demo.md", "Use `demo_policy::REMOVED`.\n")
        self.commit_base()
        self.write(self.REEXPORT, "pub use exports::{\n    KEPT,\n};\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('"demo_policy::REMOVED"', result.stderr)
        self.assertIn("docs/demo.md:1", result.stderr)
        # Removing only the comment must not make a retained name look removed.
        self.write(self.REEXPORT, "pub use exports::{\n    KEPT,\n    REMOVED,\n};\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.commit_base()
        self.write(self.REEXPORT,
                   "pub use exports::{\n    KEPT,\n    // New comment\n    REMOVED,\n};\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_separator_trivia_on_deleted_group_member_reports_exact_identifier(self):
        self.write("docs/demo.md", "Use `demo_policy::Removed` and `demo_policy::Kept`.\n")
        for member in (
            "nested::/* note */Removed,",
            "nested:: Removed,",
            "nested :: /* note */ Removed,",
        ):
            with self.subTest(member=member):
                self.write(self.REEXPORT,
                           f"pub use exports::{{\n    {member}\n    nested::Kept,\n}};\n")
                self.commit_base()
                self.write(self.REEXPORT, "pub use exports::{\n    nested::Kept,\n};\n")
                result = self.run_check()
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn('"demo_policy::Removed"', result.stderr)
                self.assertIn("docs/demo.md:1", result.stderr)
                self.assertNotIn("demo_policy::Kept", result.stderr)
        # Trivia around the group opening `:: {` also extracts clean names.
        self.write(self.REEXPORT,
                   "pub use exports :: /* note */ {\n    nested::Removed,\n    nested::Kept,\n};\n")
        self.commit_base()
        self.write(self.REEXPORT, "pub use exports :: /* note */ {\n    nested::Kept,\n};\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('"demo_policy::Removed"', result.stderr)
        self.assertIn("docs/demo.md:1", result.stderr)
        self.assertNotIn("demo_policy::Kept", result.stderr)

    def test_separator_trivia_changes_on_retained_group_member_pass(self):
        self.write("docs/demo.md",
                   "Use `demo_policy::Removed`, `demo_policy::Kept`, and `demo_policy::nested`.\n")
        spaced = ("pub use exports :: /* head */ {\n"
                  "    nested::/* note */Removed,\n"
                  "    nested:: Kept,\n"
                  "    nested :: /* sub */ { /* inner */ self },\n};\n")
        compact = ("pub use exports::{\n"
                   "    nested::Removed,\n"
                   "    nested::Kept,\n"
                   "    nested::{ self },\n};\n")
        self.write(self.REEXPORT, spaced)
        self.commit_base()
        self.write(self.REEXPORT, compact)
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.commit_base()
        self.write(self.REEXPORT, spaced)
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_removed_member_of_multiline_group_named_in_doc_fails(self):
        self.write(self.REEXPORT, self.GROUP_BASE)
        self.write("docs/demo.md", "Use `demo_policy::REMOVED` or `demo_policy::KEPT`.\n")
        self.commit_base()
        self.write(self.REEXPORT, "pub use exports::{\n    KEPT,\n    OTHER,\n};\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('"demo_policy::REMOVED"', result.stderr)
        self.assertIn("docs/demo.md:1", result.stderr)
        self.assertNotIn("demo_policy::KEPT", result.stderr)
        self.assertNotIn("demo_policy::OTHER", result.stderr)

    def test_retained_or_readded_group_member_passes(self):
        self.write(self.REEXPORT, self.GROUP_BASE)
        self.write("docs/demo.md", "Use `demo_policy::REMOVED` or `demo_policy::KEPT`.\n")
        self.commit_base()
        # Removing a neighbour leaves the retained members, still named, passing.
        self.write(self.REEXPORT, "pub use exports::{\n    KEPT,\n    REMOVED,\n};\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)
        # Moving the member to a single-line re-export in the same file re-adds its path.
        self.write(self.REEXPORT,
                   "pub use exports::{\n    KEPT,\n    OTHER,\n};\npub use more::REMOVED;\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    # A block comment can hold a `pub use` spelling that is not code. The
    # isolated hunk that adds that spelling must not stand in for the re-export.
    COMMENTED_REEXPORT_BASE = "pub use exports::Removed;\n/*\nnote\n*/\n"
    COMMENTED_REEXPORT_SPELLING = "/*\nnote\npub /* note */ use exports::Removed;\n*/\n"

    def test_reexport_removed_while_its_spelling_sits_in_a_block_comment_fails(self):
        self.write(self.REEXPORT, self.COMMENTED_REEXPORT_BASE)
        self.write("docs/demo.md", "Use `demo_policy::Removed` for the policy.\n")
        self.commit_base()
        self.write(self.REEXPORT, self.COMMENTED_REEXPORT_SPELLING)
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('"demo_policy::Removed"', result.stderr)
        self.assertIn(self.REEXPORT, result.stderr)
        self.assertIn("docs/demo.md:1", result.stderr)

    def test_reexport_readded_as_code_beside_a_commented_spelling_passes(self):
        self.write(self.REEXPORT, self.COMMENTED_REEXPORT_BASE)
        self.write("docs/demo.md", "Use `demo_policy::Removed` for the policy.\n")
        self.commit_base()
        self.write(self.REEXPORT,
                   self.COMMENTED_REEXPORT_SPELLING + "pub use exports::Removed;\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_deleting_a_commented_out_reexport_is_not_a_removal(self):
        self.write(self.REEXPORT, "pub use exports::Kept;\n/*\npub use exports::Gone;\n*/\n")
        self.write("docs/demo.md", "Use `demo_policy::Gone` for the policy.\n")
        self.commit_base()
        self.write(self.REEXPORT, "pub use exports::Kept;\n/*\n*/\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    # A Rust item spelled only inside a block comment defines nothing. Items are
    # judged from whole files, so moving a live item into a comment removes it,
    # and deleting a spelling that was already commented out removes nothing.
    COMMENTED_ITEM_BASE = "pub fn removed_fn() {}\n/*\nnote\n*/\n"

    def test_live_item_moved_into_block_comment_is_removed(self):
        self.write(self.REEXPORT, self.COMMENTED_ITEM_BASE)
        self.write("docs/demo.md", "Call `removed_fn` for the policy.\n")
        self.commit_base()
        self.write(self.REEXPORT, "/*\nnote\npub fn removed_fn() {}\n*/\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('"removed_fn"', result.stderr)
        self.assertIn(self.REEXPORT, result.stderr)
        self.assertIn("docs/demo.md:1", result.stderr)

    def test_deleting_item_spelling_only_in_block_comment_is_not_a_removal(self):
        self.write(self.REEXPORT, "/*\npub fn removed_fn() {}\n*/\n")
        self.write("docs/demo.md", "Call `removed_fn` for the policy.\n")
        self.commit_base()
        self.write(self.REEXPORT, "/*\n*/\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_retained_or_restored_live_item_still_suppresses_removal(self):
        self.write(self.REEXPORT, self.COMMENTED_ITEM_BASE)
        self.write("docs/demo.md", "Call `removed_fn` for the policy.\n")
        self.commit_base()
        # The live item stays defined beside a new commented spelling.
        self.write(self.REEXPORT,
                   "pub fn removed_fn() {}\n/*\nnote\npub fn removed_fn() {}\n*/\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)
        # The live item moves into a comment while another file defines it live.
        self.write(self.REEXPORT, "/*\npub fn removed_fn() {}\n*/\n")
        self.write("crates/demo-policy/src/policy.rs", "pub fn removed_fn() {}\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    # Escaped character literals: `'\u{2f}'` must close as one literal, or the
    # next apostrophes pair up, `"` opens a string and the `/*` below runs to EOF.
    ESCAPED_CHAR_LITERALS = ("macro_rules! consume { ($($token:tt)*) => {} }\n"
                             "consume!('\\u{2f}' '\"');\n"
                             "const MARKER: &str = \"/*\";\n")

    def test_escaped_char_literals_beside_retained_reexport_pass(self):
        self.write(self.REEXPORT, "pub use exports::Kept;\n")
        self.write("docs/demo.md", "Use `demo_policy::Kept` for the policy.\n")
        self.commit_base()
        self.write(self.REEXPORT, self.ESCAPED_CHAR_LITERALS + "pub use exports::Kept;\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_real_removal_beside_escaped_char_literals_is_detected(self):
        self.write(self.REEXPORT,
                   self.ESCAPED_CHAR_LITERALS + "pub use exports::Kept;\n"
                   "pub use exports::Removed;\n/*\npub use exports::Gone;\n*/\n")
        self.write("docs/demo.md", "Use `demo_policy::Removed` or `demo_policy::Gone` here.\n")
        self.commit_base()
        self.write(self.REEXPORT, self.ESCAPED_CHAR_LITERALS + "pub use exports::Kept;\n/*\n*/\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('"demo_policy::Removed"', result.stderr)
        self.assertIn("docs/demo.md:1", result.stderr)
        self.assertNotIn("demo_policy::Gone", result.stderr)
        self.assertNotIn("demo_policy::Kept", result.stderr)

    def test_removed_css_class_named_in_doc_fails(self):
        self.write("docs/design/user-interface/1_overview.md",
                   "Each row's pill (`.ws-badge`) takes its workspace colour.\n")
        self.commit_base()
        self.write(self.CSS, "/* pill removed */\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('".ws-badge"', result.stderr)
        self.assertIn("docs/design/user-interface/1_overview.md:1", result.stderr)

    def test_removed_class_from_compound_selector_named_in_doc_fails(self):
        self.write(self.CSS, ".active.retired { color: red; }\n")
        self.write("docs/design/user-interface/1_overview.md",
                   "The `.retired` pill dims the row.\n")
        self.commit_base()
        self.write(self.CSS, ".active { color: red; }\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('".retired"', result.stderr)
        self.assertIn("docs/design/user-interface/1_overview.md:1", result.stderr)

    def test_removed_element_compound_class_named_in_doc_fails(self):
        self.write(self.CSS, "a.retired { color: red; }\n")
        self.write("docs/design/user-interface/1_overview.md",
                   "The `.retired` link dims the row.\n")
        self.commit_base()
        self.write(self.CSS, ".ws-badge { color: red; }\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('".retired"', result.stderr)
        self.assertIn("docs/design/user-interface/1_overview.md:1", result.stderr)

    def test_removed_standalone_class_still_in_compound_selector_passes(self):
        self.write(self.CSS, ".retired { color: red; }\n.active.retired { opacity: 1; }\n")
        self.write("docs/design/user-interface/1_overview.md",
                   "The `.retired` pill dims the row.\n")
        self.commit_base()
        self.write(self.CSS, ".active.retired { opacity: 1; }\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_removed_standalone_class_still_in_element_qualified_selector_passes(self):
        self.write(self.CSS, ".retired { color: red; }\na.retired:hover > span { opacity: 1; }\n")
        self.write("docs/design/user-interface/1_overview.md",
                   "The `.retired` pill dims the row.\n")
        self.commit_base()
        self.write(self.CSS, "@media (min-width: 40.5em) {\n  a.retired:hover > span { opacity: 1; }\n}\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    # Class-shaped text in a declaration value, a URL, a string or an
    # attribute selector's string.
    CSS_WITHOUT_RETIRED_CLASS = (
        '@import url(theme.retired);\n'
        '.ws-badge { background: url(img/sprite.retired) 0 0; animation: fade.retired 1s;\n'
        '  content: ".retired {"; }\n'
        "a[href$='.retired'] { color: red; }\n")

    def test_class_surviving_only_in_values_urls_and_strings_is_removed(self):
        self.write(self.CSS, ".retired { color: red; }\n")
        self.write("docs/design/user-interface/1_overview.md",
                   "The `.retired` pill dims the row.\n")
        self.commit_base()
        self.write(self.CSS, self.CSS_WITHOUT_RETIRED_CLASS)
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('".retired"', result.stderr)
        self.assertIn("docs/design/user-interface/1_overview.md:1", result.stderr)

    def test_removed_values_urls_and_strings_are_not_removed_classes(self):
        self.write(self.CSS, self.CSS_WITHOUT_RETIRED_CLASS)
        self.write("docs/design/user-interface/1_overview.md",
                   "Files ending `.retired` are sprites.\n")
        self.commit_base()
        self.write(self.CSS, ".ws-badge { color: red; }\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    # An attribute selector's quoted value names no class, in the same
    # stylesheet or another one, so it never keeps a removed class alive.
    QUOTED_SURVIVOR = 'a[data-file="asset.retired"] { opacity: 1; }\n'

    def test_removed_class_surviving_only_in_quoted_value_is_removed(self):
        self.write(self.CSS, ".retired { color: red; }\n" + self.QUOTED_SURVIVOR)
        self.write("docs/design/user-interface/1_overview.md",
                   "The `.retired` pill dims the row.\n")
        self.commit_base()
        self.write(self.CSS, self.QUOTED_SURVIVOR)
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('".retired"', result.stderr)
        self.assertIn("docs/design/user-interface/1_overview.md:1", result.stderr)

    def test_removed_class_surviving_only_in_quoted_value_of_another_sheet_is_removed(self):
        other = "crates/demo-web/assets/dashboard/css/detail.css"
        self.write(self.CSS, ".retired { color: red; }\n")
        self.write(other, ".ws-badge { color: red; }\n")
        self.write("docs/design/user-interface/1_overview.md",
                   "The `.retired` pill dims the row.\n")
        self.commit_base()
        self.write(self.CSS, ".ws-badge { color: red; }\n")
        self.write(other, ".ws-badge { color: red; }\n" + self.QUOTED_SURVIVOR)
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('".retired"', result.stderr)
        self.assertIn("docs/design/user-interface/1_overview.md:1", result.stderr)

    def test_classes_after_element_or_compound_still_count_beside_quoted_value(self):
        self.write(self.CSS, "a.retired { color: red; }\n.active.pill { opacity: 1; }\n"
                   + self.QUOTED_SURVIVOR)
        self.write("docs/design/user-interface/1_overview.md",
                   "The `.retired` link and `.pill` chip dim the row.\n")
        self.commit_base()
        self.write(self.CSS, self.QUOTED_SURVIVOR)
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('".retired"', result.stderr)
        self.assertIn('".pill"', result.stderr)
        self.assertIn("docs/design/user-interface/1_overview.md:1", result.stderr)

    def test_removed_class_mention_in_css_comment_passes(self):
        self.write(self.CSS, "/* .retired pill is gone */\n.ws-badge { color: red; }\n")
        self.write("docs/design/user-interface/1_overview.md",
                   "The `.retired` pill dims the row.\n")
        self.commit_base()
        self.write(self.CSS, ".ws-badge { color: red; }\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_allowlisted_keep_with_reason_passes_and_bad_entries_fail(self):
        self.write(self.SOURCE, "// constant moved\n")
        self.write_allowlist([{"identifier": self.CONST, "doc": self.DOC,
                               "reason": "Historical note keeps the old name."}])
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.write_allowlist([{"identifier": self.CONST, "doc": self.DOC, "reason": " "}])
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("needs a reason", result.stderr)
        self.write_allowlist([
            {"identifier": self.CONST, "doc": self.DOC,
             "reason": "Historical note keeps the old name."},
            {"identifier": "NeverRemovedName", "doc": self.DOC, "reason": "Kept for history."},
        ])
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("stale allowlist entry", result.stderr)
        self.write(self.DOC, "# Overview\n\nThe contracts module owns the job name.\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("stale allowlist entry", result.stderr)
        self.assertIn(self.CONST, result.stderr)
        self.assertNotIn("NeverRemovedName", result.stderr)

    def test_prose_fenced_and_non_live_mentions_do_not_count(self):
        self.write(self.SOURCE, "// constant moved\n")
        self.write(self.DOC, f"# Overview\n\nThe {self.CONST} job name is owned by contracts.\n\n"
                   f"```text\n`{self.CONST}`\n```\n")
        self.write("docs/design/orbit-core/4_decisions.md", f"Decided `{self.CONST}`.\n")
        self.write("docs/agents/records/rca/2026-01-01-record.md", f"Cause: `{self.CONST}`.\n")
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_nested_fences_do_not_count(self):
        self.write(self.CSS, "/* removed */\n")
        for document in (
            "> ```css\n> `.ws-badge`\n> ```\n",
            "- Example:\n\n     ```css\n     `.ws-badge`\n     ```\n",
            "> - Example:\n>\n>   ~~~css\n>   `.ws-badge`\n>   ~~~\n",
        ):
            with self.subTest(document=document):
                self.write(self.DOC, document)
                result = self.run_check()
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_wrapped_inline_span_reports_the_identifier_line(self):
        self.write(self.CSS, "/* removed */\n")
        self.write(self.DOC, "# Overview\n\nThe `old selector\n.ws-badge` is gone.\n")
        result = self.run_check()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('".ws-badge"', result.stderr)
        self.assertIn(f"{self.DOC}:4", result.stderr)


class RustSourceTestItemTests(unittest.TestCase):
    """`strip_test_items` blanks the gated element and never the code after it."""

    def strip(self, source):
        return rust_source.strip_test_items(rust_source.mask_source(source))

    def test_gated_element_is_blanked_and_following_production_code_stays(self):
        cases = {
            "parameter": "fn f(a: u8, #[cfg(test)] hook: u8) -> u8 { PROD(); a }",
            "first parameter": "fn f(#[cfg(test)] hook: u8, a: u8) -> u8 { PROD(); a }",
            "generic parameter": "fn f(#[cfg(test)] h: Map<K, V>, a: u8) { PROD(); }",
            "field": "struct S { a: u8, #[cfg(test)] pub hook: Box<dyn Fn(u8, u8)> }\nfn g() { PROD(); }",
            "literal field": "fn g() { S { #[cfg(test)] hook: H { x: 1 }, a: 1 }; PROD(); }",
            "argument": "fn g() { call(a, #[cfg(test)] hook(1, 2), b); PROD(); }",
            "variant": "enum E { A, #[cfg(test)] B { x: u8 }, C }\nfn g() { PROD(); }",
            "statement": "fn g() { #[cfg(test)] { x(); } PROD(); }",
            "let": "fn g() { #[cfg(test)] let a = if b { 1 } else { 2 }; PROD(); }",
        }
        for name, source in cases.items():
            with self.subTest(name):
                stripped = self.strip(source)
                self.assertIn("PROD()", stripped)
                self.assertNotIn("hook", stripped)
                self.assertEqual(len(stripped), len(source))

    def test_gated_closure_argument_includes_its_parameter_list(self):
        cases = {
            "multi-parameter": "fn g() { call(#[cfg(test)] |x, y| x + y + HIDDEN(), PROD_A()); PROD_B(); }",
            "move": "fn g() { call(#[cfg(test)] move |x, y| HIDDEN(x, y), PROD_A()); PROD_B(); }",
            "typed generic": "fn g() { call(#[cfg(test)] |m: Map<K, V>, y| HIDDEN(m, y), PROD_A()); PROD_B(); }",
            "pattern": "fn g() { call(PROD_A(), #[cfg(test)] |(a, b), [c, d]| HIDDEN(a), last); PROD_B(); }",
            "empty": "fn g() { call(#[cfg(test)] || HIDDEN(), PROD_A()); PROD_B(); }",
        }
        for name, source in cases.items():
            with self.subTest(name):
                stripped = self.strip(source)
                self.assertNotIn("HIDDEN", stripped)
                self.assertIn("PROD_A()", stripped)
                self.assertIn("PROD_B()", stripped)
                self.assertEqual(len(stripped), len(source))

    def test_gated_leading_pipe_match_arm_keeps_following_production_code(self):
        cases = {
            "or-pattern arm": "fn f(e: E) { match e { #[cfg(test)] | E::A => HIDDEN(), E::B | E::C => PROD_A(), } PROD_B(); }",
            "guarded arm": "fn f(e: E) { match e { #[cfg(test)] | E::A => HIDDEN(), E::B if a | b => PROD_A(), _ => {} } PROD_B(); }",
            "bitwise or after match": "fn f(e: E) -> u8 { match e { #[cfg(test)] | E::A => HIDDEN(), _ => PROD_A() } PROD_B(); flags | 1 }",
            "block arm": "fn f(e: E) { match e { #[cfg(test)] | E::A => { HIDDEN(); } E::B | E::C => PROD_A(), } PROD_B(); }",
            "or-pattern gated arm": "fn f(e: E) { match e { #[cfg(test)] | E::A | E::B => HIDDEN(), E::C | E::D => PROD_A(), } PROD_B(); }",
        }
        for name, source in cases.items():
            with self.subTest(name):
                stripped = self.strip(source)
                self.assertNotIn("HIDDEN", stripped)
                self.assertIn("PROD_A()", stripped)
                self.assertIn("PROD_B()", stripped)
                self.assertEqual(len(stripped), len(source))

    def test_gated_item_runs_to_its_block_or_semicolon(self):
        stripped = self.strip(
            "#[cfg(test)] fn f<A, B>(a: A) where A: X, B: Y { HIDDEN(); }\n"
            "impl X { #[cfg(test)] pub(crate) fn g() { HIDDEN(); } fn h() { PROD(); } }\n"
            "#[cfg(test)] const HIDDEN: u8 = 0;\nfn k() { PROD(); }")
        self.assertNotIn("HIDDEN", stripped)
        self.assertEqual(stripped.count("PROD()"), 2)

    def test_production_gated_elements_stay_visible(self):
        source = "fn f(a: u8, #[cfg(not(test))] hook: u8) { PROD(); }"
        self.assertEqual(self.strip(source), rust_source.mask_source(source))


class ReleaseAndSmokeScriptRegressionTests(unittest.TestCase):
    """Regress release-check, sync-plugin-skills stderr, and smoke-npm-install hygiene."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="release-smoke-reg-", dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)

    def test_release_check_rejects_empty_local_plugin_versions(self):
        if not shutil.which("jq"):
            self.skipTest("jq not installed")
        repo_root = SCRIPTS.parents[1]
        fixture = self.root / "repo"
        make_script_groups(fixture / "scripts")
        shutil.copy2(SCRIPTS_ROOT / "release/release-check.sh", fixture / "scripts/release/release-check.sh")
        for helper in ("sync-plugin-skills.sh", "validate-codex-plugin.sh", "validate-agent-plugin.sh"):
            stub = fixture / "scripts/plugins" / helper
            stub.write_text("#!/bin/sh\nexit 0\n")
            stub.chmod(0o755)
        for rel in (
            "Cargo.toml",
            "desktop/Cargo.toml",
            "npm/package.json",
            "server.json",
            "plugin/.claude-plugin/plugin.json",
            "plugin/.codex-plugin/plugin.json",
            "plugin/plugin.json",
            "plugin/mcp.json",
            "plugin/.mcp.json",
            ".claude-plugin/marketplace.json",
        ):
            dest = fixture / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(repo_root / rel, dest)
        no_remote_bin = self.root / "bin"
        no_remote_bin.mkdir()
        for tool in ("bash", "jq", "awk", "dirname", "printf", "cat"):
            found = shutil.which(tool)
            if found:
                (no_remote_bin / tool).symlink_to(found)
        env = dict(os.environ, PATH=str(no_remote_bin))
        for manifest in (
            "plugin/.claude-plugin/plugin.json",
            "plugin/.codex-plugin/plugin.json",
            "plugin/plugin.json",
        ):
            with self.subTest(manifest=manifest):
                path = fixture / manifest
                original = path.read_text()
                try:
                    data = json.loads(original)
                    data["version"] = ""
                    path.write_text(json.dumps(data, indent=2) + "\n")
                    res = subprocess.run(
                        ["/bin/bash", str(fixture / "scripts/release/release-check.sh")],
                        env=env, capture_output=True, text=True, timeout=30,
                    )
                    self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
                    self.assertIn("DRIFT:", res.stderr)
                    self.assertIn(manifest, res.stderr)
                finally:
                    path.write_text(original)

    def test_sync_plugin_skills_check_writes_diff_to_stderr(self):
        repo_root = SCRIPTS.parents[1]
        fixture = self.root / "skills-repo"
        (fixture / "scripts/plugins").mkdir(parents=True)
        shutil.copy2(SCRIPTS_ROOT / "plugins/sync-plugin-skills.sh", fixture / "scripts/plugins/sync-plugin-skills.sh")
        shutil.copytree(repo_root / "crates/orbit-core/assets/skills",
                        fixture / "crates/orbit-core/assets/skills")
        shutil.copytree(repo_root / "plugin/skills", fixture / "plugin/skills")
        skill_md = next((fixture / "plugin/skills").glob("*/SKILL.md"))
        skill_md.write_text(skill_md.read_text() + "\nDRIFT_SENTINEL\n")
        res = subprocess.run(
            ["/bin/bash", str(fixture / "scripts/plugins/sync-plugin-skills.sh"), "--check"],
            capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        self.assertEqual(res.stdout, "", f"diff leaked to stdout: {res.stdout}")
        self.assertIn("DRIFT_SENTINEL", res.stderr)

    def test_smoke_npm_install_escapes_workspace_json_and_cleans_tmpdir(self):
        if not shutil.which("node"):
            self.skipTest("node not installed")
        repo_root = SCRIPTS.parents[1]
        fixture = self.root / 'repo\\with"chars'
        (fixture / "scripts/release").mkdir(parents=True)
        shutil.copy2(SCRIPTS_ROOT / "release/smoke-npm-install.sh", fixture / "scripts/release/smoke-npm-install.sh")
        for rel in ("server.json", "npm/package.json"):
            dest = fixture / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(repo_root / rel, dest)
        version = json.loads((fixture / "npm/package.json").read_text())["version"]
        captured_rpc = self.root / "captured-rpc.jsonl"
        fake_orbit = self.root / "fake-orbit"
        fake_orbit.write_text(
            f"#!{sys.executable}\n"
            "import json, os, sys\n"
            f"VERSION = {version!r}\n"
            f"CAPTURED = {str(captured_rpc)!r}\n"
            "args = sys.argv[1:]\n"
            "if args == ['--version']:\n"
            "    print(f\"orbit {os.environ.get('SMOKE_FAKE_VERSION', VERSION)}\")\n"
            "    if os.environ.get('SMOKE_FAKE_BUILD_LINE'):\n"
            "        print(os.environ['SMOKE_FAKE_BUILD_LINE'])\n"
            "    raise SystemExit(0)\n"
            "if args[:1] == ['init']:\n"
            "    os.makedirs(os.path.join(os.environ['HOME'], '.orbit'), exist_ok=True)\n"
            "    raise SystemExit(0)\n"
            "if args[:2] == ['workspace', 'init']:\n"
            "    if os.path.basename(os.getcwd()) == 'credential-workspace':\n"
            "        print('must not contain credentials', file=sys.stderr)\n"
            "        raise SystemExit(1)\n"
            "    print(json.dumps({'browser_kit': {'status': 'no_web_ui'}}))\n"
            "    raise SystemExit(0)\n"
            "if args[:2] == ['mcp', 'serve']:\n"
            "    raw = sys.stdin.read()\n"
            "    with open(CAPTURED, 'w', encoding='utf-8') as f:\n"
            "        f.write(raw)\n"
            "    for line in raw.splitlines():\n"
            "        if line.strip():\n"
            "            json.loads(line)\n"
            "    if os.environ.get('SMOKE_FAKE_MCP_SUCCESS') == '1':\n"
            "        frames = [\n"
            "            {'jsonrpc': '2.0', 'id': 1, 'result': {'serverInfo': {'name': 'orbit'}}},\n"
            "            {'jsonrpc': '2.0', 'id': 2, 'result': {'tools': [{'name': 'orbit_workspace_list'}, {'name': 'orbit_friction', 'inputSchema': {'properties': {'tags': {'items': {'enum': ['incident']}}}}}]}},\n"
            "            {'jsonrpc': '2.0', 'id': 3, 'result': {'structuredContent': {'message': 'Operator only'}}},\n"
            "            {'jsonrpc': '2.0', 'id': 4, 'result': {'structuredContent': {'message': 'Use orbit_workspace_list; returned `ws_*` ID; run orbit workspace init; never infers one from the server process cwd'}}},\n"
            "            {'jsonrpc': '2.0', 'id': 5, 'result': {'structuredContent': {'machine_name': 'smoke-npm-install', 'workspaces': [{'id': 'ws_workspace'}]}}},\n"
            "            {'jsonrpc': '2.0', 'id': 6, 'result': {'structuredContent': {'tasks': []}}},\n"
            "            {'jsonrpc': '2.0', 'id': 7, 'result': {'structuredContent': {'status': 'proposed'}}},\n"
            "        ]\n"
            "        for frame in frames:\n"
            "            print(json.dumps(frame, separators=(',', ':')))\n"
            "        raise SystemExit(0)\n"
            "    raise SystemExit(9)\n"
            "raise SystemExit(1)\n"
        )
        fake_orbit.chmod(0o755)
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
        success_env = dict(env, SMOKE_FAKE_MCP_SUCCESS="1")
        success_res = subprocess.run(
            ["/bin/bash", str(fixture / "scripts/release/smoke-npm-install.sh"),
             "--local-binary-check", str(fake_orbit)],
            cwd=fixture, env=success_env, capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(success_res.returncode, 0, success_res.stdout + success_res.stderr)
        self.assertIn("PASS: local candidate functional smoke", success_res.stdout)
        self.assertNotIn("smoke diagnostics:", success_res.stdout)
        success_leftovers = list((fixture / ".orbit/tmp").glob("npm-smoke.*"))
        self.assertEqual(success_leftovers, [], f"TMPDIR_ROOT leaked after success: {success_leftovers}")

        # The shipped `--version` adds the build commit on a second line.
        for build_line in ("abc1234def56", "unknown source commit"):
            two_line = subprocess.run(
                ["/bin/bash", str(fixture / "scripts/release/smoke-npm-install.sh"),
                 "--local-binary-check", str(fake_orbit)],
                cwd=fixture, env=dict(success_env, SMOKE_FAKE_BUILD_LINE=build_line),
                capture_output=True, text=True, timeout=60,
            )
            self.assertEqual(two_line.returncode, 0, two_line.stdout + two_line.stderr)
            self.assertIn("PASS: local candidate functional smoke", two_line.stdout)

        mismatch = subprocess.run(
            ["/bin/bash", str(fixture / "scripts/release/smoke-npm-install.sh"),
             "--local-binary-check", str(fake_orbit)],
            cwd=fixture,
            env=dict(success_env, SMOKE_FAKE_VERSION="0.0.1", SMOKE_FAKE_BUILD_LINE="abc1234def56"),
            capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(mismatch.returncode, 1, mismatch.stdout + mismatch.stderr)
        self.assertIn("does not match tag version", mismatch.stderr)
        self.assertNotIn("PASS:", mismatch.stdout)

        res = subprocess.run(
            ["/bin/bash", str(fixture / "scripts/release/smoke-npm-install.sh"),
             "--local-binary-check", str(fake_orbit)],
            cwd=fixture, env=env, capture_output=True, text=True, timeout=60,
        )
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        self.assertIn("mcp serve exited with 9", res.stderr)
        frames = [json.loads(line) for line in captured_rpc.read_text().splitlines() if line.strip()]
        workspaces = [
            frame["params"]["arguments"]["workspace"]
            for frame in frames
            if frame.get("method") == "tools/call"
            and "workspace" in frame.get("params", {}).get("arguments", {})
        ]
        self.assertEqual(len(workspaces), 3, frames)
        self.assertTrue(all('repo\\with"chars' in ws for ws in workspaces), workspaces)
        leftovers = list((fixture / ".orbit/tmp").glob("npm-smoke.*"))
        self.assertEqual(leftovers, [], f"TMPDIR_ROOT leaked: {leftovers}")


# These cases assert rendezvous, relative completion times or lane ordering.
# Run them alone, as before. Other cases own independent roots, subprocess
# environments and result objects; none changes this interpreter's globals.
SERIAL_CASES = {
    "test_full_ci_runs_every_self_test_on_crates_only_diff",
    "test_parallel_guards_rendezvous_and_all_failures_are_named",
    "test_exclusive_self_tests_run_one_at_a_time_beside_a_lowered_pool",
    "test_pool_width_is_the_build_budget_cargo_jobs",
    "test_pool_with_only_normal_guards_passes_and_waits_out_a_long_guard",
    "test_pool_passes_when_a_peer_completes_after_the_first_grace_expires",
    "test_slow_oldest_guard_does_not_hold_a_finished_slot",
}


def individual_cases(suite):
    for entry in suite:
        if isinstance(entry, unittest.TestSuite):
            yield from individual_cases(entry)
        else:
            yield entry


def run_guardrail_case(case):
    result = unittest.TestResult()
    case(result)
    return result


def run_guardrail_cases():
    """Run every fixture once; retain serial timing controls and all diagnostics."""
    cases = list(individual_cases(unittest.defaultTestLoader.loadTestsFromModule(sys.modules[__name__])))
    serial = [case for case in cases if case._testMethodName in SERIAL_CASES]
    concurrent = [case for case in cases if case._testMethodName not in SERIAL_CASES]
    cpus = len(os.sched_getaffinity(0)) if hasattr(os, "sched_getaffinity") else (os.cpu_count() or 1)
    workers = max(1, min(4, cpus))
    started = time.perf_counter()
    results = [run_guardrail_case(case) for case in serial]
    with ThreadPoolExecutor(max_workers=workers) as pool:
        results.extend(pool.map(run_guardrail_case, concurrent))
    problems = [(kind, case, trace) for result in results
                for kind, entries in (("ERROR", result.errors), ("FAIL", result.failures))
                for case, trace in entries]
    for kind, case, trace in problems:
        print(f"{'=' * 70}\n{kind}: {case}\n{'-' * 70}\n{trace}", file=sys.stderr)
    for result in results:
        for case, reason in result.skipped:
            print(f"SKIP: {case}: {reason}", file=sys.stderr)
        for case in result.unexpectedSuccesses:
            print(f"UNEXPECTED SUCCESS: {case}", file=sys.stderr)
    ran = sum(result.testsRun for result in results)
    passed = bool(cases) and ran == len(cases) and all(result.wasSuccessful() for result in results)
    print(f"Ran {ran} tests in {time.perf_counter() - started:.3f}s "
          f"({len(serial)} serial, {workers} fixture workers)", file=sys.stderr)
    print("OK" if passed else f"FAILED (cases={len(cases)}, ran={ran})", file=sys.stderr)
    return 0 if passed else 1


if __name__ == "__main__":
    if len(sys.argv) > 1:
        unittest.main()
    else:
        sys.exit(run_guardrail_cases())
