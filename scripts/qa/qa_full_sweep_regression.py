"""Command-boundary regressions for selection, execution and retained QA bytes."""

import copy
import contextlib
import ctypes
import errno
import importlib.util
import inspect
import io
import hashlib
import json
import os
from pathlib import Path
import runpy
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import time
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
from guard_scratch import SCRATCH_ROOT


def bindings(qa, name):
    """The harness modules that bind `name`: its owner and every module that imports it."""
    found = [module for module in (qa, *qa.MODULES) if hasattr(module, name)]
    assert found, f"no harness module binds {name}"
    return found


def override(qa, name, value):
    """Replace a harness name for all the code that uses it, whichever module that is in."""
    for module in bindings(qa, name):
        setattr(module, name, value)


@contextlib.contextmanager
def overridden(qa, name, value):
    """`override` for the length of a with block."""
    previous = [(module, getattr(module, name)) for module in bindings(qa, name)]
    override(qa, name, value)
    try:
        yield
    finally:
        for module, original in previous:
            setattr(module, name, original)


# Every stand-in driver loads the harness under test, and overrides it, the same way.
LOAD_QA = '''
import contextlib, importlib.util, json, sys
from pathlib import Path
spec = importlib.util.spec_from_file_location("qa", sys.argv[1])
qa = importlib.util.module_from_spec(spec)
spec.loader.exec_module(qa)
''' + "\n".join(inspect.getsource(function) for function in (bindings, override, overridden))

STUB_SOURCE = ('override(qa, "candidate_source", lambda *_: {"candidate_id": "fixture-candidate", "head": "a" * 40,\n'
               '         "status": [], "changed_paths": [], "diff_sha256": "fixture"})\n')

STUB_REPOSITORY = '''
repo = Path(sys.argv[2])
qa.__file__ = str(repo / "scripts/qa/test-qa-full-sweep.py")
override(qa, "validate_inventory", lambda *_: ([], {"cli": []}))
''' + STUB_SOURCE

RUN_MAIN = '''
sys.argv = [sys.argv[1], "--repo-root", str(repo), "--orbit-bin", str(repo / "bin/orbit"),
            "--output", str(repo / ".orbit/tmp/report.json"), *sys.argv[3:]]
qa.main()
'''

DRIVER = LOAD_QA + STUB_REPOSITORY + '''
_mode = json.loads((repo / "mode.json").read_text())
if not _mode.startswith("builtin-"):
    override(qa, "run_builtins", lambda *_: ([], None))
if _mode == "local-cleanup-unverified":
    _real_run = qa.run
    def _run_with_unverified_cleanup(*args, **kwargs):
        _evidence = _real_run(*args, **kwargs)
        _evidence["cleanup_verified"] = False
        return _evidence
    override(qa, "run", _run_with_unverified_cleanup)
if _mode == "local-supervisor-lost":
    override(qa, "_PROCESS_SUPERVISOR", "import os, sys; os.close(int(sys.argv[1]))")
if _mode == "local-scan-denied":
    # Every process-table listing is refused, in the supervisor and here.
    override(qa, "_PROCESS_SUPERVISOR", PROC_DENIAL + qa._PROCESS_SUPERVISOR)
    exec(PROC_DENIAL)
qa.platform.system = lambda: "Darwin"
override(qa, "inspect_browser_capability", lambda *_: ({"command": ["probe"], "exit_code": 0,
         "stdout": "fixture browser", "stderr": ""}, "fixture browser"))
''' + RUN_MAIN

CARGO = '''
import json, sys
from pathlib import Path
mode = json.loads(Path("mode.json").read_text())
if "metadata" in sys.argv:
    print(json.dumps({"packages": [{"name": "fixture", "targets": [{"name": "boundary", "kind": ["test"]}]}]}))
elif "build" in sys.argv:
    import shutil
    target = Path(sys.argv[sys.argv.index("--target-dir") + 1]) / "debug/orbit"
    if mode != "build-failed":
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2("bin/orbit", target)
    print("fixture candidate build stdout")
    print("fixture candidate build stderr", file=sys.stderr)
    if mode in ("build-failed", "build-failed-with-binary"):
        raise SystemExit(42)
elif "--list" in sys.argv:
    print(("unrelated" if mode == "stale" else "boundary::contracts") + ": test")
elif mode.startswith("native-"):
    record = json.loads(Path("transcript.json").read_text())
    print(record["stdout"], end="")
    print(record["stderr"], end="", file=sys.stderr)
    raise SystemExit(record.get("exit_code", 0))
else:
    print("     Running tests/boundary.rs (target/debug/deps/boundary-fixture)", file=sys.stderr)
    failed = mode in ("nonzero-notice", "suite-notice", "builtin-probe-available-eperm")
    if mode == "builtin-probe-available-eperm":
        print("fixture write: Operation not permitted (os error 1)", file=sys.stderr)
    print("running 1 test")
    if failed:
        print("test boundary::contracts ... FAILED")
        print("")
        print("failures:")
        print("    boundary::contracts")
        print("")
        print("test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s")
    else:
        print("test boundary::contracts ... ok")
        print("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s")
    if mode != "missing-row" and not failed:
        print("qa-scenario-pass: original_boundary", file=sys.stderr)
    if mode in ("seatbelt", "nonzero-notice", "suite-notice", "truncated-notice"):
        print("SKIP: sandbox-exec cannot apply a profile: Operation not permitted", file=sys.stderr)
    if mode == "ps":
        print("DEFERRED: ps denied: Operation not permitted", file=sys.stderr)
    if mode == "truncated-notice":
        print("x" * (1_048_576 + 64))
    if mode == "nonzero-notice":
        raise SystemExit(101)
'''

LIBTEST_FRAMES = r'''
mod boundary {
    #[test]
    fn contracts() {
        use std::io::Write;
        if std::env::var_os("QA_FRAME_CHILD").is_some() {
            eprintln!("qa-scenario-pass: original_boundary");
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "boundary::contracts", "--nocapture", "--test-threads=1"])
            .env("QA_FRAME_CHILD", "1")
            .output().unwrap();
        assert!(output.status.success());
        // Use the runtime scenario producer's locked stdout protocol, twice
        // to cover tables that forward several children before returning.
        for _ in 0..2 {
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "qa-child-output-begin: boundary::contracts").unwrap();
            stdout.write_all(&output.stdout).unwrap();
            writeln!(stdout, "\nqa-child-output-end: boundary::contracts").unwrap();
        }
        std::io::stderr().write_all(&output.stderr).unwrap();
        assert!(std::env::var_os("QA_FRAME_FAIL").is_none(), "real outer failure");
    }
}
'''

BROWSER = '''
import json, sys
from pathlib import Path
mode = json.loads(Path("mode.json").read_text())
evidence = Path(sys.argv[2])
evidence.mkdir(parents=True, exist_ok=True)
(evidence / "result.json").write_text(json.dumps({"scenario": sys.argv[1]}))
if sys.argv[1] == "second" and mode in ["overwrite", "missing"]:
    for path in evidence.parent.rglob("harness-result.json"):
        if mode == "missing":
            path.unlink()
        else:
            path.write_text("overwritten by a later producer")
print(json.dumps({"scenario": sys.argv[1]}))
if mode == "seatbelt":
    print("SKIP: sandbox-exec cannot apply a profile: browser launch refused", file=sys.stderr)
'''


# A fixture child that outlives its test can write into the harness scratch
# tree while scratch cleanup removes it (observed OSError 66,
# Directory not empty, from host-resource-pressure.json). The hook below
# plants those exact leftovers at cleanup time and, unless the harness
# ignores cleanup errors, raises the observed OSError like the real race.
RACY_CLEANUP_HOOK = '''
import os as _os
if _os.environ.get("QA_SWEEP_RACY_CLEANUP") == "1":
    _real_rmtree = qa.shutil.rmtree
    def _racy_rmtree(name, *args, **kwargs):
        if _os.path.basename(name).startswith("orbit-qa-full-"):
            leaf = Path(name) / "tmp/.tmpRACY/home/.orbit/cache/host-resource-pressure.json"
            leaf.parent.mkdir(parents=True, exist_ok=True)
            leaf.write_text('{"pressure": 1}')
            leaf.with_name(leaf.name + ".lock").write_text("lock")
            if not kwargs.get("ignore_errors", False):
                raise OSError(66, "Directory not empty")
            return
        return _real_rmtree(name, *args, **kwargs)
    qa.shutil.rmtree = _racy_rmtree
'''


# Bodies of the executables a fixture repository puts on PATH.
FAKE_ORBIT = "print('fixture orbit')\n"


FAKE_GIT = "print('" + "a" * 40 + "')\n"


SWEEP_DIRECTORIES = ("bin", "scripts/qa", ".orbit/tmp")


# The one cargo-test scenario most sweeps run against the CARGO stand-in.
BOUNDARY_COMMAND = ["cargo", "test", "-p", "fixture", "--test", "boundary", "boundary::", "--", "--show-output"]


BOUNDARY_SCENARIO = {"id": "rust", "required": True, "capability": "local", "kind": "cargo-test",
                     "command": BOUNDARY_COMMAND, "assertions": ["original-boundary"],
                     "required_tests": ["boundary::contracts"], "required_rows": ["original_boundary"]}


def script(path, body):
    """Write an executable Python fixture command and return its path."""
    path.write_text(f"#!{sys.executable}\n" + body)
    path.chmod(0o755)
    return path


def shell_orbit(path):
    """A shell stand-in for the public orbit binary."""
    path.write_text("#!/bin/sh\necho 'fixture orbit'\n")
    path.chmod(0o755)
    return path


def copy_harness(repo, harness):
    """Copy the entry point and the modules it loads."""
    (repo / "scripts/qa/test-qa-full-sweep.py").write_bytes(harness.read_bytes())
    shutil.copytree(harness.with_name("full_sweep"), repo / "scripts/qa/full_sweep",
                    ignore=shutil.ignore_patterns("__pycache__"))


def write_inventory(repo, inventory):
    (repo / "scripts/qa/qa-full-sweep-inventory.json").write_text(json.dumps(inventory))


def set_mode(repo, mode):
    (repo / "mode.json").write_text(json.dumps(mode))


@contextlib.contextmanager
def fixture_repo(scratch, label, harness=None, directories=SWEEP_DIRECTORIES, **commands):
    """A disposable repository: `commands` become bin/ executables, `harness` is copied in."""
    with tempfile.TemporaryDirectory(prefix=f"qa-{label}-", dir=scratch) as tmp:
        repo = Path(tmp)
        for directory in directories:
            (repo / directory).mkdir(parents=True, exist_ok=True)
        for name, body in commands.items():
            script(repo / "bin" / name, body)
        if harness:
            copy_harness(repo, harness)
        yield repo


def commit_baseline(repo):
    """Make the fixture its own Git repository with one commit; return a runner for more Git commands."""
    def git(*argv):
        subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                        *argv], cwd=repo, check=True, capture_output=True)

    git("init", "-q")
    git("add", "-A")
    git("commit", "-q", "-m", "baseline")
    return git


def commit_ignoring_everything(repo):
    """Give the native recorder a commit to name; its records and build output stay out of the candidate."""
    (repo / ".gitignore").write_text("*\n!.gitignore\n")
    commit_baseline(repo)


def fixture_env(repo, **extra):
    """This process's environment with the fixture's bin/ first on PATH."""
    return {**os.environ, "PATH": f"{repo / 'bin'}:{os.environ['PATH']}", **extra}


def run_child(argv, cwd, env=None, timeout=60):
    return subprocess.run(argv, cwd=cwd, env=env, capture_output=True, text=True, timeout=timeout)


def run_driver(driver, harness, repo, *options, timeout=60, **env):
    """Run a stand-in driver over the fixture repository."""
    return run_child([sys.executable, str(driver), str(harness), str(repo), *options],
                     repo, fixture_env(repo, **env), timeout)


def read_report(path, child, label):
    assert path.is_file(), (label, child.returncode, child.stdout, child.stderr)
    return json.loads(path.read_text())


def record_native(argv, records, command, cwd, env):
    """Run the public native recorder; return the process and its retained record."""
    child = run_child([*argv, "--native-execution-dir", str(records), "--record-native-command", *command], cwd, env)
    paths = list(records.glob("*.json"))
    assert paths, (records.name, child.returncode, child.stdout, child.stderr)
    return child, json.loads(paths[0].read_text())


def proc_state(pid):
    """The process's Linux state letter, or "gone" when it cannot be read."""
    try:
        return Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0]
    except OSError:
        return "gone"


def scenario_row(report, name):
    return next(result for result in report["results"] if result["scenario"] == name)


def expect(actual, context, **fields):
    """Each named field has its expected value; None and booleans must match by identity."""
    for key, value in fields.items():
        found = actual[key]
        same = found is value if value is None or isinstance(value, bool) else found == value
        assert same, (context, key, found, actual)


def verdict(report, name, outcome, context=None, decision="INCOMPLETE"):
    """Check the report decision and the named row's outcome; return the row."""
    result = scenario_row(report, name)
    assert report["decision"] == decision and result["outcome"] == outcome, (context, name, report)
    return result


def suite_summary(passed, failed=0):
    """A libtest result line."""
    return (f"test result: {'FAILED' if failed else 'ok'}. {passed} passed; {failed} failed; "
            "0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n")


def one_test_suite(name, result="ok"):
    return f"running 1 test\ntest {name} ... {result}\n" + suite_summary(int(result == "ok"), int(result != "ok"))


def cleanup_refusal(refused=True):
    """Make the host refuse the final process-group sweep."""
    if not refused:
        return contextlib.nullcontext()
    return mock.patch("os.killpg", side_effect=PermissionError("fixture cleanup refusal"))


@contextlib.contextmanager
def sleeper():
    """A live descendant that is always killed on the way out."""
    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
    try:
        yield child
    finally:
        child.kill()
        child.wait(timeout=5)


def scratch_cleanup_race_self_test(harness, scratch):
    """A cleanup failure in the harness scratch dir must not lose the report."""
    with fixture_repo(scratch, "scratch-cleanup", harness, cargo=CARGO, orbit=FAKE_ORBIT, git=FAKE_GIT) as repo:
        driver = repo / "driver.py"
        driver.write_text(DRIVER.replace("qa.main()", RACY_CLEANUP_HOOK + "qa.main()", 1))
        write_inventory(repo, {"scenarios": [BOUNDARY_SCENARIO]})
        set_mode(repo, "complete")
        child = run_driver(driver, harness, repo, "--run-commands", QA_SWEEP_RACY_CLEANUP="1")
        report = read_report(repo / ".orbit/tmp/report.json", child, "scratch cleanup failure lost the report")
        cleanup = report.get("scratch_cleanup", {})
        expected = "tmp/.tmpRACY/home/.orbit/cache/host-resource-pressure.json"
        assert expected in cleanup.get("leftover_paths", []), f"report omits scratch leftovers: {cleanup}"
        assert cleanup.get("warning"), f"report records no scratch cleanup warning: {cleanup}"
        result = scenario_row(report, "rust")
        assert child.returncode == 0 and report["decision"] == "PASS" and result["outcome"] == "PASS", (
            f"scratch cleanup warning failed a passing sweep: {child.returncode} {report['decision']} {result}")


# Auxiliary commands run under the sweep scratch root but never become scenario
# rows. The driver replaces only the run() primitive: the browser preflight is a
# controlled observation (no browser starts), while the candidate version and
# builtin setup run for real and are then marked unverified after exit zero.
AUXILIARY_CLEANUP_DRIVER = LOAD_QA + STUB_REPOSITORY + '''
override(qa, "cargo_inventory_errors", lambda *_, **__: [])
_mode = json.loads((repo / "mode.json").read_text())
if _mode["target"] != "builtin-setup":
    override(qa, "run_builtins", lambda *_: ([], None))
_real_run = qa.run
def _observed_run(argv, **kwargs):
    if _mode["target"] == "browser-probe" and argv[:1] == ["node"]:
        # run() reports unverified cleanup as FAIL even when the exit code is zero.
        return {"command": argv, "exit_code": 0, "stdout": "fixture browser\\n", "stderr": "",
                "outcome": "PASS" if _mode["verified"] else "FAIL", "output_truncated": False,
                "cleanup_verified": _mode["verified"],
                "detached_workers": [] if _mode["verified"] else None,
                "open_descendants": 0 if _mode["verified"] else None, "subreaper": False}
    evidence = _real_run(argv, **kwargs)
    auxiliary = ((_mode["target"] == "built-version" and argv[-1:] == ["--version"])
                 or (_mode["target"] == "builtin-setup" and argv[:2] == ["git", "init"]))
    if auxiliary and not _mode["verified"]:
        evidence["cleanup_verified"] = False
        evidence["outcome"] = "FAIL"
    return evidence
override(qa, "run", _observed_run)
''' + RUN_MAIN


def auxiliary_cleanup_self_test(harness, scratch):
    """Unverified cleanup in a non-row command retains the sweep root through the public main."""
    targets = {  # target: (identifies its command, extra sweep options)
        "browser-probe": (lambda argv: argv[:1] == ["node"], None),
        "built-version": (lambda argv: argv[-1:] == ["--version"], ["--build-candidate"]),
        "builtin-setup": (lambda argv: argv[:2] == ["git", "init"], ["--build-candidate"]),
    }
    for target, (matches, options) in targets.items():
        for verified in (False, True):
            with fixture_repo(scratch, "auxiliary-cleanup", harness, (*SWEEP_DIRECTORIES, "browsers"),
                              cargo=CARGO, orbit=FAKE_ORBIT) as repo:
                driver = repo / "driver.py"
                driver.write_text(AUXILIARY_CLEANUP_DRIVER)
                set_mode(repo, {"target": target, "verified": verified})
                write_inventory(repo, {"scenarios": []})
                playwright = repo / "playwright.mjs"
                playwright.write_text("// capability seam, no browser launched\n")
                child = run_driver(driver, harness, repo, timeout=120, *(options or [
                    "--playwright-module", str(playwright), "--playwright-browsers-path", str(repo / "browsers")]))
                report = read_report(repo / ".orbit/tmp/report.json", child, f"{target} sweep")
                state = report["scratch_cleanup"]
                root = Path(state["root"])
                unverified = state.get("unverified_commands")
                context = (target, child.returncode, state)
                assert child.returncode == 0 and state["retained"] is (not verified), context
                if verified:
                    assert not root.exists() and unverified == [], context
                    continue
                assert root.is_dir(), context
                assert any(matches(item.get("command", [])) for item in unverified or []), (
                    f"report omits the unverified {target} command: {state}")


def sweep_entrypoint(repo, harness):
    """Write a fixture copy of the public sweep entrypoint that substitutes only repository adapters."""
    entrypoint = repo / "scripts/qa/test-qa-full-sweep.py"
    entrypoint.write_text(LOAD_QA.replace("sys.argv[1]", repr(str(harness))) + '''
qa.__file__ = __file__
override(qa, "validate_inventory", lambda *_: ([], {"cli": []}))
override(qa, "cargo_inventory_errors", lambda *_, **__: [])
override(qa, "candidate_source", lambda *_: {"candidate_id": "fixture", "head": "a" * 40,
         "status": [], "changed_paths": [], "diff_sha256": "fixture"})
qa.main()
''')
    return entrypoint


def report_output_self_test(harness, scratch):
    """Both public entrypoints keep default reports in ignored scratch storage."""
    with fixture_repo(scratch, "report-output", directories=["scripts/qa"]) as repo:
        write_inventory(repo, {"scenarios": []})
        wrapper = repo / "scripts/qa/qa-full-sweep.sh"
        wrapper.write_bytes(harness.with_name("qa-full-sweep.sh").read_bytes())
        entrypoint = sweep_entrypoint(repo, harness)
        binary = shell_orbit(repo / "orbit")
        for entry in ([sys.executable, str(entrypoint)], ["bash", str(wrapper)]):
            for explicit in (False, True):
                output = repo / (".orbit/tmp/explicit/report.json" if explicit else
                                 ".orbit/tmp/qa-full-sweep/qa-full-sweep-report.json")
                child = run_child([*entry, "--orbit-bin", str(binary),
                                   *(["--output", str(output)] if explicit else [])], repo)
                assert child.returncode == 0 and output.is_file(), (
                    entry, explicit, child.returncode, child.stdout, child.stderr)
                report = json.loads(output.read_text())
                assert report["schema_version"] == 2, report
                assert not (repo / "qa-full-sweep-report.json").exists(), child.stdout
                output.unlink()


def managed_asset_manifest_self_test(harness, scratch):
    """A report names the searched manifest root when none resolves, and digests each manifest it finds."""
    with fixture_repo(scratch, "managed-assets", directories=["scripts/qa"]) as repo:
        write_inventory(repo, {"scenarios": []})
        entrypoint = sweep_entrypoint(repo, harness)
        binary = shell_orbit(repo / "orbit")

        def managed_assets_for(name):
            output = repo / ".orbit/tmp" / f"{name}.json"
            child = run_child(
                [sys.executable, str(entrypoint), "--orbit-bin", str(binary), "--output", str(output)], repo)
            assert child.returncode == 0 and output.is_file(), (
                name, child.returncode, child.stdout, child.stderr)
            managed = json.loads(output.read_text())["managed_assets"]
            output.unlink()
            return managed

        # A managed worktree or candidate clone has no owner-managed manifests, so an empty
        # map would hide that the search happened at all.
        unavailable = managed_assets_for("unavailable")
        assert unavailable.get("status") == "unavailable" and unavailable.get("manifests") == {}, unavailable
        assert unavailable.get("searched_root") == str((repo / ".orbit").resolve()), unavailable

        # An owner checkout records every manifest path and its digest, but never the copies
        # other runs keep under .orbit/state or the sweep's own .orbit/tmp scratch.
        manifests = {
            ".orbit/auto_tasks/.orbit-managed-assets.json": b'{"assets": []}\n',
            ".orbit/routines/.orbit-managed-assets.json": b'{"assets": [{"id": "routine"}]}\n',
        }
        foreign = [".orbit/state/worktrees/other-run/.orbit-managed-assets.json",
                   ".orbit/tmp/orbit-qa-full-scratch/.orbit-managed-assets.json"]
        for relative, body in [*manifests.items(), *((path, b"{}\n") for path in foreign)]:
            (repo / relative).parent.mkdir(parents=True, exist_ok=True)
            (repo / relative).write_bytes(body)
        resolved = managed_assets_for("resolved")
        assert resolved.get("status") == "resolved" and resolved.get("manifests") == {
            relative: hashlib.sha256(body).hexdigest() for relative, body in manifests.items()}, resolved


def builtin_readback_self_test(harness, scratch):
    """Drive the real builtins through independently corrupted command responses."""
    namespace = runpy.run_path(str(harness))
    builtins = namespace["run_builtins"]
    scope = builtins.__globals__
    original_finalize = scope["finalize_result"]

    class StopFixture(Exception):
        pass

    for mode in ("valid", "wrong-workspace", "malformed-workspace", "unchanged-artifact"):
        with fixture_repo(scratch, "readback", directories=[]) as root:
            captured = []
            def finalize(*args, **kwargs):
                result = original_finalize(*args, **kwargs)
                captured.append(result)
                return result
            def run(argv, **kwargs):
                stdout = ""
                if "workspace" in argv and "show" in argv:
                    workspace = root / ("other-workspace" if mode == "wrong-workspace" else "workspace")
                    stdout = "{}" if mode == "malformed-workspace" else json.dumps({"checkout": {"repo_root": str(workspace)}})
                elif "task" in argv and "add" in argv:
                    stdout = json.dumps({"id": "QAF-1", "title": "QA behavioral fixture"})
                elif "task" in argv and "show" in argv:
                    stdout = json.dumps({"id": "QAF-1", "title": "QA behavioral fixture", "acceptance_criteria": ["fixture round trip"]})
                elif "artifact" in argv and "put" in argv:
                    stdout = "{}"
                elif "artifact" in argv and "get" in argv:
                    stdout = "old persisted bytes\n" if mode == "unchanged-artifact" else "qa evidence payload\n"
                elif "task" in argv and "list" in argv:
                    raise StopFixture()
                return {"command": argv, "exit_code": 0, "stdout": stdout, "stderr": "", "cleanup_verified": True}
            scope["run"] = run
            scope["finalize_result"] = finalize
            scope["scenario_sandbox_probe"] = lambda *args: None
            try:
                builtins(root, "orbit", root, {}, "fixture")
            except StopFixture:
                pass
            else:
                raise AssertionError("fixture did not reach artifact readback")
            def captured_command(*words):
                return next(row for row in captured if all(word in row["command"] for word in words))

            workspace, artifact = captured_command("workspace", "show"), captured_command("artifact", "get")
            assert workspace["outcome"] == ("FAIL" if mode in ("wrong-workspace", "malformed-workspace") else "PASS"), (mode, workspace)
            assert artifact["outcome"] == ("FAIL" if mode == "unchanged-artifact" else "PASS"), (mode, artifact)


def builtin_wrong_shape_self_test(harness, scratch):
    """A valid JSON answer of the wrong shape is a FAIL row, not a lost sweep."""
    namespace = runpy.run_path(str(harness))
    builtins = namespace["run_builtins"]
    scope = builtins.__globals__
    original_finalize = scope["finalize_result"]

    class StopFixture(Exception):
        pass

    for mode in ("valid", "wrong-shape"):
        with fixture_repo(scratch, "wrong-shape", directories=[]) as root:
            captured = []

            def finalize(*args, **kwargs):
                result = original_finalize(*args, **kwargs)
                captured.append(result)
                return result

            def run(argv, **kwargs):
                stdout = ""
                if "workspace" in argv and "show" in argv:
                    stdout = json.dumps({"checkout": {"repo_root": str(root / "workspace")}})
                elif "task" in argv and "add" in argv:
                    stdout = "[]" if mode == "wrong-shape" else json.dumps(
                        {"id": "QAF-1", "title": "QA behavioral fixture"})
                elif "task" in argv and "show" in argv:
                    stdout = json.dumps({"id": "QAF-1", "title": "QA behavioral fixture",
                                         "acceptance_criteria": ["fixture round trip"]})
                elif "artifact" in argv and "put" in argv:
                    stdout = "{}"
                elif "artifact" in argv and "get" in argv:
                    stdout = "qa evidence payload\n"
                elif "task" in argv and "list" in argv:
                    raise StopFixture()
                return {"command": argv, "exit_code": 0, "stdout": stdout, "stderr": "",
                        "cleanup_verified": True}

            scope["run"] = run
            scope["finalize_result"] = finalize
            scope["scenario_sandbox_probe"] = lambda *args: None
            try:
                results, halt = builtins(root, "orbit", root, {}, "fixture")
                reached_list = False
            except StopFixture:
                results, halt, reached_list = None, None, True
            task_add = next(row for row in captured
                            if "task" in row["command"] and "add" in row["command"])
            if mode == "wrong-shape":
                assert not reached_list and halt and "task add failed" in halt, (halt, captured)
                assert task_add["outcome"] == "FAIL", task_add
                assert "list" in task_add["stderr"] and "no attribute 'get'" in task_add["stderr"], task_add
                assert task_add in results, (task_add, results)
            else:
                assert reached_list, "a correct task add answer did not pass and proceed"
                assert task_add["outcome"] == "PASS", task_add
                assert task_add["assertions"] == ["task-add-returns-requested-fields"], task_add


def builtin_unwritten_file_self_test(harness, scratch):
    """A candidate that exits 0 without writing a file a builtin snapshots is one
    FAIL row that names the file. The control that compares against that snapshot
    cannot pass, and the sweep keeps its other rows and returns."""
    namespace = runpy.run_path(str(harness))
    builtins = namespace["run_builtins"]
    scope = builtins.__globals__
    identity_controls = {"immutable-machine-id-refused-without-mutation",
                         "immutable-task-prefix-refused-without-mutation",
                         "workspace-scoped-machine-key-refused-without-mutation",
                         "invalid-rename-refused-without-mutation"}
    # The negative controls that compare each withheld file's bytes.
    controls = {"config": {"invalid-setting-refused-without-byte-change"}, "identity": identity_controls,
                "registry": identity_controls, "migration": {"newer-state-refused-without-mutation"}}
    refused_argv = {"not-a-real-mode", "hm_forged", "ZZ", "workspace-scoped", "invalid/name"}
    for withheld in (None, *controls):
        with fixture_repo(scratch, "unwritten-file", directories=[]) as root:
            orbit_root, work = root / "home/.orbit", root / "workspace"
            # Each snapshot file the candidate writes, and the scenario that reads it.
            written = {
                "config": (work / ".orbit/config.toml", "config-transaction"),
                "identity": (orbit_root / "config.toml", "machine-identity-transaction"),
                "registry": (orbit_root / "workspaces.json", "machine-identity-transaction"),
                "migration": (root / "migration-root/config.toml", "migration-lifecycle"),
            }

            def run(argv, **kwargs):
                # Every command answers. The candidate's files appear with the first
                # command, except the one this round withholds. Refusals exit 1.
                for name, (path, _) in written.items():
                    if name != withheld and not path.exists():
                        path.parent.mkdir(parents=True, exist_ok=True)
                        path.write_text("candidate-written\n")
                refused = bool(refused_argv.intersection(argv)) or (
                    "migrate" in argv and "--dry-run" in argv)
                stdout = "{}"
                if "task" in argv and "add" in argv:
                    stdout = json.dumps({"id": "QAF-1", "title": "QA behavioral fixture"})
                return {"command": argv, "exit_code": 1 if refused else 0, "stdout": stdout,
                        "stderr": "newer migration state" if refused else "", "cleanup_verified": True}

            scope["run"] = run
            scope["scenario_sandbox_probe"] = lambda *args: None
            results, halt = builtins(root, "orbit", root, {}, "fixture")
            unreadable = [row for row in results if "missing or unreadable" in row.get("stderr", "")]
            passed = {name for row in results if row["outcome"] == "PASS" for name in row["assertions"]}
            assert halt is None and any(row["scenario"] == "dashboard-api-boundary" for row in results), (
                withheld, halt, [row["scenario"] for row in results])
            if withheld is None:
                # Every file present: no snapshot row, and each byte control passes on real bytes.
                assert not unreadable and set().union(*controls.values()) <= passed, (
                    withheld, unreadable, passed)
            else:
                path, scenario = written[withheld]
                assert len(unreadable) == 1 and unreadable[0]["outcome"] == "FAIL", (withheld, unreadable)
                assert unreadable[0]["scenario"] == scenario and str(path) in unreadable[0]["stderr"], (
                    withheld, unreadable)
                assert not controls[withheld] & passed, (withheld, passed)


def discovery_cleanup_self_test(harness, scratch):
    qa = load_harness(harness, "qa_discovery_control")
    inventory = {"scenarios": [{"id": "fixture", "capability": "local",
                                "command": ["cargo", "test", "-p", "fixture", "--test", "boundary"],
                                "required_tests": ["fixture::case"]}]}
    with tempfile.TemporaryDirectory(prefix="qa-discovery-control-", dir=scratch) as tmp:
        for target in ("metadata", "listing", "help"):
            qa._LOCAL_COMMAND_CLEANUP.clear()
            output, diagnostics = io.StringIO(), io.StringIO()
            def fake_run(argv, **kwargs):
                kind = "metadata" if "metadata" in argv else "listing" if "--list" in argv else "help"
                text = (json.dumps({"packages": [{"name": "fixture", "targets": [{"name": "boundary", "kind": ["test"]}]}]})
                        if kind == "metadata" else "fixture::case: test\n" if kind == "listing" else "Usage: orbit fixture\n")
                return {"command": argv, "exit_code": 0, "stdout": text, "stderr": "",
                        "output_truncated": False, "cleanup_verified": kind != target}
            with overridden(qa, "run", fake_run), mock.patch.object(tempfile, "tempdir", tmp), \
                 contextlib.redirect_stdout(output), contextlib.redirect_stderr(diagnostics):
                if target == "help":
                    try:
                        with qa.discovery_scratch("qa-control-") as cwd:
                            qa.cli_command_paths("orbit", {"fixture"}, Path(cwd), {})
                    except ValueError:
                        pass
                    else:
                        raise AssertionError("unverified CLI help accepted")
                else:
                    errors = qa.cargo_inventory_errors(Path(tmp), inventory, list_cases=True)
                    assert errors, target
            assert "retained" in diagnostics.getvalue(), (target, diagnostics.getvalue())
            assert list(Path(tmp).glob("orbit-qa-*" if target != "help" else "qa-control-*")), target
            assert "selected_tests" not in output.getvalue(), (target, output.getvalue())

        # A refused probe lets metadata be judged on its output when unreadable
        # observation is its only cleanup defect. The scratch is still kept.
        unobserved = {"exit_code": 0, "stderr": "", "cleanup_verified": False, "observation_complete": False,
                      "open_descendants": 0, "detached_workers": [],
                      "stdout": json.dumps({"packages": [{"name": "fixture", "targets": [
                          {"name": "boundary", "kind": ["test"]}]}]})}
        for change, refused, accepted in [
            ({}, True, True), ({}, False, False), ({"exit_code": 1}, True, False),
            ({"observation_complete": True}, True, False), ({"observation_complete": None}, True, False),
            ({"open_descendants": 1}, True, False), ({"detached_workers": [{"exited": False}]}, True, False),
            ({"stdout": ""}, True, False), ({"output_truncated": True}, True, False),
        ]:
            qa._LOCAL_COMMAND_CLEANUP.clear()
            diagnostics = io.StringIO()
            with overridden(qa, "run", lambda argv, **kwargs: {**unobserved, **change, "command": argv}), \
                 mock.patch.object(tempfile, "tempdir", tmp), contextlib.redirect_stderr(diagnostics):
                errors = qa.cargo_inventory_errors(Path(tmp), inventory, observation_refused=refused)
            assert (not errors) is accepted, (change, refused, errors)
            assert "retained" in diagnostics.getvalue(), (change, diagnostics.getvalue())


FIXTURE_PID = 10_000_001  # Above every host's process ID range.


def fake_darwin_proc(source, processes, listing="complete"):
    """The harness's own libproc table source over a scripted libproc.

    `processes` maps a PID to its ppid, uid, cwd and the proc_pidinfo flavors
    it refuses (3 full info, 9 working directory, 13 short info)."""
    namespace = {}
    exec(source, namespace)  # noqa: S102 - the harness's constant source

    class Libproc:
        def proc_listpids(self, _kind, _info, buffer, size):
            if buffer is None:
                return -1 if listing == "failed" else 4 * len(processes)
            if listing == "empty":
                return 0
            for index, pid in enumerate(processes):
                buffer[index] = pid
            return size if listing == "truncated" else 4 * len(processes)

        def proc_pidinfo(self, pid, flavor, _argument, buffer, size):
            process = processes.get(pid)
            if process is None or flavor in process.get("refuse", ()):
                ctypes.set_errno(errno.ESRCH if process is None else errno.EPERM)
                return 0
            if flavor == 13:
                struct.pack_into("=IIII", buffer, 0, pid, process["ppid"], pid, 2)
                struct.pack_into("=I", buffer, 36, process["uid"])
            elif flavor == 3:
                struct.pack_into("=I", buffer, 4, 2)
                struct.pack_into("=II", buffer, 16, process["ppid"], process["uid"])
                struct.pack_into("=I", buffer, 100, pid)
                struct.pack_into("=QQ", buffer, 120, 1, 0)
            else:
                cwd = process["cwd"].encode() + b"\0"
                struct.pack_into(f"{len(cwd)}s", buffer, 152, cwd)
            return size

    library = Libproc()
    namespace.update(_libproc_handle=lambda: library, darwin_cmdline=lambda _pid: "fixture",
                     DARWIN_REFUSAL_RETRY_SECONDS=0)
    return namespace


def fixture_process(ppid=1, uid=None, cwd="/", refuse=()):
    return {"ppid": ppid, "uid": os.geteuid() if uid is None else uid, "cwd": cwd, "refuse": set(refuse)}


def load_harness(harness, name="qa_observation_control"):
    spec = importlib.util.spec_from_file_location(name, harness)
    qa = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(qa)
    return qa


@contextlib.contextmanager
def scripted_table(qa, namespace):
    """Read identities from a scripted libproc, on any host."""
    isdir = os.path.isdir
    with overridden(qa, "_DARWIN_PROC", namespace), \
         mock.patch("os.path.isdir", lambda path: path != "/proc" and isdir(path)):
        yield


def planted_probe(harness, scenario):
    """Run the harness's real probe entrypoint against a scripted process table."""
    qa = load_harness(harness)
    processes = {os.getpid(): fixture_process()}
    if scenario == "refused":
        processes[FIXTURE_PID] = fixture_process(refuse={9})
    listing = scenario if scenario in ("failed", "empty", "truncated") else "complete"
    with scripted_table(qa, fake_darwin_proc(qa._DARWIN_PROC_TABLE, processes, listing)):
        qa.main()


def observation_rejection_self_test(harness, scratch):
    """A refused, failed or lost process read stays unknown and signals nothing."""
    qa = load_harness(harness)
    with fixture_repo(scratch, "observation-rejection", directories=[]) as root:
        root = root.resolve()
        stranger = os.geteuid() + 1
        cases = {
            "unrelated": (fixture_process(uid=stranger, refuse={3}), "complete", 0),
            "descendant": (fixture_process(ppid=os.getpid(), uid=stranger, refuse={3}), "complete", 77),
            "own-user-worker": (fixture_process(refuse={3}), "complete", 77),
            "owned-root-cwd": (fixture_process(cwd=str(root), refuse={9}), "complete", 77),
            "failed-listing": (fixture_process(), "failed", 1),
            "empty-listing": (fixture_process(), "empty", 1),
            "truncated-listing": (fixture_process(), "truncated", 1),
        }
        for name, (process, listing, probe_status) in cases.items():
            processes = {os.getpid(): fixture_process(), FIXTURE_PID: process}
            with scripted_table(qa, fake_darwin_proc(qa._DARWIN_PROC_TABLE, processes, listing)), \
                 contextlib.redirect_stderr(io.StringIO()), mock.patch.object(os, "kill") as kill:
                assert qa.probe_process_observation() == probe_status, name
                settlement = qa.settle_detached_workers_under(root, deadline_s=0, kill_grace_s=0)
            clean = probe_status == 0
            assert settlement["observation_complete"] is clean, (name, settlement)
            assert (qa.settlement_unverified_reason(settlement) is None) is clean, (name, settlement)
            assert not kill.called and settlement["workers"] == [], (name, settlement)

        # A worker seen once and then unreadable has not exited.
        processes = {os.getpid(): fixture_process(), FIXTURE_PID: fixture_process(cwd=str(root))}
        real_snapshot = qa._proc_snapshot

        def seen_then_refused():
            table = real_snapshot()
            processes[FIXTURE_PID]["refuse"].add(3)
            return table

        with scripted_table(qa, fake_darwin_proc(qa._DARWIN_PROC_TABLE, processes)), \
             overridden(qa, "_proc_snapshot", seen_then_refused), \
             overridden(qa, "_pidfd_supported", lambda: True), \
             mock.patch.object(os, "pidfd_open", create=True) as pidfd, \
             mock.patch.object(os, "kill") as kill:
            settlement = qa.settle_detached_workers_under(root, deadline_s=0, kill_grace_s=0)
        assert [worker["exited"] for worker in settlement["workers"]] == [False], settlement
        assert settlement["observation_complete"] is False, settlement
        assert not kill.called and not pidfd.called, settlement


# The public --check over two planted cases, so its exit status shows what a
# probe result lets it skip.
GAP_CHECK_DRIVER = '''
import runpy, sys
from pathlib import Path
regression = runpy.run_path(sys.argv[1])
qa, override = regression["load_harness"](sys.argv[2]), regression["override"]
probe, planted = Path(sys.argv[3]), sys.argv[4]

def observing():
    print("observing case ran")
    if planted == "later-refusal":
        raise qa.ProcessObservationUnavailable("later read refused: Operation not permitted")

def other():
    print("other case ran")
    if planted == "other-failure":
        raise AssertionError("planted failure")

qa.platform.system = lambda: "Darwin"
override(qa, "_HARNESS_PATH", probe)
override(qa, "validate_inventory", lambda *_: ([], {"cli": []}))
override(qa, "cargo_inventory_errors", lambda *_, **__: [])
qa.self_test_cases = lambda: [("observing_case", True, observing), ("other_case", False, other)]
sys.argv = [sys.argv[2], "--repo-root", str(Path.cwd()), "--check"]
qa.main()
'''


def observation_gap_self_test(harness, scratch):
    """Only a refused probe skips observation cases, and only --check passes with it."""
    with fixture_repo(scratch, "observation-gap", directories=["scripts/qa"]) as repo:
        repo = repo.resolve()
        write_inventory(repo, {"scenarios": []})
        driver = repo / "gap-driver.py"
        driver.write_text(GAP_CHECK_DRIVER)
        probes = {}
        for scenario in ("healthy", "refused", "failed", "empty", "truncated"):
            probes[scenario] = repo / f"probe-{scenario}.py"
            probes[scenario].write_text(
                "import runpy\n"
                f"runpy.run_path({str(Path(__file__).resolve())!r})['planted_probe']"
                f"({str(harness)!r}, {scenario!r})\n")

        def check(scenario, planted="none"):
            return run_child([sys.executable, str(driver), str(Path(__file__).resolve()), str(harness),
                              str(probes[scenario]), planted], repo)

        child = check("refused")
        assert child.returncode == 0, (child.stdout, child.stderr)
        for expected in ("NOT_RUN observing_case", "NOT_RUN process observation probe",
                         f"{probes['refused']} --probe-process-observation",
                         f"working directory for process {FIXTURE_PID} failed: Operation not permitted",
                         "other case ran", "1 process-observation cases NOT_RUN"):
            assert expected in child.stdout, (expected, child.stdout)
        assert "observing case ran" not in child.stdout, child.stdout
        assert check("refused", "other-failure").returncode == 1
        for scenario in ("healthy", "failed", "empty", "truncated"):
            child = check(scenario)
            assert child.returncode == 0 and "observing case ran" in child.stdout, (scenario, child.stdout)
            assert "NOT_RUN" not in child.stdout, (scenario, child.stdout)
        assert check("healthy", "later-refusal").returncode == 1

        # A sweep never passes with the gap, even with nothing else missing.
        # A refused probe is a capability gap; a failed probe is not: it
        # stays INCOMPLETE with its evidence in process_observation_probe
        # and findings, naming no missing capability.
        entrypoint = sweep_entrypoint(repo, harness)
        entrypoint.write_text(entrypoint.read_text().replace(
            "qa.main()", "qa.platform.system = lambda: 'Darwin'\n"
            "override(qa, '_HARNESS_PATH', Path(__import__('os').environ['QA_PLANTED_PROBE']))\nqa.main()"))
        binary = shell_orbit(repo / "orbit")
        for scenario in ("healthy", "refused", "failed", "empty", "truncated"):
            output = repo / f".orbit/tmp/{scenario}.json"
            child = run_child([sys.executable, str(entrypoint), "--orbit-bin", str(binary), "--output", str(output)],
                              repo, {**os.environ, "QA_PLANTED_PROBE": str(probes[scenario])})
            assert child.returncode == 0, (scenario, child.stdout, child.stderr)
            report = json.loads(output.read_text())
            gaps = [gap for gap in report["capability_gaps"] if gap["scenario"] == "process-observation"]
            probe = report["process_observation_probe"]
            findings = [finding for finding in report["findings"]
                        if finding.startswith("process-observation: preflight")]
            if scenario == "healthy":
                assert report["decision"] == "PASS" and not gaps and probe is None, report
                assert not findings, report
                continue
            assert report["decision"] == "INCOMPLETE" and len(findings) == 1, report
            assert probe["command"][-1] == "--probe-process-observation", probe
            assert probe["stderr"].strip() and probe["stderr"].strip() in findings[0], report
            if scenario == "refused":
                assert len(gaps) == 1, report
                assert gaps[0]["capability_probe"] == probe, gaps
                assert probe["outcome"] == "NOT_RUN" and probe["exit_code"] == 77, probe
                assert "Operation not permitted" in probe["stderr"], probe
                assert gaps[0]["missing_capabilities"][0] in report["findings"], report
                assert findings[0].startswith("process-observation: preflight NOT_RUN:"), report
            else:
                assert not gaps, report
                assert probe["outcome"] == "FAIL" and probe["exit_code"] == 1, probe
                assert findings[0].startswith("process-observation: preflight FAIL:"), report


def self_test_cases():
    """Every regression as (name, needs process observation, case).

    A case needs observation when it asserts verified cleanup of a real
    supervised command, or reads the live process table."""
    harness = Path(os.environ.get("QA_SWEEP_HARNESS_UNDER_TEST", Path(__file__).with_name("test-qa-full-sweep.py"))).resolve()
    def case(function, needs_observation, **options):
        name = "_".join([function.__name__, *options])
        return name, needs_observation, lambda: function(harness, SCRATCH_ROOT, **options)

    return [
        case(discovery_cleanup_self_test, False),
        case(builtin_readback_self_test, False),
        case(builtin_wrong_shape_self_test, False),
        case(builtin_unwritten_file_self_test, False),
        case(observation_rejection_self_test, False),
        case(observation_gap_self_test, False),
        case(report_output_self_test, False),
        case(managed_asset_manifest_self_test, False),
        case(candidate_build_report_self_test, True),
        case(native_emitter_cleanup_self_test, False),
        case(native_required_rows_self_test, False),
        case(native_recorder_prefix_self_test, True),
        case(process_observation_denial_self_test, True),
        case(darwin_process_observation_self_test, True),
        case(dashboard_builtin_self_test, True),
        case(website_install_redaction_self_test, True),
        case(retired_cases_orphan_proof_self_test, True),
        case(source_identity_self_test, True),
        case(scratch_cleanup_race_self_test, True),
        case(auxiliary_cleanup_self_test, True),
        case(builtin_refusal_self_test, True),
        case(builtin_refusal_self_test, True, wire=True),
        case(builtin_refusal_self_test, True, nested=True),
        case(evidence_regression_self_test, True),
    ]


def evidence_regression_self_test(harness, scratch):
    """Drive the public sweep and recorder through every evidence outcome."""
    layout = (*SWEEP_DIRECTORIES, "scripts/ci", "browsers", "website", ".github/workflows")
    skip = "SKIP: sandbox-exec cannot apply a profile: "
    orbit_body = ("import sys\nif 'init' in sys.argv:\n"
                  f"    print('{skip}init refused', file=sys.stderr)\n"
                  "    raise SystemExit(1)\n" + FAKE_ORBIT)
    npm_body = ("import sys\nprint('prepared')\nif 'ci' in sys.argv:\n"
                f"    print('{skip}preparation refused', file=sys.stderr)\n")
    with fixture_repo(scratch, "evidence-regression", harness, layout,
                      cargo=CARGO, orbit=orbit_body, npm=npm_body, git=FAKE_GIT) as repo:
        driver = repo / "driver.py"
        driver.write_text("PROC_DENIAL = " + repr(PROC_DENIAL) + "\n" + DRIVER)
        (repo / "website/package.json").write_text('{}')
        (repo / "CHANGELOG.md").write_text('fixture changelog')
        browser = repo / "browser.py"
        browser.write_text(BROWSER)
        module = repo / "module.js"
        module.write_text("fixture browser module")
        listing = repo / "scripts/ci/check-ci-macos.sh"
        listing.write_text("#!/bin/sh\nprintf 'check-ci-macos: matched 2 tests\\n'\n")
        listing.chmod(0o755)
        command = BOUNDARY_COMMAND
        rust = BOUNDARY_SCENARIO
        native = {"id": "macos-platform", "required": True, "capability": "macos", "kind": "command",
                  "command": ["./scripts/ci/check-ci-macos.sh"],
                  "assertions": ["macos-required-workflow-is-current", "macos-check-ran-on-matching-revision"]}
        browsers = [{"id": name, "required": True, "capability": "browser", "kind": "command",
                     "command": [sys.executable, str(browser), name, "{evidence_dir}", "{playwright_module}"],
                     "assertions": [name]} for name in ["first", "second"]]
        report_path = repo / ".orbit/tmp/report.json"
        row = scenario_row

        def sweep(scenarios, mode, extra=()):
            write_inventory(repo, {"scenarios": scenarios})
            set_mode(repo, mode)
            if mode.startswith("hosted") or mode.startswith("native-"):
                workflow = repo / ".github/workflows/ci-macos.yml"
                workflow.write_text("python3 scripts/qa/test-qa-full-sweep.py --record-native-command "
                                    + " ".join(command) + "\n")
                execution = {
                    "command": command,
                    "executed_command": [*command, "--", "--show-output"] if "--" not in command else command,
                    "source_revision": "a" * 40, "source_status": [], "source_stable": True, "exit_code": 0,
                    "cleanup_verified": True, "stdout": one_test_suite("boundary::contracts"),
                    "stderr": "     Running tests/boundary.rs (target/debug/deps/boundary-fixture)\n"}
                if mode.startswith("native-"):
                    execution.update(json.loads((repo / "transcript.json").read_text()))
                if mode == "hosted-skip":
                    execution["stderr"] = "DEFERRED: ps denied: Operation not permitted"
                if mode == "hosted-listing":
                    execution["stdout"] = "boundary::contracts: test\n1 test, 0 benchmarks"
                identified = [listing, repo / "scripts/qa/qa-full-sweep-inventory.json",
                              repo / "scripts/qa/test-qa-full-sweep.py", workflow,
                              *sorted((repo / "scripts/qa/full_sweep").glob("*.py"))]
                hosted = {
                    "schema_version": 1, "evidence_type": "orbit-macos-platform", "platform": "macos",
                    "source_revision": "a" * 40, "command": native["command"], "outcome": "PASS",
                    "assertions": native["assertions"], "execution": [execution],
                    "producer": {"system": "github-actions", "repository": "fixture/orbit", "run_id": "123",
                                 "run_attempt": "1", "workflow_sha": "b" * 40,
                                 "workflow_ref": "fixture/orbit/.github/workflows/ci-macos.yml@refs/heads/agent-main"},
                    "source_identity": {str(path.relative_to(repo)): hashlib.sha256(path.read_bytes()).hexdigest()
                                        for path in identified}}
                evidence = repo / ".orbit/tmp/hosted.json"
                evidence.write_text(json.dumps(hosted))
                extra = [*extra, "--platform-evidence", str(evidence)]
            # The report path is fixed across cases: a crashed run must not leave
            # the previous case's report to satisfy this case's assertions.
            report_path.unlink(missing_ok=True)
            child = run_driver(driver, harness, repo, "--run-commands", *extra)
            assert child.returncode in (0, 1) and report_path.is_file(), (
                f"sweep did not produce a report (exit {child.returncode}): {child.stdout}\n{child.stderr}")
            return json.loads(report_path.read_text())

        def record(records):
            return record_native([sys.executable, str(driver), str(harness), str(repo)],
                                 repo / f".orbit/tmp/{records}", command, repo, fixture_env(repo))

        def native_claimed(report):
            """The certificate validated, yet earned no credit here.

            The sweep cannot authenticate where a certificate came from, so a
            valid import is a NOT_RUN claim bound to the certificate's digest,
            and the one remaining finding is that claim. Only the readiness
            adapter credits it, from owner artifact authority."""
            claim = [result for result in report["results"] if result["scenario"] == "macos-platform"]
            return (len(claim) == 1 and claim[0].get("evidence_type") == "native-certificate-claim"
                    and claim[0]["outcome"] == "NOT_RUN" and claim[0]["assertions"] == []
                    and claim[0]["certificate_assertions"] == native["assertions"]
                    and len(claim[0]["native_certificate_sha256"]) == 64
                    and report["decision"] == "INCOMPLETE"
                    and report["findings"] == ["macos-platform: unrun evidence"]
                    and report["finding_records"] == [{
                        "scenario": "macos-platform", "kind": "unrun-evidence",
                        "finding": "macos-platform: unrun evidence"}])

        def native_unrun(report):
            result = row(report, "macos-platform")
            assert result["outcome"] == "NOT_RUN" and not result["assertions"], report

        # Wrong-shaped but valid JSON must settle scratch and produce a refusal report.
        malformed_path = repo / ".orbit/tmp/malformed.json"
        current = {"schema_version": 2, "candidate": {"id": "fixture-candidate"}}
        for malformed in [[], {"schema_version": 2, "candidate": []}, {**current, "results": [[]]},
                          {**current, "browser": [], "results": [{"scenario": "first", "outcome": "PASS"}]}]:
            malformed_path.write_text(json.dumps(malformed))
            report = sweep([*browsers], "complete", ["--platform-evidence", str(malformed_path)])
            refusal = row(report, "platform-evidence-import")
            assert refusal["outcome"] == "FAIL" and str(malformed_path) in refusal["stderr"], refusal
            assert report["scratch_cleanup"]["retained"] is False, report["scratch_cleanup"]
            assert not Path(report["scratch_cleanup"]["root"]).exists(), report["scratch_cleanup"]

        native_unrun(sweep([native], "complete"))
        report = sweep([rust], "complete")
        assert report["decision"] == "PASS" and row(report, "rust")["passing_rows"] == ["original_boundary"], report

        # An exit-zero local command with unverified cleanup must not earn
        # sign-off through the public --run-commands route. The driver runs
        # the real bounded command, then injects cleanup_verified=False as
        # the supervisor observation; raw evidence stays on the row.
        local_started = time.perf_counter()
        stdout, stderr = "local-command stdout\n", "local-command stderr\n"
        notice = skip + "Operation not permitted"
        printing = ("import sys; print('local-command stdout'); "
                    "print('local-command stderr', file=sys.stderr)")
        local = {"id": "local-command", "required": True, "capability": "local", "kind": "command",
                 "command": [sys.executable, "-c", printing], "assertions": ["local-command-ran"]}
        noticed = {**local, "command": [sys.executable, "-c", printing + f"; print({notice!r}, file=sys.stderr)"]}
        refused = {"exit_code": 0, "cleanup_verified": False, "assertions": []}
        # (scenario, mode, outcome, row fields, scratch root retained or unchecked)
        for scenario, mode, outcome, fields, retained in [
            (local, "complete", "PASS", {"exit_code": 0, "cleanup_verified": True, "stdout": stdout,
                                         "stderr": stderr, "assertions": ["local-command-ran"]}, False),
            (local, "local-supervisor-lost", "FAIL",
             {"exit_code": None, "cleanup_verified": False, "open_descendants": None, "detached_workers": None}, True),
            # A refused process table proves no clean root: the command row
            # fails closed and main() keeps the scratch root.
            (local, "local-scan-denied", "FAIL", {"exit_code": 0, "cleanup_verified": False}, True),
            (local, "local-cleanup-unverified", "FAIL", {**refused, "stdout": stdout, "stderr": stderr}, True),
            # Cleanup refusal wins over a capability notice: still FAIL, never
            # PASS or NOT_RUN, with the notice retained as a capability gap.
            (noticed, "local-cleanup-unverified", "FAIL", {**refused, "stdout": stdout}, None),
            # The notice alone, with verified cleanup, remains NOT_RUN.
            (noticed, "complete", "NOT_RUN", {"exit_code": 0, "cleanup_verified": True, "assertions": []}, None),
        ]:
            if mode == "local-scan-denied" and not os.path.isdir("/proc"):
                continue
            report = sweep([scenario], mode)
            context = (mode, outcome, report)
            result = verdict(report, "local-command", outcome, context,
                             "PASS" if outcome == "PASS" else "INCOMPLETE")
            expect(result, context, **fields)
            if scenario is noticed:
                assert notice in result["missing_capabilities"], context
                assert "local-command stderr" in result["stderr"] and notice in result["stderr"], context
            if retained is None:
                continue
            cleanup = report["scratch_cleanup"]
            expect(cleanup, context, retained=retained)
            assert Path(cleanup["root"]).is_dir() if retained else not Path(cleanup["root"]).exists(), context
            if mode == "local-scan-denied":
                assert "observation incomplete" in result["stderr"], context
                assert cleanup["observation_complete"] is False, context
                assert "observation incomplete" in cleanup["warning"], context
        print(f"qa local-command cleanup rows: {time.perf_counter() - local_started:.3f}s", flush=True)

        for mode in ["seatbelt", "ps"]:
            result = verdict(sweep([rust], mode), "rust", "NOT_RUN", mode)
            assert result["missing_capabilities"] and not result["assertions"], (mode, result)
            assert result["exit_code"] == 0, (mode, result)
        for mode, fields, stdout_parts, stderr_part in [
            ("nonzero-notice", {"exit_code": 101},
             ["test boundary::contracts ... FAILED", "test result: FAILED. 0 passed; 1 failed;"], ""),
            ("suite-notice", {"exit_code": 0},
             ["test boundary::contracts ... FAILED"], "cargo test reported failing outer tests"),
            ("truncated-notice", {"exit_code": 0, "output_truncated": True}, [], "command output was truncated"),
        ]:
            result = verdict(sweep([rust], mode), "rust", "FAIL", mode)
            assert result["missing_capabilities"] and not result["assertions"], (mode, result)
            assert notice in result["missing_capabilities"] and notice in result["stderr"], (mode, result)
            expect(result, mode, **fields)
            assert all(part in result["stdout"] for part in stdout_parts), (mode, result)
            assert stderr_part in result["stderr"], (mode, result)
        verdict(sweep([rust], "missing-row"), "rust", "FAIL", "missing-row")
        verdict(sweep([rust], "stale"), "inventory-guard", "FAIL", "stale")
        native_unrun(sweep([native], "complete"))
        builtin = {"id": "isolated-cli-lifecycle", "required": True, "kind": "builtin", "capability": "local",
                   "assertions": ["global-init-persists-isolated-root"]}
        report = sweep([builtin], "builtin-skip", ["--build-candidate"])
        builtin_row = verdict(report, "isolated-cli-lifecycle", "FAIL", "builtin-skip")
        assert builtin_row["exit_code"] == 1 and builtin_row["missing_capabilities"], builtin_row
        assert skip + "init refused" in builtin_row["stderr"], builtin_row
        website = {"id": "website-build", "required": True, "kind": "command", "capability": "website-build",
                   "command": ["npm", "--prefix", "website", "run", "build"], "assertions": ["website-built"]}
        report = sweep([website], "website-preparation-skip", ["--website-build"])
        verdict(report, "website-build", "NOT_RUN", "website-preparation-skip")
        report = sweep([native], "hosted-complete")
        # A well-formed certificate with invented producer fields and copied
        # source hashes earns no import credit; it stays a digest-bound claim.
        assert native_claimed(report), report
        hosted_bytes = (repo / ".orbit/tmp/hosted.json").read_bytes()
        digest = row(report, "macos-platform")["native_certificate_sha256"]
        assert digest == hashlib.sha256(hosted_bytes).hexdigest(), report
        for mode in ["hosted-skip", "hosted-listing"]:
            report = sweep([native], mode)
            # Rejected evidence earns no credit: the certificate stays unclaimed
            # and the import row fails (a valid one would be a digest-bound claim).
            assert report["decision"] == "INCOMPLETE" and not native_claimed(report), (mode, report)
            assert row(report, "platform-evidence-import")["outcome"] == "FAIL", (mode, report)

        # Capture a real subprocess through the workflow recorder CLI. The
        # fixture Cargo/Git executables provide deterministic host adapters.
        set_mode(repo, "complete")
        child, recorded = record("native-records")
        assert child.returncode == 0, child.stderr
        assert recorded["command"] == command and recorded["source_revision"] == "a" * 40, recorded
        assert recorded["stdout"].splitlines()[-1].startswith("test result: ok. 1 passed;"), recorded

        # Retain and replay the successful hosted command's full test_env
        # stdout, including the failed child and the parent's refusal checks.
        actual = json.loads((Path(__file__).parents[1] / "fixtures/qa-native-test-env.json").read_text())
        test_env = ["cargo", "test", "--no-fail-fast", "-p", "orbit-common", "--test", "test_env", "--locked"]
        package = ["cargo", "test", "-p", "orbit-common", "--locked"]
        out, err = actual["stdout"], actual["stderr"]
        outer = "reexec_guard_rejects_missing_ignored_and_failed_children"
        before, table = out.replace(f"test {outer} ... ok", f"test {outer} ... FAILED").rsplit("successes:\n", 1)
        table = table.replace(f"    {outer}\n", "").replace(
            "test result: ok. 11 passed; 0 failed; 6 ignored;",
            f"failures:\n    {outer}\n\ntest result: FAILED. 10 passed; 1 failed; 6 ignored;")

        def with_earlier(result):
            return {"stdout": one_test_suite("earlier", result) + out,
                    "stderr": "     Running tests/earlier.rs (target/debug/deps/earlier)\n" + err}

        accepted = ["success", "multiple-success", "nocapture", "directory-target"]
        # mode: (recorded command, fields that differ from the successful hosted capture)
        for mode, (command, changes) in {
            "success": (test_env, {}),
            "multiple-success": (package, with_earlier("ok")),
            "nocapture": ([*test_env, "--", "--nocapture"],
                          {"executed_command": [*test_env, "--", "--show-output"]}),
            "directory-target": (test_env, {"stderr": err.replace("tests/test_env.rs", "tests/test_env/main.rs")}),
            "outer-failure": (test_env, {"stdout": before + "successes:\n" + table}),
            "early-target-failure": (package, with_earlier("FAILED")),
            "nonzero": (test_env, {"exit_code": 101}),
            "missing-target": (test_env, {"stderr": ""}),
            "wrong-target": (test_env, {"stderr": err.replace("tests/test_env.rs", "tests/unrelated.rs")
                                        .replace("/test_env-", "/unrelated-")}),
            "extra-target": (test_env, {"stderr": err + "     Running tests/unreported.rs "
                                                        "(target/debug/deps/unreported)\n"}),
            "zero": (test_env, {"stdout": "running 0 tests\n" + suite_summary(0)}),
            "incomplete-rows": (test_env, {"stdout": out.replace(
                "test inherited_authority_is_removed_from_a_child_command ... ok\n", "")}),
            "child-only": (test_env, {"stdout": out.rsplit("test result: ok. 11 passed;", 1)[0]}),
            "ambiguous": (test_env, {"stdout": "running 1 test\n" + one_test_suite("unrelated")}),
            "truncated": (test_env, {"output_truncated": True}),
            "seatbelt": (test_env, {"stdout": out + skip + "actual refusal\n"}),
            "ps": (test_env, {"stderr": err + "DEFERRED: ps denied: Operation not permitted\n"}),
            "unstable": (test_env, {"source_stable": False}),
            "wrong-revision": (test_env, {"source_revision": "c" * 40}),
            "missing-status": (test_env, {"exit_code": None, "outcome": "FAIL"}),
            "unverified-cleanup": (test_env, {
                "cleanup_verified": False,
                "stderr": err + "detached worker settlement failed: fixture settlement refusal"}),
        }.items():
            execution = {"stdout": out, "stderr": err, "exit_code": 0,
                         "executed_command": [*command, "--", "--show-output"], **changes}
            (repo / "transcript.json").write_text(json.dumps(execution))
            # Run the public recorder first; feed its actual retained command
            # bytes to the public platform import, which shares emitter rules.
            set_mode(repo, f"native-{mode}")
            _, recorded = record(f"native-{mode}")
            assert recorded["stdout"] == execution["stdout"], (mode, recorded)
            # Adapt only fields whose negative control concerns the emitter's
            # completeness/identity, rather than recorder subprocess behavior.
            for key in ["output_truncated", "source_stable", "source_revision", "cleanup_verified"]:
                if key in execution:
                    recorded[key] = execution[key]
            if mode == "missing-status":
                recorded.update(exit_code=None, outcome="FAIL")
            if mode == "unverified-cleanup":
                recorded["stderr"] = execution["stderr"]
            (repo / "transcript.json").write_text(json.dumps(recorded))
            report = sweep([native], f"native-{mode}")
            assert native_claimed(report) == (mode in accepted), (mode, report)
            if mode == "unverified-cleanup":
                assert "cleanup was not verified" in row(report, "platform-evidence-import")["stderr"], (mode, report)
                assert recorded["exit_code"] == 0 and recorded["stdout"], recorded
            if mode in ["outer-failure", "early-target-failure"]:
                assert "failing outer tests" in row(report, "platform-evidence-import")["stderr"], (mode, report)
            if mode in accepted:
                retained = row(report, "macos-platform")["native_evidence"]["execution"][0]
                assert "test result: FAILED. 0 passed; 1 failed;" in retained["stdout"], (mode, retained)
                several = mode == "multiple-success"
                counts = {"passed": 12 if several else 11, "failed": 0, "ignored": 6, "suites": 2 if several else 1}
                assert retained["test_counts"] == counts, (mode, retained)
                assert outer in retained["passing_tests"], (mode, retained)

        forwarded = actual["forwarded_output"]
        command = forwarded["command"]
        owner = "baseline_hold_tick::a_hold_check_runs_off_the_tick_and_ticks_meanwhile_fire_routines_and_auto_tasks_scenarios"
        framed = forwarded["stdout"]
        begin, end = "qa-child-output-begin: ", "qa-child-output-end: "
        for mode, output in {
            "complete": framed,
            "unframed": forwarded["unframed_stdout"],
            "unowned": framed.replace(begin + owner, begin + "unrelated").replace(end + owner, end + "unrelated"),
            "missing-end": framed.rsplit("qa-child-output-end:", 1)[0],
            "wrong-end": framed.replace(end + owner, end + "unrelated"),
            "notice": framed.replace(begin + owner, begin + owner + "\n" + skip + "real child refusal"),
        }.items():
            (repo / "transcript.json").write_text(json.dumps(
                {"stdout": output, "stderr": forwarded["stderr"], "exit_code": 0, "executed_command": command}))
            report = sweep([native], "native-forwarded-" + mode)
            assert native_claimed(report) == (mode == "complete"), (mode, report)
            if mode == "complete":
                retained = row(report, "macos-platform")["native_evidence"]["execution"][0]
                assert retained["test_counts"] == {"passed": 1, "failed": 0, "ignored": 0, "suites": 1}, retained
                assert retained["stdout"] == framed, retained

        command = BOUNDARY_COMMAND
        # Compile once, then capture actual libtest bytes with one and two
        # threads. Replay through both the public recorder/import and sweep.
        source = repo / "frames.rs"
        source.write_text(LIBTEST_FRAMES)
        binary = repo / "frames"
        compiled = run_child(["rustc", "--test", str(source), "-o", str(binary)], None)
        assert compiled.returncode == 0, compiled.stderr
        owned, unrelated = "boundary::contracts", "unrelated"
        for threads in [1, 2]:
            captures = {}
            for failure in [False, True]:
                env = {key: value for key, value in os.environ.items()
                       if key not in ["QA_FRAME_CHILD", "QA_FRAME_FAIL"]}
                env["RUST_TEST_THREADS"] = str(threads)
                if failure:
                    env["QA_FRAME_FAIL"] = "1"
                child = run_child([str(binary), "--show-output"], None, env)
                assert child.returncode == (101 if failure else 0), child.stderr
                assert (f"test {owned} ... qa-child-output-begin:" in child.stdout) == (threads == 1), child.stdout
                captures[failure] = child
            for mode in ["complete", "outer-failure", "wrong-owner", "missing-end", "wrong-end",
                         "missing-outer-row", "missing-row", "notice", "truncated", "unstable"]:
                child = captures[mode == "outer-failure"]
                output = child.stdout
                errors = "     Running tests/boundary.rs (target/debug/deps/boundary-fixture)\n" + child.stderr
                # Remove only the final outer completion, keeping child results intact.
                completion = "ok\n" if threads == 1 else f"test {owned} ... ok\n"
                head, found, tail = output.rpartition(completion)
                assert found or mode != "missing-outer-row", (threads, output)
                changes = {
                    "wrong-owner": {"stdout": output.replace(f"output-begin: {owned}", f"output-begin: {unrelated}")
                                    .replace(f"output-end: {owned}", f"output-end: {unrelated}")},
                    "missing-end": {"stdout": output.replace(end + owned, "")},
                    "wrong-end": {"stdout": output.replace(f"output-end: {owned}", f"output-end: {unrelated}")},
                    "missing-outer-row": {"stdout": head + tail},
                    "missing-row": {"stderr": errors.replace("qa-scenario-pass: original_boundary\n", "")},
                    "notice": {"stdout": output.replace(begin + owned, f"{begin}{owned}\n{skip}real child refusal")},
                    "truncated": {"output_truncated": True},
                    "unstable": {"source_stable": False},
                }.get(mode, {})
                # Even a claimed zero exit must not hide a real failed outer test.
                execution = {"stdout": output, "stderr": errors, "exit_code": 0,
                             "executed_command": command, **changes}
                (repo / "transcript.json").write_text(json.dumps(execution))
                set_mode(repo, "native-libtest")
                recorded_child, recorded = record(f"libtest-{threads}-{mode}")
                assert recorded["stdout"] == execution["stdout"], (threads, mode, recorded)
                assert recorded["stderr"] == execution["stderr"], (threads, mode, recorded)
                for key in ["output_truncated", "source_stable"]:
                    if key in execution:
                        recorded[key] = execution[key]
                (repo / "transcript.json").write_text(json.dumps(recorded))
                report = sweep([rust, native], "native-libtest")
                assert native_claimed(report) == (mode == "complete"), (threads, mode, report)
                if mode == "complete":
                    assert recorded_child.returncode == 0, recorded_child.stderr
                    retained = row(report, "macos-platform")["native_evidence"]["execution"][0]
                    assert retained["stdout"] == child.stdout, retained
                    assert retained["passing_tests"] == [owned], retained
                    assert retained["outer_suites"][0]["child_owners"] == [owned], retained
                    assert retained["test_counts"] == {"passed": 1, "failed": 0, "ignored": 0, "suites": 1}, retained
                    assert row(report, "rust")["stdout"] == child.stdout, report
                    assert row(report, "rust")["passing_rows"] == ["original_boundary"], report

        browser_args = ["--playwright-module", str(module), "--playwright-browsers-path", str(repo / "browsers")]
        report = sweep(browsers, "complete", browser_args)
        assert report["decision"] == "PASS", report
        directories = [row(report, name)["retained_evidence"]["directory"] for name in ["first", "second"]]
        assert len(set(directories)) == 2, directories
        for name in ["first", "second"]:
            result = row(report, name)
            for item in result["retained_evidence"]["files"]:
                path = Path(result["retained_evidence"]["directory"]) / item["path"]
                assert hashlib.sha256(path.read_bytes()).hexdigest() == item["sha256"], result
        # Re-import the unchanged producer report with browser execution disabled.
        # Keep the declared local provenance row: it is emitted even when the
        # external fixture binary has no source-build attestation.
        provenance = {"id": "source-binary-provenance", "required": False,
                      "capability": "local", "kind": "builtin", "assertions": []}
        report = sweep([*browsers, provenance], "complete", browser_args)
        imported_path = repo / ".orbit/tmp/reimport.json"

        def reimport(body, scenarios):
            imported_path.write_text(json.dumps(body))
            return sweep([*scenarios, provenance], "complete", ["--platform-evidence", str(imported_path)])

        replay = reimport(report, browsers)
        assert replay["decision"] == "PASS", replay
        assert all(row(replay, name).get("imported_from") for name in ["first", "second"]), replay
        alterations = {  # mode: edit of the report and its first row
            "candidate": lambda altered, result: altered["candidate"].update(id="stale-candidate"),
            "row-candidate": lambda altered, result: result.update(candidate_id="stale-candidate"),
            "unknown": lambda altered, result: altered["results"].append(
                {**result, "scenario": "undeclared-behavior"}),
            "command": lambda altered, result: result["command"].__setitem__(2, "different-behavior"),
            "module-command": lambda altered, result: result["command"].__setitem__(-1, "different-browser-module"),
            "directory-command": lambda altered, result: result["command"].__setitem__(
                -2, "different-evidence-directory"),
            "assertions": lambda altered, result: result.update(assertions=["different-guarantee"]),
            "missing-manifest": lambda altered, result: result.pop("retained_evidence"),
            "empty-manifest": lambda altered, result: result["retained_evidence"].update(files=[]),
            "missing-bytes": None,  # these two damage the retained bytes on disk
            "tampered-bytes": None,
        }
        for mode, alter in alterations.items():
            altered = copy.deepcopy(report)
            result = row(altered, "first")
            if alter:
                alter(altered, result)
            else:
                retained = result["retained_evidence"]
                target = Path(retained["directory"]) / retained["files"][0]["path"]
                original = target.read_bytes()
                if mode == "missing-bytes":
                    target.unlink()
                else:
                    target.write_text("tampered retained bytes")
            replay = reimport(altered, browsers)
            assert replay["decision"] == "INCOMPLETE", (mode, replay)
            assert not any(item["outcome"] == "PASS" and item["scenario"] == "first"
                           for item in replay["results"]), (mode, replay)
            if not alter:
                target.write_bytes(original)
        # Native schema-v2 rows retain the schema-v1 provenance validation.
        native_report = sweep([native, provenance], "hosted-complete")
        replay = reimport(native_report, [native])
        assert native_claimed(replay) and row(replay, "macos-platform")["imported_from"], replay
        # The claim keeps the original certificate digest, not the report's.
        assert (row(replay, "macos-platform")["native_certificate_sha256"]
                == row(native_report, "macos-platform")["native_certificate_sha256"]), replay
        for mode, alter in {
            "wrong-command": lambda result: result.update(command=["./wrong-command"]),
            "missing-provenance": lambda result: result["native_evidence"]["producer"].update(run_id=""),
            "missing-digest": lambda result: result.pop("native_certificate_sha256"),
            # A report row cannot promote its claim to a PASS.
            "promoted-pass": lambda result: result.update(outcome="PASS", assertions=native["assertions"]),
        }.items():
            altered = copy.deepcopy(native_report)
            alter(row(altered, "macos-platform"))
            replay = reimport(altered, [native])
            assert replay["decision"] == "INCOMPLETE", (mode, replay)
            assert native_claimed(replay) == (mode == "promoted-pass"), (mode, replay)
            if mode != "promoted-pass":
                assert row(replay, "platform-evidence-import")["outcome"] == "FAIL", (mode, replay)
        for mode in ["overwrite", "missing"]:
            report = sweep(browsers, mode, browser_args)
            assert report["decision"] == "INCOMPLETE", (mode, report)
            assert row(report, "first")["retained_evidence_error"], (mode, report)
        report = sweep(browsers, "seatbelt", browser_args)
        assert all(row(report, name)["outcome"] == "NOT_RUN" for name in ["first", "second"]), report
        # Repeated invocations also retain earlier report bytes.
        assert all(Path(directory).is_dir() for directory in directories), directories

        # UX measurement selection: a Node exit alone is not measurement
        # evidence. Only an executed (not skipped/missing/failed) required
        # browser case earns PASS; absent kit stays NOT_RUN.
        (repo / "ux-fixture.mjs").write_text(
            "import { readFileSync } from 'node:fs';\n"
            "import test from 'node:test';\n"
            "const mode = JSON.parse(readFileSync('mode.json', 'utf8'));\n"
            "test('mock case runs without a browser', () => {});\n"
            "if (mode === 'ux-executed') test('ux browser case executes', () => {});\n"
            "else if (mode === 'ux-skipped') test('ux browser case executes', { skip: true }, () => {});\n"
            "else if (mode === 'ux-missing') test('renamed browser case', () => {});\n"
            "else if (mode === 'ux-failed') test('ux browser case executes', () => "
            "{ throw new Error('genuine failure'); });\n"
            "else if (mode === 'ux-launch-failed') test('ux browser case executes', (t) => "
            "{ t.skip('Chromium launch failed'); });\n"
            "else if (mode === 'ux-truncated') {\n"
            "  test('ux browser case executes', { skip: true }, () => {});\n"
            "  test('large diagnostics', () => console.log('x'.repeat(1_048_576 + 64)));\n"
            "}\n")
        case = "ux browser case executes"
        ux = {"id": "ux-measurement-browser", "required": True, "capability": "browser", "kind": "command",
              "command": ["node", "--test", "--test-reporter=tap", "ux-fixture.mjs"],
              "assertions": ["ux-browser-case-executed"], "required_cases": [case],
              "behavior": ["normal", "failure"]}
        report = sweep([ux], "ux-executed", browser_args)
        ux_row = verdict(report, "ux-measurement-browser", "PASS", "ux-executed", "PASS")
        assert ux_row["executed_cases"] == ["mock case runs without a browser", case], ux_row
        assert ux_row["retained_evidence"]["files"], ux_row
        for mode, outcome, fields, stderr_part in [
            ("ux-skipped", "NOT_RUN", {"skipped_cases": [case]}, ""),
            ("ux-launch-failed", "NOT_RUN", {"skipped_cases": [case]}, ""),
            ("ux-missing", "FAIL", {}, "did not execute the required browser cases"),
            ("ux-failed", "FAIL", {"failed_cases": [case]}, ""),
            ("ux-truncated", "FAIL", {"exit_code": 0, "output_truncated": True}, "command output was truncated"),
        ]:
            ux_row = verdict(sweep([ux], mode, browser_args), "ux-measurement-browser", outcome, mode)
            assert not ux_row["assertions"], (mode, ux_row)
            expect(ux_row, mode, **fields)
            assert stderr_part in ux_row["stderr"], (mode, ux_row)
            if outcome == "NOT_RUN":
                assert ux_row["missing_capabilities"], (mode, ux_row)
            if mode == "ux-failed":
                assert ux_row["exit_code"] != 0, ux_row
        # A capability skip cannot hide a second required case that disappeared.
        report = sweep([{**ux, "required_cases": [case, "absent browser case"]}], "ux-skipped", browser_args)
        ux_row = verdict(report, "ux-measurement-browser", "FAIL", "absent browser case")
        assert ux_row["exit_code"] == 0 and not ux_row["assertions"], ux_row
        assert "did not execute the required browser cases: ['absent browser case']" in ux_row["stderr"], ux_row
        assert ux_row["skipped_cases"] == [case], ux_row
        retained = Path(ux_row["retained_evidence"]["directory"]) / "harness-result.json"
        raw = json.loads(retained.read_text())
        assert raw["exit_code"] == 0 and raw["stdout"] == ux_row["stdout"], raw
        assert f"{case} # SKIP" in raw["stdout"], raw
        verdict(sweep([ux], "ux-executed"), "ux-measurement-browser", "NOT_RUN", "no browser kit")



def builtin_refusal_self_test(harness, scratch, wire=False, cases=None, nested=False):
    """Public main rejects incomplete refusals and fabricated wire/index evidence."""
    with fixture_repo(scratch, "builtin-refusal", harness, cargo=CARGO, git=FAKE_GIT) as repo:
        driver = repo / "driver.py"
        hook = """
from unittest import mock
real_run = qa.run
mode = json.loads((repo / "mode.json").read_text())
def injected_run(argv, **kwargs):
    if mode.startswith("builtin-probe-"):
        capability = ("sandbox-apply" if argv[0] == "/usr/bin/sandbox-exec" else
                      "protected-fixture-write" if len(argv) > 2 and argv[1] == "-c"
                      and "qa-protected-write-" in argv[2] else None)
        if capability and mode != "builtin-probe-native":
            unavailable = mode == "builtin-probe-unavailable"
            return {"command": argv, "exit_code": (71 if capability == "sandbox-apply" else 77) if unavailable else 0,
                    "stdout": json.dumps({"denied": [{"errno": 1}]} if unavailable else {"denied": []}),
                    "stderr": "sandbox_apply: Operation not permitted" if unavailable and capability == "sandbox-apply" else "",
                    "outcome": "FAIL", "cleanup_verified": True}
    refusal = (("task" in argv and "show" in argv and "--workspace" in argv
                and Path(argv[argv.index("--workspace") + 1]).name == "other-workspace")
               or ("config" in argv and "set" in argv
                   and any(value in argv for value in ["not-a-real-mode", "hm_forged", "ZZ",
                                                       "workspace-scoped", "invalid/name"])))
    if refusal:
        if mode == "builtin-timeout":
            return real_run(argv, **{**kwargs, "timeout": 0})
        if mode == "builtin-lost-result":
            with overridden(qa, "_PROCESS_SUPERVISOR",
                            "import os, sys; os.close(int(sys.argv[1]))"):
                return real_run(argv, **kwargs)
        if mode == "builtin-unverified-cleanup":
            with mock.patch("os.killpg", side_effect=PermissionError("fixture cleanup refusal")):
                return real_run(argv, **kwargs)
    return real_run(argv, **kwargs)
override(qa, "run", injected_run)
if mode.startswith("builtin-wire-") and mode != "builtin-wire-valid":
    # A wire row varies only `mcp serve` and `search reindex`, which keep the real
    # supervisor and fixture process. The other fixture CLI commands answer in
    # process; the parent compares their results with the fully supervised valid
    # row's, so main, the validators and the finalizer still see the same inputs.
    import contextlib, io
    fixture_code = compile((repo / "bin/orbit").read_text(), "bin/orbit", "exec")
    def answer_in_process(argv, *, cwd, env, timeout=180, input_text=None):
        if (Path(argv[0]).name != "orbit" or "mcp" in argv
                or ("search" in argv and "reindex" in argv)):
            return injected_run(argv, cwd=cwd, env=env, timeout=timeout, input_text=input_text)
        stdout, stderr = io.StringIO(), io.StringIO()
        exit_code = 0
        with (mock.patch.dict("os.environ", env, clear=True), mock.patch("sys.argv", list(argv)),
              contextlib.chdir(cwd), contextlib.redirect_stdout(stdout),
              contextlib.redirect_stderr(stderr)):
            try:
                exec(fixture_code, {"__name__": "__main__"})
            except SystemExit as stop:
                exit_code = stop.code or 0
        return {"command": argv, "exit_code": exit_code, "stdout": stdout.getvalue(),
                "stderr": stderr.getvalue(), "outcome": "FAIL", "output_truncated": False,
                "cleanup_verified": True, "detached_workers": [], "open_descendants": 0,
                "subreaper": False}
    override(qa, "run", answer_in_process)
"""
        driver.write_text(DRIVER.replace("qa.main()", hook + "\nqa.main()", 1))
        orbit = script(repo / "bin/orbit", r"""
import json, os, sys
from pathlib import Path
args = sys.argv[1:]
mode = json.loads(Path(os.environ["QA_REFUSAL_REPO"]).joinpath("mode.json").read_text())
root = Path(args[args.index("--root") + 1]) if "--root" in args else Path.home() / ".orbit"
work = Path(args[args.index("--workspace") + 1]) if "--workspace" in args else Path.cwd()
refusal = (("task" in args and "show" in args and work.name == "other-workspace")
           or ("config" in args and "set" in args and any(value in args for value in
               ["not-a-real-mode", "hm_forged", "ZZ", "workspace-scoped", "invalid/name"])))
if refusal:
    print("fixture refusal", file=sys.stderr)
    raise SystemExit(0 if mode == "builtin-zero" else 7)
body = {}
if args[:2] == ["mcp", "serve"]:
    [json.loads(line) for line in sys.stdin if line.strip()]  # Consume the request stream.
    task = {"id": "QAF-1", "title": "QA behavioral fixture", "acceptance_criteria": ["fixture round trip"]}
    responses = {
        1: {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}, "resources": {}}},
        2: {"tools": [{"name": "orbit_task_show"}]},
        3: {"structuredContent": {"workspaces": [{"name": "qa-primary"}]}},
        4: {"structuredContent": task},
        5: {"isError": True, "structuredContent": {"code": "not_found", "message": "Task QAF-1 not found"}},
    }
    envelopes = {key: {"jsonrpc": "2.0", "id": key, "result": value} for key, value in responses.items()}
    case = mode.removeprefix("builtin-wire-")
    rpc_error = {"init-error": 1, "task-rpc-error": 4, "cross-rpc-refusal": 5}
    wrong_field = {"wrong-id": "id", "wrong-title": "title", "wrong-criteria": "acceptance_criteria"}
    if case in rpc_error:
        key = rpc_error[case]
        envelopes[key] = {"jsonrpc": "2.0", "id": key, "error": {"code": -32602, "message": "QAF-1 refused"}}
    elif case in wrong_field:
        task[wrong_field[case]] = "wrong QAF-1"
    elif case == "missing-init":
        del envelopes[1]
    elif case == "task-error":
        responses[4].update(responses[5])
    elif case == "task-missing":
        responses[4] = {"content": [{"type": "text", "text": "QAF-1"}]}
        envelopes[4]["result"] = responses[4]
    elif case == "bad-version":
        responses[1]["protocolVersion"] = "1900-01-01"
    elif case == "missing-capabilities":
        del responses[1]["capabilities"]
    elif case == "bad-capabilities":
        responses[1]["capabilities"] = {"tools": None}
    elif case in ("bad-jsonrpc", "task-bad-jsonrpc"):
        envelopes[1 if case == "bad-jsonrpc" else 4]["jsonrpc"] = "1.0"
    elif case == "duplicate-init":
        print(json.dumps(envelopes[1]))
    elif case == "cross-success":
        responses[5].pop("isError")
    elif case == "wrong-init-id":
        envelopes[1]["id"] = 99
    elif case == "both-result-error":
        envelopes[1]["error"] = {"code": -32603, "message": "failed"}
    for value in envelopes.values():
        print(json.dumps(value))
    raise SystemExit(0)
if "search" in args and "reindex" in args:
    case = mode.removeprefix("builtin-wire-")
    if case == "empty-stdout": raise SystemExit(0)
    print(json.dumps({"empty-reindex": {}, "unrelated-reindex": {"unrelated": 1},
                      "zero-reindex": {"chunks": 0, "tasks": 0}, "boolean-reindex": {"chunks": True, "tasks": True},
                      "string-reindex": {"chunks": "3", "tasks": "1"}}.get(case, {"chunks": 3, "tasks": 1})))
    raise SystemExit(0)
if "init" in args and "workspace" not in args:
    if root.name == "migration-root" and not mode.startswith(("builtin-wire-", "builtin-probe-")):
        raise SystemExit(1)  # Stop after all shared refusal callers under test.
    root.mkdir(parents=True, exist_ok=True)
    (root / "config.toml").write_text("identity")
    (root / "workspaces.json").write_text("registry")
elif "workspace" in args and "show" in args:
    body = {"checkout": {"repo_root": str(work)}}
elif "task" in args:
    if "artifact" in args and "get" in args:
        print("qa evidence payload")
        raise SystemExit(0)
    body = {"id": "QAF-1", "title": "QA behavioral fixture", "acceptance_criteria": ["fixture round trip"]}
    if "list" in args:
        body = [body]
elif "config" in args:
    if "set" in args and "workflow.base_branch" in args:
        path = work / ".orbit/config.toml"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("base_branch = 'qa-candidate'")
    elif "get" in args:
        body = {"key": "workflow.base_branch", "value": "qa-candidate", "scope": "workspace",
                "path": str(work / ".orbit/config.toml")}
    elif "set" in args and "qa-renamed" in args:
        (root / "renamed").write_text("renamed")
    elif "show" in args:
        body = {"settings": {"machine.id": "hm_fixture", "machine.task_prefix": "QAF",
                             "machine.name": "qa-renamed" if (root / "renamed").exists() else "qa-machine"}}
elif "search" in args:
    body = {"id": "QAF-1", "title": "QA behavioral fixture"}
elif "friction" in args:
    body = {"description": "qa isolated friction marker"}
elif "recommend" in args or "qashapes.recommend" in args:
    print("sandbox_apply: Operation not permitted", file=sys.stderr)
    raise SystemExit(71)
elif "fs-access" in args:
    body = {"read": {"allowed": True}, "modify": {"allowed": False}}
elif "providers" in args:
    body = [{"sandbox": "fixture", "cli_available": True}]
elif "log" in args:
    if "orbit.qa.absent" not in args:
        print(Path(args[args.index("--path") + 1]).read_text().splitlines()[-1])
    raise SystemExit(0)
print(json.dumps(body))
""")
        orbit.write_text(orbit.read_text().replace('os.environ["QA_REFUSAL_REPO"]', repr(str(repo))))
        inventory = json.loads(harness.with_name("qa-full-sweep-inventory.json").read_text())
        names = ({"mcp-wire-boundary"} if wire else
                 {"workspace-boundary", "config-transaction", "machine-identity-transaction"})
        scenarios = [item for item in inventory["scenarios"] if item["id"] in names]
        if nested:
            names = {"definition-policy-boundary", "distributed-drain-owner-roundtrip", "workflow-process-boundary"}
            scenarios = [item for item in inventory["scenarios"] if item["id"] == "definition-policy-boundary"]
            scenarios.extend({**BOUNDARY_SCENARIO, "id": name, "command": BOUNDARY_COMMAND[:7]}
                             for name in sorted(names - {"definition-policy-boundary"}))
        if wire:
            # Keep unrelated built-ins out of the inventory while executing the
            # real main -> run_builtins -> finalizer -> scenario decision path.
            scenarios.append(next(item for item in inventory["scenarios"]
                                  if item["id"] == "search-observability-boundary"))
        write_inventory(repo, {"scenarios": scenarios})
        wire_cases = """valid cross-rpc-refusal task-error task-rpc-error task-missing wrong-id wrong-title
            wrong-criteria missing-init init-error bad-version missing-capabilities bad-capabilities bad-jsonrpc
            task-bad-jsonrpc duplicate-init wrong-init-id both-result-error cross-success empty-reindex
            unrelated-reindex zero-reindex boolean-reindex string-reindex empty-stdout""".split()
        modes = (["wire-" + case for case in wire_cases] if wire else
                 ["complete", "timeout", "lost-result", "unverified-cleanup", "zero"])
        valid_unrelated = None
        if nested:
            modes = ["probe-unavailable", "probe-available-eperm"]
            if os.environ.get("QA_SWEEP_NATIVE_PROBES") == "1":
                modes = ["probe-native"]
        for mode in (modes if cases is None else ["wire-" + case for case in cases]):
            set_mode(repo, "builtin-" + mode)
            child = run_driver(driver, harness, repo, "--build-candidate", *(["--run-commands"] if nested else []))
            assert child.returncode == 0, (mode, child.stdout, child.stderr)
            report = json.loads((repo / ".orbit/tmp/report.json").read_text())
            if nested:
                unavailable = mode != "probe-available-eperm"
                rows = [item for item in report["results"] if item["scenario"] in names]
                assert {item["scenario"] for item in rows} == names, report
                assert report["decision"] == "INCOMPLETE", report
                assert all(item["outcome"] == ("NOT_RUN" if unavailable else "FAIL")
                           for item in rows if unavailable or "capability_probe" in item
                           and ("recommend" in item["command"] or "qashapes.recommend" in item["command"]
                                or item["scenario"] != "definition-policy-boundary")), report
                if unavailable:
                    assert all(not item["assertions"] and item["exit_code"] is None for item in rows), report
                    assert {item["scenario"] for item in report["capability_gaps"]} == names, report
                    assert all(item["capability_probe"]["outcome"] == "NOT_RUN" for item in rows), report
                else:
                    failures = [item for item in rows if item["outcome"] == "FAIL"]
                    assert {item["scenario"] for item in failures} == names, report
                    assert all(item["capability_probe"]["outcome"] == "PASS" for item in failures), report
                    assert all("Operation not permitted" in item["stderr"] for item in failures), report
                    assert not report["capability_gaps"], report
                if destination := os.environ.get("QA_SWEEP_PROBE_REPORT"):
                    Path(destination).write_text(json.dumps(report, indent=2) + "\n")
                print("nested-sandbox: " + mode + " passed", flush=True)
                continue
            if wire:
                case = mode.removeprefix("wire-")
                reindex_bad = case in {"empty-reindex", "unrelated-reindex", "zero-reindex", "boolean-reindex", "string-reindex", "empty-stdout"}
                mcp_good = case in {"valid", "cross-rpc-refusal"} or reindex_bad
                mcp = scenario_row(report, "mcp-wire-boundary")
                search = next(item for item in report["results"] if item["scenario"] == "search-observability-boundary"
                              and "reindex" in item.get("command", []))
                assert (mcp["outcome"] == "PASS") == mcp_good, (case, mcp)
                assert bool(mcp["assertions"]) == mcp_good, (case, mcp)
                assert (search["outcome"] == "PASS") != reindex_bad, (case, search)
                assert bool(search["assertions"]) != reindex_bad, (case, search)
                assert (report["decision"] == "PASS") == (case in {"valid", "cross-rpc-refusal"}), (case, report)
                unrelated = [(item["scenario"], item["outcome"], item["exit_code"], item["assertions"],
                              item.get("cleanup_verified")) for item in report["results"]
                             if item["scenario"] != "mcp-wire-boundary" and "reindex" not in item.get("command", [])]
                valid_unrelated = valid_unrelated or unrelated
                assert unrelated == valid_unrelated, (case, unrelated, valid_unrelated)
                print("builtin-wire: " + case + " passed", flush=True)
                continue
            refusals = [item for item in report["results"] if "fixture refusal" in item.get("stderr", "")
                        or item.get("exit_code") is None and item["scenario"] in names]
            assert len(refusals) == 6, (mode, report)
            assert (report["decision"] == "PASS") == (mode == "complete"), (mode, report)
            for result in refusals:
                assert result["outcome"] == ("PASS" if mode == "complete" else "FAIL"), (mode, result)
                assert bool(result["assertions"]) == (mode == "complete"), (mode, result)
                assert result["exit_code"] == (7 if mode == "complete" else 0 if mode == "zero" else None), (mode, result)
            positives = [item for item in report["results"] if item["scenario"] in names and item not in refusals]
            assert positives and all(item["outcome"] == "PASS" and item["assertions"] for item in positives), (mode, positives)

def candidate_build_report_self_test(harness, scratch):
    """Failed builds and unavailable binaries retain reports without running built-ins."""
    with fixture_repo(scratch, "candidate-build", harness, cargo=CARGO, orbit=FAKE_ORBIT) as repo:
        driver = repo / "driver.py"
        driver.write_text(DRIVER.replace("qa.main()", '''
def builtins(*args):
    (repo / "builtin-invoked").write_text("ran")
    return ([{"scenario": "fixture-builtin", "outcome": "PASS",
              "assertions": ["fixture-builtins-ran"], "candidate_id": "fixture-candidate"}], None)
override(qa, "run_builtins", builtins)
qa.main()
''', 1))
        orbit = repo / "bin/orbit"
        assertions = ["binary-built-from-current-source", "source-stable-through-build", "binary-hash-recorded"]
        builtin = {"kind": "builtin", "capability": "local", "required": True}
        write_inventory(repo, {"scenarios": [
            {"id": "source-binary-provenance", **builtin, "assertions": assertions},
            {"id": "fixture-builtin", **builtin, "assertions": ["fixture-builtins-ran"]},
        ]})
        for mode, options in [
            ("build-failed", ["--build-candidate"]),
            ("build-failed-with-binary", ["--build-candidate"]),
            ("external-missing", ["--orbit-bin", str(repo / "missing-orbit")]),
            ("external-unverified", []),
            ("complete", ["--build-candidate"]),
        ]:
            set_mode(repo, mode)
            # Distinct outputs ensure an earlier report cannot hide a crash.
            output = repo / f".orbit/tmp/{mode}.json"
            child = run_driver(driver, harness, repo, "--output", str(output), *options,
                               TMPDIR=str(repo / ".orbit/tmp"))
            report = read_report(output, child, mode)
            assert child.returncode == 0, (mode, child.stderr)
            provenance = scenario_row(report, "source-binary-provenance")
            fixture_builtin = scenario_row(report, "fixture-builtin")
            if mode == "complete":
                assert report["decision"] == "PASS" and provenance["outcome"] == "PASS", report
                assert provenance["assertions"] == assertions, provenance
                assert report["binary"]["sha256"] == hashlib.sha256(orbit.read_bytes()).hexdigest(), report
                assert report["binary"]["version"] == "fixture orbit", report
                assert fixture_builtin["outcome"] == "PASS" and (repo / "builtin-invoked").is_file(), report
                continue
            assert report["decision"] == "INCOMPLETE" and provenance["outcome"] == "FAIL", (mode, report)
            assert not provenance["assertions"], (mode, provenance)
            assert fixture_builtin["outcome"] == "NOT_RUN" and not (repo / "builtin-invoked").exists(), (mode, report)
            if mode.startswith("build-failed"):
                command = provenance["command"]
                assert command[:-1] == ["cargo", "build", "--locked", "-p", "orbit-cli", "--bin", "orbit",
                                        "--target-dir"], (mode, command)
                assert command[-1].endswith("/candidate-target"), (mode, command)
                assert provenance["exit_code"] == 42, (mode, provenance)
                assert provenance["stdout"] == "fixture candidate build stdout\n", (mode, provenance)
                assert provenance["stderr"].startswith("fixture candidate build stderr\n"), (mode, provenance)
                assert report["binary"]["sha256"] is None, (mode, report)
            elif mode == "external-missing":
                assert provenance["exit_code"] == 127 and report["binary"]["sha256"] is None, report


def retired_cases_orphan_proof_self_test(harness, scratch):
    """Reject retired-case command_tests/command_rows without an executable command through the public sweep
    entrypoint."""
    with fixture_repo(scratch, "retired-cases", cargo=CARGO, orbit=FAKE_ORBIT) as repo:
        driver = repo / "driver.py"
        driver.write_text(DRIVER.replace(
            'override(qa, "validate_inventory", lambda *_: ([], {"cli": []}))',
            'override(qa, "source_contracts", lambda *_: '
            '{kind: set() for kind in ["cli", "job", "activity", "mcp", "api", "dashboard"]})'
        ))
        report_path = repo / ".orbit/tmp/report.json"
        retired = {"retired": "old::admission",
                   "guarantee": "Generation admission still refuses incompatible participants",
                   "disposition": "verified-equivalent"}
        named = {**retired, "reason": "The separately named command checks generation admission"}
        orphan = {**named, "command_tests": ["admission::never_executed"]}
        executable = {**named, "command": BOUNDARY_COMMAND, "command_tests": ["boundary::contracts"]}
        commandless = {**retired, "reason": "The same behavioral row runs inside the primary scenario",
                       "required_rows": ["original_boundary"]}
        # (label, retired case, mode, sweep exit, decision, inventory guard outcome)
        for label, case, mode, exit_code, decision, guard_outcome in [
            ("orphan command_tests", orphan, "complete", 1, "INCOMPLETE", "FAIL"),
            ("null command", {**orphan, "command": None}, "complete", 1, "INCOMPLETE", "FAIL"),
            ("commandless rows", commandless, "complete", 0, "PASS", "PASS"),
            ("executable command", executable, "complete", 0, "PASS", "PASS"),
            ("refused capability", executable, "seatbelt", None, "INCOMPLETE", None),
        ]:
            set_mode(repo, mode)
            write_inventory(repo, {
                "surface_contracts": {"cli_top_level": [], "job_assets": [], "sha256": {}},
                "feature_families": [],
                "scenarios": [{**BOUNDARY_SCENARIO, "behavior": ["normal", "failure"], "retired_cases": [case]}],
                "required_capability_gaps": {},
            })
            report_path.unlink(missing_ok=True)
            child = run_driver(driver, harness, repo, "--run-commands")
            assert child.returncode in (0, 1) and report_path.is_file(), (
                f"{label}: sweep did not produce a report (exit {child.returncode}): {child.stdout}\n{child.stderr}")
            report = json.loads(report_path.read_text())
            guard = scenario_row(report, "inventory-guard")
            assert report["decision"] == decision, (label, report)
            if guard_outcome is None:
                continue
            assert child.returncode == exit_code, (label, child.returncode, child.stderr)
            assert guard["outcome"] == guard_outcome, (label, guard)
            if guard_outcome == "FAIL":
                assert "command_tests or command_rows require an executable command" in guard["stderr"], (label, guard)


SOURCE_MUTATION = '''
import os, sys
kind = sys.argv[1]
if kind == "chmod":
    os.chmod("probe.sh", 0o755)
elif kind == "new-dangling":
    os.symlink("missing-target", "fresh-dangling")
elif kind == "dangling-retarget":
    os.unlink("dangling")
    os.symlink("gone-2", "dangling")
elif kind == "retarget":
    os.unlink("link")
    os.symlink("b.txt", "link")
elif kind == "file-to-symlink":
    os.unlink("copy.txt")
    os.symlink("a.txt", "copy.txt")
elif kind == "excluded-output":
    os.makedirs("out/report.browser-evidence", exist_ok=True)
    artifact = "out/report.browser-evidence/artifact.sh"
    open(artifact, "w").write("echo evidence\\n")
    os.chmod(artifact, 0o755)
print("mutated " + kind)
'''


def source_identity_self_test(harness, scratch):
    """Untracked mode, entry kind and symlink text bind the candidate through the public sweep.

    Each mutation runs inside the scenario (or its retired-case command) of a
    real sweep over a disposable Git checkout, using the real `candidate_source`.
    The same-byte `link` retarget and the file-to-symlink swap keep every
    followed byte identical, so only the entry's own identity can fail them.
    """
    assert STUB_SOURCE in DRIVER, "driver no longer stubs candidate_source"
    with fixture_repo(scratch, "source-identity", directories=[]) as root:
        repo = root / "repo"
        for directory in SWEEP_DIRECTORIES:
            (repo / directory).mkdir(parents=True)
        driver = root / "driver.py"
        driver.write_text(DRIVER.replace(STUB_SOURCE, ""))
        mutation = root / "mutate.py"
        mutation.write_text(SOURCE_MUTATION)
        script(repo / "bin/orbit", FAKE_ORBIT)
        set_mode(repo, "complete")
        (repo / ".gitignore").write_text(".orbit/\nbin/\nmode.json\nCargo.lock\n")
        # The sweep reads its Cargo inventory from the workspace of the repository under test.
        (repo / "Cargo.toml").write_text("[workspace]\n")
        copy_harness(repo, harness)
        write_inventory(repo, {})

        git = commit_baseline(repo)

        def reset_untracked_inputs():
            git("clean", "-fdq")
            (repo / "probe.sh").write_text("echo probe\\n")
            (repo / "probe.sh").chmod(0o644)
            for name in ["a.txt", "b.txt", "copy.txt"]:
                (repo / name).write_text("same bytes\\n")
            for name, target in [("link", "a.txt"), ("dangling", "gone-1")]:
                (repo / name).symlink_to(target)

        def sweep(kind, where="scenario"):
            reset_untracked_inputs()
            probe = [sys.executable, str(mutation), kind]
            scenario = {"id": "probe", "required": True, "capability": "local", "kind": "command",
                        "command": probe if where == "scenario" else [sys.executable, "-c", "pass"],
                        "assertions": ["probe-ran"]}
            if where == "retired-case":
                scenario["retired_cases"] = [{
                    "retired": "old::probe", "guarantee": "Probe still runs",
                    "disposition": "verified-equivalent", "reason": "The command mutates its inputs",
                    "command": probe}]
            write_inventory(repo, {
                "surface_contracts": {"cli_top_level": [], "job_assets": [], "sha256": {}},
                "feature_families": [], "scenarios": [scenario], "required_capability_gaps": {}})
            report_path = repo / "out/report.json"
            report_path.parent.mkdir(exist_ok=True)
            child = run_child([sys.executable, str(driver), str(harness), str(repo), "--run-commands",
                               "--output", str(report_path)], repo, timeout=120)
            report = read_report(report_path, child, (kind, where))
            return report, [row for row in report["results"] if row["scenario"] == "probe"]

        for where in ["scenario", "retired-case"]:
            for kind in ["control", "excluded-output"]:
                # Declared report/evidence output must not change the candidate.
                report, rows = sweep(kind, where)
                assert report["decision"] == "PASS" and all(row["outcome"] == "PASS" for row in rows), (
                    kind, where, report)
            for kind in ["chmod", "new-dangling", "dangling-retarget", "retarget", "file-to-symlink"]:
                report, rows = sweep(kind, where)
                changed = [row for row in rows if row["outcome"] == "FAIL"
                           and "source candidate changed while the scenario ran" in row["stderr"]]
                assert changed and report["decision"] != "PASS", (kind, where, report)


def native_emitter_cleanup_self_test(harness, scratch):
    """Hosted emission refuses unverified cleanup and keeps the raw record.

    scripts/ci/check-ci-macos.sh loads the harness with runpy and emits PASS only
    after validate_native_execution returns. This is that call. Import uses
    the same verifier. Exit 0 with missing or false cleanup is a refusal.
    Failed, zero-test, self-skip and truncated records still fail on their
    own guards, and the retained exit code and stdout are not rewritten.
    """
    with fixture_repo(scratch, "emitter-cleanup", directories=[".github/workflows"]) as repo:
        command = ["cargo", "test", "-p", "native", "--lib"]
        workflow = "python3 scripts/qa/test-qa-full-sweep.py --record-native-command " + " ".join(command) + "\n"
        (repo / ".github/workflows/ci-macos.yml").write_text(workflow)
        head = "a" * 40
        passing = one_test_suite("native_boundary")
        announced = "     Running unittests src/lib.rs (target/debug/deps/native)\n"
        base = {
            "command": command,
            "executed_command": [*command, "--", "--show-output"],
            "source_revision": head, "source_status": [], "source_stable": True,
            "exit_code": 0, "cleanup_verified": True, "stdout": passing, "stderr": announced,
        }
        loaded = runpy.run_path(str(harness))

        def emit(record):
            try:
                loaded["validate_native_execution"]([dict(record)], repo, head)
            except (ValueError, KeyError, TypeError) as error:
                return 1, "check-ci-macos: incomplete native execution: " + str(error)
            return 0, "PASS"

        status, message = emit(base)
        assert status == 0 and message == "PASS", (status, message)
        evidence_path = repo / "execution.json"
        unverified = dict(base, cleanup_verified=False, stderr=announced + (
            "detached worker settlement failed: fixture settlement refusal\n"))
        evidence_path.write_text(json.dumps(unverified))
        retained = json.loads(evidence_path.read_text())
        status, message = emit(retained)
        assert status == 1 and "cleanup was not verified" in message, (status, message)
        assert retained["exit_code"] == 0 and retained["stdout"] == passing, retained
        on_disk = json.loads(evidence_path.read_text())
        assert on_disk["exit_code"] == 0 and on_disk["stdout"] == passing, on_disk
        missing = {key: value for key, value in base.items() if key != "cleanup_verified"}
        skipped = announced + "SKIP: sandbox-exec cannot apply a profile: Operation not permitted\n"
        for record, refusal in [
            (missing, "cleanup was not verified"),
            (dict(base, exit_code=101), "macOS execution exited 101"),
            (dict(base, stdout="running 0 tests\n" + suite_summary(0)), "zero passing tests"),
            (dict(base, stderr=skipped), "self-skipped"),
            (dict(base, output_truncated=True), "truncated"),
        ]:
            status, message = emit(record)
            assert status == 1 and refusal in message, (refusal, status, message)
            assert record is missing or "cleanup was not verified" not in message, (refusal, message)


def native_required_rows_self_test(harness, scratch):
    """A native run whose cancellation rows did not execute earns no evidence.

    The test itself passes and only notes the unavailable capability, so the
    missing pass marker is what the validator has to refuse."""
    loaded = runpy.run_path(str(harness))
    rows = ["a_script_that_ignores_sigterm_is_stopped", "a_program_that_outlives_its_script_is_stopped"]
    checkout = Path(__file__).resolve().parents[2]
    commands = [command for command in loaded["native_required_commands"](checkout)
                if loaded["native_required_rows"](command)]
    assert len(commands) == 1 and loaded["native_required_rows"](commands[0]) == rows, commands
    command = commands[0]
    head = "a" * 40
    with fixture_repo(scratch, "native-rows", directories=[".github/workflows"]) as repo:
        (repo / ".github/workflows/ci-macos.yml").write_text(
            "python3 scripts/qa/test-qa-full-sweep.py --record-native-command " + " ".join(command) + "\n")

        def refusal(completed):
            lines = [f"qa-scenario-pass: {row}" if row in completed
                     else f"test-note: {row}: sandbox_apply: Operation not permitted" for row in rows]
            record = {
                "command": command, "executed_command": loaded["native_execution_command"](command),
                "source_revision": head, "source_status": [], "source_stable": True,
                "exit_code": 0, "cleanup_verified": True,
                "stdout": one_test_suite("run_observation::cancel_children::cancel_stops_the_child_of_a_script_step"),
                "stderr": "\n".join(["     Running tests/process/main.rs (target/debug/deps/process-fixture)",
                                     *lines, ""]),
            }
            try:
                loaded["validate_native_execution"]([record], repo, head)
            except ValueError as error:
                return str(error)
            return None

        assert refusal(rows) is None, refusal(rows)
        for completed in ([], rows[:1], rows[1:]):
            message = refusal(completed)
            missing = sorted(set(rows) - set(completed))
            assert message and f"required behavioral rows: {missing}" in message, (completed, message)


def native_recorder_prefix_self_test(harness, scratch):
    """Exercise recorder arguments, shell status and retained execution evidence."""
    with fixture_repo(scratch, "native-prefix", directories=[]) as repo:
        (repo / "Cargo.toml").write_text(
            '[package]\nname = "recorder-prefix"\nversion = "0.0.0"\nedition = "2021"\n'
            '[workspace]\n[[test]]\nname = "boundary"\npath = "boundary.rs"\n')
        (repo / "boundary.rs").write_text(
            '#[test]\nfn selected() { println!("selected test diagnostics"); }\n'
            '#[test]\nfn unrelated() { panic!("the recorder must preserve the test filter"); }\n')
        wrapper = repo / "wrapper.py"
        wrapper.write_text(
            'import os, sys\n'
            'start = 3 if sys.argv[1] == "-p" else sys.argv.index("--") + 1\n'
            'command = sys.argv[start:]\n'
            'os.execvp(command[0], command)\n')
        commit_ignoring_everything(repo)
        cargo = ["cargo", "test", "--offline", "--test", "boundary", "selected"]
        prefix = [sys.executable, str(wrapper), "--"]
        options = ["--exact", "--test-threads=1", "--nocapture", "--show-output"]
        cases = [
            ("direct", [], [], ["--show-output"]),
            ("direct-options", [], options, [flag for flag in options if flag != "--nocapture"]),
            ("wrapper", prefix, [], ["--show-output"]),
            ("wrapper-options", prefix, options, [flag for flag in options if flag != "--nocapture"]),
            ("sandbox-style-prefix", [sys.executable, str(wrapper), "-p", "(version 1)(allow default)"],
             ["--exact", "--nocapture"], ["--exact", "--show-output"]),
            ("prefix-options", [sys.executable, str(wrapper), "--show-output", "--nocapture", "--"],
             ["--exact", "--nocapture"], ["--exact", "--show-output"]),
        ]
        env = {**os.environ, "CARGO_TARGET_DIR": str(repo / "target"),
               "RUSTC_WRAPPER": "", "RUSTC_WORKSPACE_WRAPPER": ""}
        for name, wrapper_args, libtest_args, expected_args in cases:
            print(f"native recorder prefix regression: {name}", flush=True)
            command = [*wrapper_args, *cargo, *(["--", *libtest_args] if libtest_args else [])]
            child, recorded = record_native([sys.executable, str(harness), "--repo-root", str(repo)],
                                            repo / name, command, repo, env)
            assert child.returncode == 0, (name, child.stdout, child.stderr)
            assert recorded["command"] == command, (name, recorded)
            assert recorded["executed_command"] == [*wrapper_args, *cargo, "--", *expected_args], (name, recorded)
            assert recorded["exit_code"] == 0 and recorded["cleanup_verified"], (name, recorded)
            assert "test selected ... ok" in recorded["stdout"], (name, recorded)
            assert "selected test diagnostics" in recorded["stdout"], (name, recorded)
            assert "test result: ok. 1 passed; 0 failed;" in recorded["stdout"], (name, recorded)

        driver = repo / "status-driver.py"
        driver.write_text(LOAD_QA + '''
import os, select, signal, time
from unittest import mock
mode = sys.argv[2]
real_run = qa.run
def injected_run(*args, **kwargs):
    if mode == "timeout":
        kwargs["timeout"] = 0
    if mode == "lost-result":
        # Close the result pipe without a status; no command child is started.
        with overridden(qa, "_PROCESS_SUPERVISOR",
                        "import os, sys; os.close(int(sys.argv[1]))"):
            return real_run(*args, **kwargs)
    if mode in ("unreadable-result", "unfinished-result", "incomplete-result", "invalid-workers"):
        payload = {"exit_code": 0, "detached_workers": [], "open_descendants": 0, "subreaper": False,
                   "observation_complete": True, "observation_errors": []}
        if mode == "incomplete-result":
            payload.pop("open_descendants")
        if mode == "invalid-workers":
            payload["detached_workers"] = None
        raw = "{broken}\\n" if mode == "unreadable-result" else json.dumps(payload)
        if mode != "unfinished-result" and mode != "unreadable-result":
            raw += "\\n"
        program = "import os, sys; os.write(int(sys.argv[1]), " + repr(raw.encode()) + "); os.close(int(sys.argv[1]))"
        with overridden(qa, "_PROCESS_SUPERVISOR", program):
            return real_run(*args, **kwargs)
    if mode in ("missing-result-timeout", "delayed-result"):
        # A real no-command supervisor waits for owner cancellation. Model a
        # record available after the old ten-second result window, without
        # wall-clock delay or live escaped workers. The public recorder still
        # performs its actual group sweep, wait and empty cwd settlement.
        ready = Path(sys.argv[sys.argv.index("--repo-root") + 1]) / (mode + "-ready")
        program = ("import json, os, signal, sys; from pathlib import Path; "
                   "signal.signal(signal.SIGTERM, signal.SIG_IGN); "
                   "Path(" + repr(str(ready)) + ").touch(); "
                   "print('settlement stdout', flush=True); "
                   "os.read(int(sys.argv[2]), 1); ")
        if mode == "delayed-result":
            program += ("os.write(int(sys.argv[1]), "
                        "json.dumps(dict(exit_code=0, detached_workers=[], open_descendants=0, subreaper=False, "
                        "observation_complete=True, observation_errors=[])).encode() + bytes([10])); ")
        program += "os.close(int(sys.argv[1]))"
        real_select = select.select
        calls = 0
        def settlement_select(read, write, error, timeout):
            nonlocal calls
            calls += 1
            if calls == 1:
                deadline = time.monotonic() + 5
                while not ready.exists():
                    assert time.monotonic() < deadline, "fixture supervisor did not become ready"
                    time.sleep(.01)
                return [], [], []
            if mode == "delayed-result" and timeout < 16:
                return [], [], []
            return real_select(read, write, error, timeout)
        with overridden(qa, "_PROCESS_SUPERVISOR", program), mock.patch.object(select, "select", settlement_select):
            return real_run(*args, **{**kwargs, "timeout": 0})
    if mode == "unverified-cleanup":
        # Closing the owner pipe still lets the supervisor sweep and join its
        # group. The caller cannot verify its own sweep and must retain FAIL.
        with mock.patch("os.killpg", side_effect=PermissionError("fixture cleanup refusal")):
            return real_run(*args, **kwargs)
    if mode == "unverified-settlement":
        # The child exits 0. Settlement then fails, so cleanup is unverified
        # while the raw exit and output stay on the record.
        repo = Path(sys.argv[sys.argv.index("--repo-root") + 1])
        settle_root = repo / "settle-tmp"
        settle_root.mkdir(parents=True, exist_ok=True)
        os.environ["TMPDIR"] = str(settle_root)
        if kwargs.get("env") is not None:
            kwargs["env"]["TMPDIR"] = str(settle_root)
        with overridden(qa, "settle_detached_workers_under",
                        mock.Mock(side_effect=OSError("fixture settlement refusal"))):
            return real_run(*args, **kwargs)
    return real_run(*args, **kwargs)
override(qa, "run", injected_run)
sys.argv = [sys.argv[1], *sys.argv[3:]]
qa.main()
''')
        for mode, code, expected_status in [
            ("numeric-zero", 0, 0), ("numeric-seven", 7, 7), ("numeric-127", 127, 127),
            ("timeout", 0, 1), ("lost-result", 0, 1), ("unverified-cleanup", 0, 1),
            ("unverified-settlement", 0, 1),
            ("unreadable-result", 0, 1), ("unfinished-result", 0, 1),
            ("incomplete-result", 0, 1), ("invalid-workers", 0, 1),
            ("missing-result-timeout", 0, 1), ("delayed-result", 0, 1),
        ]:
            print(f"native recorder status regression: {mode}", flush=True)
            command = [sys.executable, "-c",
                       "import sys; print('retained stdout'); print('retained stderr', file=sys.stderr); "
                       f"raise SystemExit({code})", "cargo", "test"]
            child, recorded = record_native(
                [sys.executable, str(driver), str(harness), mode, "--repo-root", str(repo)],
                repo / mode, command, repo, env)
            assert child.returncode == expected_status, (mode, child.returncode, recorded)
            expected_code = (0 if mode in ("unverified-settlement", "incomplete-result", "invalid-workers")
                             else code if mode.startswith("numeric-") else None)
            assert recorded["exit_code"] == expected_code, (mode, recorded)
            expect_pass = mode == "numeric-zero"
            assert recorded["outcome"] == ("PASS" if expect_pass else "FAIL"), (mode, recorded)
            assert child.stdout == recorded["stdout"] and child.stderr == recorded["stderr"], (mode, recorded)
            assert recorded["command"] == command, (mode, recorded)
            if mode.startswith("numeric-") or mode in ("unverified-cleanup", "unverified-settlement"):
                assert recorded["stdout"] == "retained stdout\n", (mode, recorded)
                assert recorded["stderr"].startswith("retained stderr\n"), (mode, recorded)
            if mode == "timeout":
                assert "timeout after 0s" in recorded["stderr"], recorded
            elif mode == "lost-result":
                assert "supervisor exited without a command result" in recorded["stderr"], recorded
                assert recorded["cleanup_verified"] is False, recorded
            elif mode == "unverified-cleanup":
                assert not recorded["cleanup_verified"] and "fixture cleanup refusal" in recorded["stderr"], recorded
            elif mode == "unverified-settlement":
                assert recorded["cleanup_verified"] is False, recorded
                assert "fixture settlement refusal" in recorded["stderr"], recorded
                assert recorded["exit_code"] == 0 and recorded["stdout"] == "retained stdout\n", recorded
            elif mode == "delayed-result":
                assert recorded["cleanup_verified"] is True, recorded
                assert recorded["stdout"] == "settlement stdout\n", recorded
            elif mode in ("unreadable-result", "unfinished-result", "incomplete-result", "invalid-workers",
                          "missing-result-timeout"):
                assert recorded["cleanup_verified"] is False, recorded
                assert recorded["open_descendants"] is None and recorded["detached_workers"] is None, recorded
                assert "supervisor cleanup record" in recorded["stderr"], recorded


# Refuse Linux /proc reads at the OS-call layer, in the supervisor and in the
# recorder alike. `denied-scan` refuses the table listing itself;
# `lost-visibility` lets a process under the root be read once, then refuses
# every later read of it, as a worker that becomes unreadable mid-settlement.
PROC_DENIAL = r"""
import builtins as _builtins, os as _os, re as _re
# A supervisor under the sweep's isolated environment has neither variable.
_deny_root = _os.environ.get("QA_DENY_ROOT", "/nonexistent-qa-deny-root")
_deny_mode = _os.environ.get("QA_DENY_MODE", "denied-scan")
_deny_seen = set()
_deny_open, _deny_listdir, _deny_readlink = _builtins.open, _os.listdir, _os.readlink

def _deny_pid(path):
    found = _re.fullmatch(r"/proc/(\d+)/\w+", str(path))
    return int(found.group(1)) if found else None

def _deny_check(path):
    if _deny_mode == "denied-scan" and str(path).rstrip("/") == "/proc":
        raise PermissionError(13, "fixture /proc refusal", str(path))
    if _deny_mode == "lost-visibility" and _deny_pid(path) in _deny_seen:
        raise PermissionError(13, "fixture /proc refusal", str(path))

def _denied_listdir(path="."):
    _deny_check(path)
    return _deny_listdir(path)

def _denied_open(file, *args, **kwargs):
    _deny_check(file)
    return _deny_open(file, *args, **kwargs)

def _denied_readlink(path, *args, **kwargs):
    _deny_check(path)
    target = _deny_readlink(path, *args, **kwargs)
    pid = _deny_pid(path)
    if pid is not None and str(path).endswith("/cwd") and (
            target == _deny_root or target.startswith(_deny_root + "/")):
        _deny_seen.add(pid)
    return target

_builtins.open = _denied_open
_os.listdir = _denied_listdir
_os.readlink = _denied_readlink
"""

DENIAL_DRIVER = LOAD_QA + """
# Keep the bounded waits short; the refusal, not a deadline, is under test.
override(qa, "_PROCESS_SUPERVISOR", PROC_DENIAL + qa._PROCESS_SUPERVISOR
         .replace("REAP_TERM_SECONDS = 10\\n", "REAP_TERM_SECONDS = 0.5\\n")
         .replace("REAP_KILL_GRACE_SECONDS = 5\\n", "REAP_KILL_GRACE_SECONDS = 0.5\\n"))
real_settle = qa.settle_detached_workers_under
override(qa, "settle_detached_workers_under", lambda root, deadline_s=10, kill_grace_s=5: real_settle(root, 0.5, 0.5))
exec(PROC_DENIAL)
sys.argv = [sys.argv[1], *sys.argv[2:]]
qa.main()
"""

# A command that leaves one detached worker in the owned scratch root. The
# worker records any SIGTERM and bounds its own lifetime, so a failed check
# cannot leave it behind for long.
DENIAL_WORKER = """
import os, signal, sys, time
root, ready = sys.argv[1:3]
if os.fork() == 0:
    os.setsid()
    os.chdir(root)
    # Release the command's output pipes, as a detached worker does.
    null = os.open(os.devnull, os.O_RDWR)
    for fd in (0, 1, 2):
        os.dup2(null, fd)
    def terminated(_signum, _frame):
        with open(ready + ".terminated", "w") as stream:
            stream.write("1")
        os._exit(0)
    signal.signal(signal.SIGTERM, terminated)
    with open(ready + ".tmp", "w") as stream:
        stream.write(str(os.getpid()))
    os.rename(ready + ".tmp", ready)
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        time.sleep(0.05)
    os._exit(0)
deadline = time.monotonic() + 5
while not os.path.exists(ready):
    if time.monotonic() >= deadline:
        os._exit(2)
    time.sleep(0.01)
print("worker started")
"""


def process_observation_denial_self_test(harness, scratch):
    """A refused process read leaves cleanup unverified and signals nothing.

    Drives the public native recorder. Linux only: the refusal is injected at
    /proc, which macOS does not have."""
    if not os.path.isdir("/proc"):
        print("process observation denial regression: NOT_RUN (no /proc on this host)", flush=True)
        return
    with fixture_repo(scratch, "proc-denial", directories=[]) as repo:
        repo = repo.resolve()
        driver = repo / "denial-driver.py"
        driver.write_text("PROC_DENIAL = " + repr(PROC_DENIAL) + "\n" + DENIAL_DRIVER)
        commit_ignoring_everything(repo)
        for mode in ("denied-scan", "lost-visibility"):
            print(f"process observation denial regression: {mode}", flush=True)
            root = repo / f"{mode}-tmp"
            root.mkdir()
            ready = repo / f"{mode}.ready"
            records = repo / f"{mode}-records"
            command = [sys.executable, "-c", DENIAL_WORKER, str(root), str(ready), "cargo", "test"]
            env = {**os.environ, "TMPDIR": str(root), "QA_DENY_ROOT": str(root), "QA_DENY_MODE": mode}
            pid = None
            try:
                child, recorded = record_native(
                    [sys.executable, str(driver), str(harness), "--repo-root", str(repo)],
                    records, command, repo, env)
                pid = int(ready.read_text())
                # The command itself succeeded; its cleanup cannot be proven.
                assert recorded["exit_code"] == 0 and "worker started" in recorded["stdout"], (mode, recorded)
                assert child.returncode == 1, (mode, child.returncode, recorded)
                assert recorded["cleanup_verified"] is False and recorded["outcome"] == "FAIL", (mode, recorded)
                assert "observation incomplete" in recorded["stderr"], (mode, recorded)
                # No unproven identity was signalled: the worker is still
                # running and never saw SIGTERM.
                assert not Path(str(ready) + ".terminated").exists(), (mode, recorded)
                stat = Path(f"/proc/{pid}/stat").read_text()
                assert stat.rsplit(")", 1)[1].split()[0] != "Z", (mode, stat)
                assert os.readlink(f"/proc/{pid}/cwd") == str(root), mode
            finally:
                if pid is None and ready.exists():
                    pid = int(ready.read_text())
                if pid is not None:
                    # Our own fixture worker, identified by its cwd under the
                    # private root it was started in.
                    try:
                        if os.readlink(f"/proc/{pid}/cwd") == str(root):
                            os.kill(pid, signal.SIGKILL)
                    except OSError:
                        pass
                    deadline = time.monotonic() + 5
                    while time.monotonic() < deadline and proc_state(pid) not in ("gone", "Z"):
                        time.sleep(0.02)


def darwin_process_observation_self_test(harness, scratch):
    """An unrelated refused Darwin process does not poison a snapshot.

    Full BSD info is refused for other users' and protected processes on
    macOS, while the short BSD info that proves parent and owner stays
    readable. A refused descendant, or a refused process of this user
    (which may be a detached worker under an owned root), stays unknown.
    Drives the public run() boundary plus the snapshot/settle boundaries.
    """
    if sys.platform != "darwin":
        print("darwin process observation regression: NOT_RUN (not a Darwin host)", flush=True)
        return
    qa = runpy.run_path(str(harness))
    darwin = qa["_DARWIN_PROC"]
    if not darwin or darwin["_libproc_handle"]() is None:
        print("darwin process observation regression: NOT_RUN (no libproc on this host)", flush=True)
        return
    print("darwin process observation regression", flush=True)
    original_identity = darwin["darwin_identity"]

    def deny_only(pid):
        def fake_identity(candidate, with_cmdline=True):
            if candidate == pid:
                darwin["DARWIN_DENIED"].append(
                    (f"process info for process {pid} failed: Operation not permitted",
                     errno.EPERM))
                return None
            return original_identity(candidate, with_cmdline)
        darwin["darwin_identity"] = fake_identity

    try:
        # PID 1 is another user's process and not a descendant: its
        # refusal is irrelevant and must not raise.
        deny_only(1)
        table = qa["_proc_snapshot"]()
        assert os.getpid() in table, "snapshot lost this process"
        darwin["darwin_identity"] = original_identity

        # A refusal that clears on a re-read is transient: a process that
        # is gone by the second read, or readable on it, does not poison the
        # table or the per-pid state.
        with sleeper() as child:
            refusals = {"left": 2}

            def refuse_then_read(candidate, with_cmdline=True):
                if candidate == child.pid and refusals["left"] > 0:
                    refusals["left"] -= 1
                    darwin["DARWIN_DENIED"].append(
                        (f"process info for process {candidate} failed: Operation not permitted",
                         errno.EPERM))
                    return None
                return original_identity(candidate, with_cmdline)
            darwin["darwin_identity"] = refuse_then_read
            assert child.pid in qa["_proc_snapshot"](), "a transient refusal poisoned the snapshot"
            assert refusals["left"] == 0, "the refused descendant was not read again"
            refusals["left"] = 2
            seen = qa["_proc_identity"](child.pid)
            assert seen is not None and seen["pid"] == child.pid, "a transient refusal hid the descendant"
            darwin["darwin_identity"] = original_identity

        # A refused process that exits before its short info is read is gone.
        original_short = darwin["_darwin_short_info"]
        try:
            deny_only(1)
            darwin["_darwin_short_info"] = lambda pid: None
            qa["_proc_snapshot"]()
        finally:
            darwin["_darwin_short_info"] = original_short
            darwin["darwin_identity"] = original_identity

        # A live descendant that becomes unreadable is unknown, never gone.
        with sleeper() as child:
            observed = qa["_proc_identity"](child.pid)
            assert observed is not None, "descendant fixture was not observed"
            deny_only(child.pid)
            try:
                qa["_proc_snapshot"]()
            except qa["ProcessObservationUnavailable"]:
                pass
            else:
                raise AssertionError("unreadable descendant did not leave the snapshot incomplete")
            assert qa["_proc_state"](child.pid, observed["starttime"]) == "unknown", (
                "unreadable descendant was reported gone")
            assert child.poll() is None, "unreadable descendant was signalled or exited"
            darwin["darwin_identity"] = original_identity

        # An interpreter path longer than the whole recorded command line does
        # not hide a held worker's marker, and gives no marker to another
        # process. The shell keeps the long name it is started under.
        interpreter = "/" + "long-interpreter-directory/" * 10 + "sh"
        assert len(interpreter) >= 200, interpreter
        for script, held in (("# qa-held-worker\nread line", True), ("read line", False)):
            child = subprocess.Popen([interpreter, "-c", script], executable="/bin/sh",
                                     stdin=subprocess.PIPE)
            try:
                seen = qa["_proc_identity"](child.pid)
                assert seen is not None and ("qa-held-worker" in seen["cmdline"]) is held, (held, seen)
            finally:
                child.kill()
                child.communicate(timeout=5)

        # A detached worker under an owned root, owned by this user and
        # unreadable, leaves settlement incomplete and is not signalled.
        with fixture_repo(scratch, "darwin-denial", directories=[]) as root:
            root = root.resolve()
            ready = root / "worker.ready"
            subprocess.run([sys.executable, "-c", DENIAL_WORKER, str(root), str(ready)],
                           capture_output=True, text=True, timeout=30, check=True)
            worker_pid = int(ready.read_text())
            try:
                deny_only(worker_pid)
                settlement = qa["settle_detached_workers_under"](root, deadline_s=0.2, kill_grace_s=0.2)
                assert settlement["observation_complete"] is False, settlement
                assert all(worker.get("exited") is not True for worker in settlement["workers"]), settlement
                assert not Path(str(ready) + ".terminated").exists(), settlement
                os.kill(worker_pid, 0)
            finally:
                darwin["darwin_identity"] = original_identity
                try:
                    os.kill(worker_pid, signal.SIGKILL)
                except OSError:
                    pass
    finally:
        darwin["darwin_identity"] = original_identity

    # The public supervised-command boundary: this host's unrelated
    # refused processes must not turn an exit-0 command into a failure.
    with fixture_repo(scratch, "darwin-run", directories=[]) as temp:
        evidence = qa["run"]([sys.executable, "-c", "print('done')"],
                             cwd=temp, env=qa["isolated_environment"](temp))
        assert evidence["exit_code"] == 0 and evidence["cleanup_verified"] is True, evidence
        assert evidence["outcome"] == "PASS", evidence


# A fixture `orbit web serve`. Its responses name the workspace and task the
# builtin checks. `descendant-pipe` also starts a detached descendant that
# keeps the server's output pipe open long after the server exits.
DASHBOARD_ORBIT = r"""
import http.server, json, os, subprocess, sys
args = sys.argv[1:]
assert args[2:4] == ["web", "serve"], args
port = int(args[args.index("--port") + 1])
mode = os.environ["QA_DASHBOARD_MODE"]
if mode == "descendant-pipe":
    subprocess.Popen([sys.executable, "-c",
                      "import os, sys, time; os.setsid(); "
                      "open(sys.argv[1], 'w').write(str(os.getpid())); end = time.monotonic() + 45\n"
                      "while time.monotonic() < end and not os.path.exists(sys.argv[1] + '.release'):\n"
                      "    time.sleep(.05)",
                      os.environ["QA_DASHBOARD_HOLDER"]])
shape = os.environ.get("QA_DASHBOARD_SHAPE", "valid")
# The real API shapes: a bare array of workspace rows with a `root`, and a
# task envelope whose `items` hold the rows. Each other shape breaks one
# contract and, where it can, plants the expected identifier elsewhere.
health = {"health-starting": "starting", "health-prefix": "ok but starting"}.get(shape, "ok")
root = {"wrong-root": os.getcwd() + "-other", "no-root": None}.get(shape, os.getcwd())
row = {"id": "ws-1", "name": os.getcwd(), "orbit_dir": os.getcwd() + "/.orbit"}
if root is not None:
    row["root"] = root
if shape == "root-in-other-field":
    row.pop("root", None)
    row["root_note"] = os.getcwd()
task_id = {"wrong-task": "QAF-2"}.get(shape, "QAF-1")
task_row = {"id": task_id, "title": "QAF-1 mentioned only in the title"}
tasks = {"items": [task_row], "total": 1}
if shape == "tasks-bare-list":
    tasks = [task_row]
if shape == "task-in-other-field":
    tasks = {"items": [{"id": "QAF-2", "title": "QAF-1"}], "total": 1, "echo": "QAF-1"}
body = {"/healthz": health,
        "/api/workspaces": json.dumps([row]),
        "/api/tasks": json.dumps(tasks)}

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        payload = body.get(self.path, "").encode()
        if self.path == "/api/tasks" and shape in ("short-body", "tasks-500"):
            # A truncated or refused task listing ends the stand-in so the
            # probe reports its last error instead of polling to its deadline.
            self.send_response(500 if shape == "tasks-500" else 200)
            self.send_header("Content-Length",
                             str(len(payload) if shape == "tasks-500" else len(payload) + 16))
            self.end_headers()
            self.wfile.write(payload)
            self.wfile.flush()
            os._exit(3)
        self.send_response(200 if payload else 404)
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *_):
        pass

http.server.HTTPServer(("127.0.0.1", port), Handler).serve_forever()
"""


# Synthetic diagnostics only: reserved example hosts and documentation addresses.
INSTALL_REDACTION_NPM = r"""
import sys
print("SKIP: registry unreachable at https://user:hunter2@registry.example.test/pkg?x=1", file=sys.stderr)
print("DEFERRED: proxy 192.0.2.7 refused the connection")
print("skipping optional dependency, Authorization: Bearer synthetic-value")
print("npm http fetch GET 200 https://registry.example.test/left-pad 12ms")
print("npm warn config //registry.example.test/:_authToken=synthetic-value", file=sys.stderr)
"""


def website_install_redaction_self_test(harness, scratch):
    """No report projection of the npm install keeps raw URLs, addresses or credentials."""
    qa = runpy.run_path(str(harness))
    raw = ("registry.example.test", "192.0.2.7", "hunter2", "synthetic-value")
    notices = {"SKIP:", "DEFERRED:", "skipping"}
    for refuse_cleanup in (False, True):
        print(f"website install redaction regression: cleanup_refused={refuse_cleanup}", flush=True)
        with fixture_repo(scratch, "install", directories=["repo/website", "bin", "work"],
                          npm=INSTALL_REDACTION_NPM) as temp:
            temp = temp.resolve()
            repo = temp / "repo"
            (repo / "website/package.json").write_text("{}")
            (repo / "CHANGELOG.md").write_text("fixture changelog")
            qa["_LOCAL_COMMAND_CLEANUP"].clear()
            try:
                with cleanup_refusal(refuse_cleanup):
                    evidence = qa["website_build_evidence"](repo, temp / "work", fixture_env(temp), ["true"])
                preparation = evidence["preparation"]
                projections = {"preparation": preparation,
                               "unverified_commands": qa["unverified_local_commands"](),
                               "notices": qa["execution_notices"](evidence)}
                for name, value in projections.items():
                    text = json.dumps(value)
                    assert not any(item in text for item in raw), (name, value)
                # Classification survives: each notice keeps its marker.
                markers = {marker for marker in notices
                           if any(item.lower().startswith(marker.lower())
                                  for item in preparation["capability_notices"])}
                assert markers == notices, preparation["capability_notices"]
                assert preparation["command"] == ["npm", "--prefix", "website", "ci"], preparation
                expected_exit = None if refuse_cleanup else 0
                assert preparation["exit_code"] == expected_exit, preparation
                assert preparation["cleanup_verified"] is (not refuse_cleanup), preparation
                unverified = projections["unverified_commands"]
                if refuse_cleanup:
                    assert len(unverified) == 1 and unverified[0]["command"] == preparation["command"], unverified
                    assert unverified[0]["exit_code"] == expected_exit, unverified
                    assert "fixture cleanup refusal" in unverified[0]["stderr"], unverified
                else:
                    assert unverified == [], projections
            finally:
                qa["_LOCAL_COMMAND_CLEANUP"].clear()


def dashboard_builtin_self_test(harness, scratch):
    """The dashboard builtin is bounded and reports teardown honestly."""
    qa = runpy.run_path(str(harness))
    with fixture_repo(scratch, "dashboard", directories=["workspace"]) as temp:
        temp = temp.resolve()
        orbit = script(temp / "orbit", DASHBOARD_ORBIT)
        holder = temp / "holder.pid"
        assertions = ["healthz-is-ready", "workspace-api-identifies-bound-checkout",
                      "task-api-reads-persisted-task"]

        def boundary(mode, shape="valid"):
            env = {**os.environ, "TMPDIR": str(temp), "QA_DASHBOARD_HOLDER": str(holder),
                   "QA_DASHBOARD_MODE": mode, "QA_DASHBOARD_SHAPE": shape}
            return qa["dashboard_api_boundary"](str(orbit), temp / "home", temp / "workspace", env,
                                                "QAF-1", "fixture-candidate")

        # Each response contract is judged alone: breaking one fails the row
        # even when the workspace path and task ID appear in another field.
        for shape in ("health-starting", "health-prefix", "no-root", "wrong-root",
                      "root-in-other-field", "wrong-task", "task-in-other-field",
                      "tasks-bare-list"):
            print(f"dashboard builtin negative control: {shape}", flush=True)
            result = boundary("ready", shape)
            assert result["outcome"] == "FAIL" and result["assertions"] == [], (shape, result)
            assert result["cleanup_verified"] is True, (shape, result)

        def assertion_text(result):
            return "\n".join(line for line in result["stderr"].splitlines()
                             if line.startswith("assertion: "))

        # A body shorter than its Content-Length reaches the probe as an
        # IncompleteRead, which the probe must name instead of dying on; an
        # HTTP 500 control keeps naming its observed request error.
        for shape, error_name in (("short-body", "IncompleteRead"), ("tasks-500", "HTTPError")):
            print(f"dashboard builtin request-error control: {shape}", flush=True)
            result = boundary("ready", shape)
            text = assertion_text(result)
            assert result["outcome"] == "FAIL" and result["assertions"] == [], (shape, result)
            assert result["cleanup_verified"] is True, (shape, result)
            assert error_name in text and "server exit status=3" in text, (shape, text, result)
        # A missing binary never starts the server: the probe reports no
        # diagnostics, so the refusal must say it did not report rather than
        # present unobserved values as an outcome.
        print("dashboard builtin request-error control: missing-binary", flush=True)
        env = {**os.environ, "TMPDIR": str(temp), "QA_DASHBOARD_MODE": "ready"}
        result = qa["dashboard_api_boundary"](str(temp / "missing-orbit"), temp / "home",
                                              temp / "workspace", env, "QAF-1", "fixture-candidate")
        text = assertion_text(result)
        assert result["outcome"] == "FAIL" and result["assertions"] == [], result
        assert result["cleanup_verified"] is True, result
        assert "did not report" in text, (text, result)
        assert "last request error" not in text and "server exit status" not in text, (text, result)
        for mode in ("ready", "descendant-pipe", "cleanup-refused"):
            print(f"dashboard builtin regression: {mode}", flush=True)
            # macOS has no identity-bound signal, so the detached pipe holder
            # is never signalled there and cleanup stays unverified.
            holder_survives = mode == "descendant-pipe" and sys.platform == "darwin"
            started = time.monotonic()
            try:
                with cleanup_refusal(mode == "cleanup-refused"):
                    result = boundary("ready" if mode == "cleanup-refused" else mode)
                elapsed = time.monotonic() - started
                # The descendant would hold the pipe for 45 s; supervision ends it.
                assert elapsed < 40, (mode, elapsed, result)
                if holder_survives:
                    assert result["outcome"] == "FAIL" and result["assertions"] == [], (mode, result)
                    assert result["cleanup_verified"] is False, (mode, result)
                    assert "retained an output pipe" in result["stderr"], (mode, result)
                    assert "detached worker still alive" in result["stderr"], (mode, result)
                    pid = int(holder.read_text())
                    workers = [worker for worker in result["detached_workers"] if worker["pid"] == pid]
                    assert len(workers) == 1 and workers[0]["exited"] is False, (mode, pid, result)
                    assert qa["_proc_state"](pid, workers[0]["starttime"]) == "alive", (mode, pid, result)
                    continue
                assert "QAF-1" in result["stdout"], (mode, result)
                if mode == "cleanup-refused":
                    assert result["outcome"] == "FAIL" and result["assertions"] == [], (mode, result)
                    assert result["cleanup_verified"] is False, (mode, result)
                    assert "fixture cleanup refusal" in result["stderr"], (mode, result)
                else:
                    assert result["outcome"] == "PASS", (mode, result)
                    assert result["assertions"] == assertions, (mode, result)
                    assert result["cleanup_verified"] is True and result["exit_code"] == 0, (mode, result)
                if mode == "descendant-pipe":
                    pid = int(holder.read_text())
                    state = proc_state(pid)
                    assert state in ("gone", "Z"), (mode, pid, state)
            finally:
                if holder.exists():
                    try:
                        pid = int(holder.read_text())
                        if holder_survives:
                            # The fixture's holder exits on request; wait for it.
                            Path(f"{holder}.release").touch()
                            deadline = time.monotonic() + 5
                            while time.monotonic() < deadline:
                                os.kill(pid, 0)  # raises once the holder is gone
                                time.sleep(.05)
                        elif os.path.isdir("/proc") and Path(f"/proc/{pid}/cmdline").read_bytes().find(
                                str(holder).encode()) >= 0:
                            os.kill(pid, signal.SIGKILL)
                    except (OSError, ValueError):
                        pass
                    holder.unlink()
