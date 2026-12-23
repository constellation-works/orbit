"""Self-tests of builtins, packages, evidence contracts and the browser boundary."""

from __future__ import annotations

import base64
import hashlib
import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from .process import run
from .inventory import (
    candidate_source, changed_file_hashes, cli_help_children, validate_cargo_case_listing,
    validate_cargo_target, validate_inventory,
)
from .evidence import (
    finalize_result, parse_json, scenario_decision, validate_cargo_test_evidence,
    validate_node_test_evidence, validate_npm_evidence, validate_npm_result, validate_plugin_result,
)
from .capabilities import (
    browser_environment, isolated_environment, redacted_install_line, website_build_evidence,
)
from .builtin_scenarios import run_builtins
from .native_evidence import NATIVE_SOURCE_PATHS, validate_hosted_macos_evidence


def builtin_init_self_test():
    """Disposable init must skip host preparation; an init failure must halt with a reason."""
    with tempfile.TemporaryDirectory(prefix="orbit-qa-builtin-self-test-") as directory:
        temp = Path(directory)
        repo = temp / "repo"
        repo.mkdir()
        env = isolated_environment(temp)
        log = temp / "argv.log"
        stub = temp / "orbit"
        stub.write_text(
            "#!/usr/bin/env python3\n"
            "import sys\n"
            f"open({str(log)!r}, 'a').write(' '.join(sys.argv[1:]) + '\\n')\n"
            "sys.stderr.write('Linux sandbox preparation does not support this distribution')\n"
            "raise SystemExit(1)\n")
        stub.chmod(0o755)
        results, halt = run_builtins(repo, str(stub), temp, env, "self-test-candidate")
        invocations = log.read_text().splitlines()
        init_lines = [line for line in invocations if " init " in f" {line} "]
        if not init_lines or any("--skip-host-prerequisites" not in line for line in init_lines):
            raise AssertionError(f"disposable init did not skip host preparation: {init_lines}")
        init_results = [row for row in results if row["scenario"] == "isolated-cli-lifecycle"]
        if len(init_results) != 1 or init_results[0]["outcome"] != "FAIL":
            raise AssertionError("failed disposable init was not reported as a single explicit failure")
        if len(results) != 1 or not halt or "global init failed" not in halt:
            raise AssertionError("failed disposable init did not halt with an explanatory reason")
        if any(" workspace " in f" {line} " for line in invocations):
            raise AssertionError("dependent scenarios ran after a failed disposable init")


def npm_pack_shape_self_test(candidate, body):
    """Both `npm pack --json` shapes (npm 11 array, npm 12 name-keyed object) are accepted;
    anything but exactly one correctly named package is refused."""
    row = json.loads(body["pack"]["stdout"])
    row = row[0] if isinstance(row, list) else next(iter(row.values()))
    other = {**row, "name": "@invalid/cli"}
    shapes = {"array": ([row], True), "object": ({row["name"]: row}, True),
              "two-packages": ([row, other], False), "empty": ([], False),
              "object-key-mismatch": ({"@invalid/cli": row}, False),
              "object-two-packages": ({row["name"]: row, other["name"]: other}, False)}
    for shape, (stdout, accepted) in shapes.items():
        variant = json.loads(json.dumps(body))
        variant["pack"]["stdout"] = json.dumps(stdout)
        try:
            validate_npm_evidence(candidate, variant)
        except ValueError:
            if accepted:
                raise AssertionError(f"npm pack {shape} output was refused")
        else:
            if not accepted:
                raise AssertionError(f"npm pack {shape} output earned npm evidence")


def npm_package_self_test():
    """Exercise the inventory command on disposable candidate inputs, never npm publication."""
    repo = Path(__file__).resolve().parents[3]
    scratch = repo / ".orbit/tmp"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="npm-controls-", dir=scratch) as directory:
        temp = Path(directory)
        command = ["./scripts/release/smoke-npm-install.sh", "--local-package-check"]
        cases = ["valid", "malformed-npm", "malformed-server", "malformed-cargo",
                 "npm-drift", "server-drift", "registry-drift", "cargo-drift",
                 "missing-runtime", "excluded-runtime", "identity-drift", "lifecycle-scripts"]
        for case in cases:
            candidate = temp / case
            shutil.copytree(repo / "npm", candidate / "npm")
            for group in ("release", "ci"):
                (candidate / "scripts" / group).mkdir(parents=True)
            for script in ("release/smoke-npm-install.sh", "release/check_npm_package.py",
                           "ci/require-python.sh"):
                shutil.copy2(repo / "scripts" / script, candidate / "scripts" / script)
            for path in ("Cargo.toml", "server.json"):
                shutil.copyfile(repo / path, candidate / path)
            npm_path = candidate / "npm/package.json"
            server_path = candidate / "server.json"
            if case.startswith("malformed-"):
                target = {"npm": npm_path, "server": server_path, "cargo": candidate / "Cargo.toml"}[case.split("-", 1)[1]]
                target.write_text("{broken")
            elif case in ("npm-drift", "identity-drift", "excluded-runtime", "lifecycle-scripts"):
                package = json.loads(npm_path.read_text())
                if case == "npm-drift":
                    package["version"] = "0.0.1"
                elif case == "identity-drift":
                    package["name"] = "@invalid/cli"
                elif case == "excluded-runtime":
                    package["files"].remove("scripts/")
                else:
                    package["scripts"]["prepack"] = "node -e \"require('fs').writeFileSync('lifecycle-ran', 'bad')\""
                npm_path.write_text(json.dumps(package))
            elif case in ("server-drift", "registry-drift"):
                server = json.loads(server_path.read_text())
                target = server if case == "server-drift" else server["packages"][0]
                target["version"] = "0.0.1"
                server_path.write_text(json.dumps(server))
            elif case == "cargo-drift":
                (candidate / "Cargo.toml").write_text('[workspace.package]\nversion = "0.0.1"\n')
            elif case == "missing-runtime":
                (candidate / "npm/bin/orbit.js").rename(candidate / "removed-orbit.js")
            env = isolated_environment(temp / f"env-{case}")
            evidence = run(command, cwd=candidate, env=env)
            failure = None
            assertions = []
            try:
                assertions = validate_npm_result(candidate, command, evidence)
            except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
                failure = str(error)
            result = finalize_result(evidence, assertions, "fixture", failure)
            if case in ("valid", "lifecycle-scripts"):
                if result["outcome"] != "PASS" or len(assertions) != 2:
                    raise AssertionError(f"local candidate package failed: {result}")
                if (candidate / "npm/lifecycle-ran").exists():
                    raise AssertionError("candidate npm packaging executed a lifecycle script")
                # The retained tarball and metadata are independently checked on consumption.
                body = json.loads(evidence["stdout"])
                npm_pack_shape_self_test(candidate, body)
                body["archive"]["sha256"] = "0" * 64
                try:
                    validate_npm_evidence(candidate, body)
                except ValueError:
                    pass
                else:
                    raise AssertionError("altered archive evidence earned npm assertions")
            elif evidence["exit_code"] == 0 or result["outcome"] != "FAIL" or assertions:
                raise AssertionError(f"broken candidate earned npm assertions: {case}: {result}")
        predicate = run(["./scripts/release/smoke-npm-install.sh", "--dry-run-version-assertion"],
                        cwd=temp / "malformed-npm", env=env)
        try:
            validate_npm_result(temp / "malformed-npm",
                                ["./scripts/release/smoke-npm-install.sh", "--dry-run-version-assertion"], predicate)
        except ValueError:
            pass
        else:
            raise AssertionError("constant version self-test certified candidate packaging")
        if predicate["exit_code"] != 0:
            raise AssertionError("narrow version predicate self-test regressed")
        try:
            validate_npm_result(temp / "valid", command, predicate)
        except ValueError:
            pass
        else:
            raise AssertionError("exit-zero predicate output substituted for candidate evidence")


def plugin_install_self_test():
    """The plugin refusal assertion is earned only by exercising a refusal."""
    repo = Path(__file__).resolve().parents[3]
    scratch = repo / ".orbit/tmp"
    scratch.mkdir(parents=True, exist_ok=True)
    command = ["./scripts/plugins/smoke-plugin-install.sh"]
    env = isolated_environment(scratch / "plugin-self-test-env")
    evidence = run(command, cwd=repo, env=env)
    assertions = validate_plugin_result(repo, command, evidence)
    result = finalize_result(evidence, assertions, "fixture")
    if result["outcome"] != "PASS" or assertions != [
            "plugin-installs-from-candidate-assets", "plugin-invalid-install-is-refused"]:
        raise AssertionError(f"valid plugin candidate failed: {result}")
    # Exit-zero output without the refusal exercise earns nothing.
    synthetic = {"exit_code": 0, "stderr": "",
                 "stdout": "Claude Code and Codex scratch installs expose Orbit MCP and skill assets\n"}
    try:
        validate_plugin_result(repo, command, synthetic)
    except ValueError:
        pass
    else:
        raise AssertionError("plugin refusal assertion was earned without a refusal")
    # Refusal-disabled mutation: validators that always succeed must make
    # the copied smoke fail, so it cannot earn the assertion.
    with tempfile.TemporaryDirectory(prefix="plugin-controls-", dir=scratch) as directory:
        candidate = Path(directory) / "candidate"
        (candidate / "scripts/plugins").mkdir(parents=True)
        shutil.copytree(repo / "plugin", candidate / "plugin")
        shutil.copytree(repo / "npm", candidate / "npm")
        (candidate / ".claude-plugin").mkdir()
        (candidate / ".agents/plugins").mkdir(parents=True)
        shutil.copy2(repo / ".claude-plugin/marketplace.json",
                     candidate / ".claude-plugin/marketplace.json")
        shutil.copy2(repo / ".agents/plugins/marketplace.json",
                     candidate / ".agents/plugins/marketplace.json")
        shutil.copy2(repo / "scripts/plugins/smoke-plugin-install.sh",
                     candidate / "scripts/plugins/smoke-plugin-install.sh")
        for name in ("validate-codex-plugin.sh", "validate-agent-plugin.sh",
                     "sync-plugin-skills.sh"):
            stub = candidate / "scripts/plugins" / name
            stub.write_text("#!/usr/bin/env bash\nexit 0\n")
            stub.chmod(0o755)
        mutated = run(command, cwd=candidate, env=env)
        if mutated["exit_code"] == 0:
            raise AssertionError("refusal-disabled plugin smoke still succeeded")
        try:
            validate_plugin_result(candidate, command, mutated)
        except ValueError:
            pass
        else:
            raise AssertionError("refusal-disabled plugin smoke earned assertions")

        # Restore the real validators and skill sync. Suppress only the Agent
        # Plugins validator's cross-manifest parity check in this disposable
        # copy, so a valid semver mismatch reaches the installed Cursor check.
        for name in ("validate-codex-plugin.sh", "validate-agent-plugin.sh",
                     "plugin_validation.py", "sync-plugin-skills.sh"):
            shutil.copy2(repo / "scripts/plugins" / name, candidate / "scripts/plugins" / name)
        skills = candidate / "crates/orbit-core/assets/skills"
        skills.parent.mkdir(parents=True)
        shutil.copytree(repo / "crates/orbit-core/assets/skills", skills)
        validator = candidate / "scripts/plugins/validate-agent-plugin.sh"
        source = validator.read_text()
        parity = "    if len(distinct) > 1:\n"
        if source.count(parity) != 1:
            raise AssertionError("cannot isolate the source validator parity branch")
        validator.write_text(source.replace(parity, "    if False and len(distinct) > 1:\n"))

        matching = run(command, cwd=candidate, env=env)
        validate_plugin_result(candidate, command, matching)
        manifest = candidate / "plugin/plugin.json"
        payload = json.loads(manifest.read_text())
        payload["version"] = "0.0.0" if payload["version"] != "0.0.0" else "0.0.1"
        manifest.write_text(json.dumps(payload))

        def require_cursor_mismatch(evidence):
            if (evidence["exit_code"] == 0
                    or "Cursor: plugin.json version does not match the installed package"
                    not in evidence["stderr"]
                    or "plugin-invalid-install-is-refused: invalid plugin candidate refused"
                    not in evidence["stdout"]):
                raise AssertionError(f"Cursor installed version mismatch not detected: {evidence}")

        require_cursor_mismatch(run(command, cwd=candidate, env=env))

        # Mutation control: without the installed-asset assertion, the same
        # fixture must no longer satisfy the expected mismatch outcome.
        smoke = candidate / "scripts/plugins/smoke-plugin-install.sh"
        source = smoke.read_text()
        assertion = ('if cursor_manifest.get("version") != version:\n'
                     '    raise SystemExit("Cursor: plugin.json version does not match the installed package")\n')
        if source.count(assertion) != 1:
            raise AssertionError("cannot remove the Cursor version assertion for mutation control")
        smoke.write_text(source.replace(assertion, ""))
        without_assertion = run(command, cwd=candidate, env=env)
        if without_assertion["exit_code"] != 0:
            raise AssertionError(f"version assertion mutation failed earlier: {without_assertion}")
        try:
            require_cursor_mismatch(without_assertion)
        except AssertionError:
            pass
        else:
            raise AssertionError("mismatch fixture passed with the Cursor version assertion removed")


def retired_case_self_test():
    """The three reconciled identities stay executable dispositions, and a bad one cannot validate."""
    repo = Path(__file__).resolve().parents[3]
    inventory_path = repo / "scripts/qa/qa-full-sweep-inventory.json"
    if not inventory_path.is_file():
        raise AssertionError("retired-case self-test requires the workspace inventory")
    inventory = json.loads(inventory_path.read_text())
    errors, _surfaces = validate_inventory(repo, inventory)
    if errors:
        raise AssertionError("current inventory failed validation: " + "; ".join(errors))
    expected = {
        "mcp_roundtrip::mcp_task_eligible_is_advertised_read_only_and_answers_over_stdio":
            "verified-equivalent",
        "mcp_roundtrip::upgrade::a_pending_breaking_switch_waits_for_live_processes_to_yield_at_safe_points":
            "verified-equivalent",
        "application::task::tests::final_recovery::shipped_final_recovery_activity_offers_exactly_the_typed_decisions":
            "standards-excluded",
    }
    found = {}
    for scenario in inventory["scenarios"]:
        gaps = scenario.get("coverage_gaps") or {}
        for name in expected:
            if name in gaps:
                raise AssertionError(f"{name} is still an unresolved coverage gap")
        for case in scenario.get("retired_cases") or []:
            found[case["retired"]] = case["disposition"]
            if case["disposition"] == "standards-excluded" and "AGENTS.md" not in case["reason"]:
                raise AssertionError(f"{case['retired']} standards exclusion does not cite AGENTS.md")
            if not case.get("guarantee", "").strip():
                raise AssertionError(f"{case['retired']} has no observable guarantee")
    missing = [name for name, disposition in expected.items() if found.get(name) != disposition]
    if missing:
        raise AssertionError(f"retired identities are not disposed as required: {missing}")

    def mutate(edit):
        broken = json.loads(json.dumps(inventory))
        edit(broken)
        observed, _surfaces = validate_inventory(repo, broken)
        return observed

    def scenario(broken, identifier):
        return next(item for item in broken["scenarios"] if item["id"] == identifier)

    def retired(broken, identifier, name):
        return next(case for case in scenario(broken, identifier)["retired_cases"] if case["retired"] == name)

    def expect(errors, phrase):
        if not any(phrase in error for error in errors):
            raise AssertionError(f"expected {phrase!r} in {errors}")

    eligible = "mcp_roundtrip::mcp_task_eligible_is_advertised_read_only_and_answers_over_stdio"
    switch = "mcp_roundtrip::upgrade::a_pending_breaking_switch_waits_for_live_processes_to_yield_at_safe_points"
    activity = "application::task::tests::final_recovery::shipped_final_recovery_activity_offers_exactly_the_typed_decisions"

    expect(mutate(lambda body: retired(body, "mcp-process-boundary", eligible).update(disposition="wontfix")),
           "invalid disposition")

    def overlap(body):
        case = retired(body, "mcp-process-boundary", eligible)
        scenario(body, "mcp-process-boundary")["coverage_gaps"] = {case["retired"]: "still required"}

    expect(mutate(overlap), "unresolved coverage gap")

    def reselect(body):
        case = retired(body, "mcp-process-boundary", switch)
        case["command"] = [*case["command"], case["retired"]]

    expect(mutate(reselect), "reselects the retired identity")
    expect(mutate(lambda body: retired(body, "final-recovery-decision-applier", activity).update(
        reason="the pin was removed")), "must cite AGENTS.md")

    def strip(body):
        case = retired(body, "final-recovery-decision-applier", activity)
        for key in ("required_tests", "required_rows", "command", "command_tests", "command_rows"):
            case.pop(key, None)

    expect(mutate(strip), "names no surviving executable selection")

    def orphan_command_tests(body):
        case = retired(body, "final-recovery-decision-applier", activity)
        case.pop("command", None)

    expect(mutate(orphan_command_tests), "command_tests or command_rows require an executable command")

    def null_command(body):
        case = retired(body, "final-recovery-decision-applier", activity)
        case["command"] = None

    expect(mutate(null_command), "command_tests or command_rows require an executable command")

    def orphan_command_rows(body):
        case = retired(body, "final-recovery-decision-applier", activity)
        case.pop("command", None)
        case.pop("command_tests", None)

    expect(mutate(orphan_command_rows), "command_tests or command_rows require an executable command")
    expect(mutate(lambda body: retired(body, "mcp-process-boundary", eligible).update(notes="extra")),
           "unknown keys")


def npm_tarball_bytes(name: str) -> bytes:
    body = json.dumps({"name": name, "version": "1.0.0"}).encode()
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        member = tarfile.TarInfo("package/package.json")
        member.size = len(body)
        archive.addfile(member, io.BytesIO(body))
    return buffer.getvalue()


def write_website_install_fixture(repo: Path, name: str, registry: str, tarball: bytes, token: str = ""):
    """Write a candidate website whose lockfile pins one dependency on the given registry."""
    website = repo / "website"
    website.mkdir(parents=True)
    dependencies = {name: "1.0.0"}
    (website / "package.json").write_text(json.dumps({
        "name": "qa-website-install", "version": "1.0.0", "dependencies": dependencies,
        "scripts": {"build": "node build.cjs"}}))
    integrity = "sha512-" + base64.b64encode(hashlib.sha512(tarball).digest()).decode()
    resolved = f"{registry}{name}/-/{name}-1.0.0.tgz" + (f"?token={token}" if token else "")
    (website / "package-lock.json").write_text(json.dumps({
        "name": "qa-website-install", "version": "1.0.0", "lockfileVersion": 3,
        "packages": {"": {"name": "qa-website-install", "version": "1.0.0", "dependencies": dependencies},
                     f"node_modules/{name}": {"version": "1.0.0", "resolved": resolved, "integrity": integrity}}}))
    (website / "build.cjs").write_text(
        "const fs = require('node:fs'); fs.mkdirSync('dist'); fs.writeFileSync('dist/built', 'built');\n")
    (repo / "CHANGELOG.md").write_text("fixture changelog\n")


def website_install_evidence_self_test():
    """Attribute one stalled and one successful `npm ci` on a loopback registry.

    The stalled registry accepts the tarball request and never answers, the
    symptom of the production stall. Both installs use the production function
    with an isolated home and cache; only the registry env is added. Returns the
    report rows so a demonstration can keep them.
    """
    release = threading.Event()
    ok_tarball = npm_tarball_bytes("ok-dep")

    class RegistryHandler(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path.startswith("/stalled-dep/"):
                release.wait(60)
                return
            if not self.path.startswith("/ok-dep/-/ok-dep-1.0.0.tgz"):
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(len(ok_tarball)))
            self.end_headers()
            self.wfile.write(ok_tarball)

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), RegistryHandler)
    serving = threading.Thread(target=server.serve_forever, daemon=True)
    serving.start()
    registry = f"http://127.0.0.1:{server.server_address[1]}/"
    secret = "planted-registry-token"
    command = ["npm", "--prefix", "website", "run", "build"]
    try:
        with tempfile.TemporaryDirectory(prefix="orbit-qa-website-install-") as tmp:
            base = Path(tmp)

            def scenario_env(name):
                temp = base / name
                temp.mkdir()
                # Only the loopback registry and quiet flags are added; no global npm config is read.
                env = {**isolated_environment(temp, {"PATH": os.environ.get("PATH", "")}),
                       "npm_config_registry": registry, "npm_config_audit": "false",
                       "npm_config_fund": "false", "npm_config_update_notifier": "false"}
                return temp, env

            stall_temp, stall_env = scenario_env("stall")
            stall_repo = base / "stall-candidate"
            write_website_install_fixture(stall_repo, "stalled-dep", registry, b"", token=secret)
            stalled = website_build_evidence(stall_repo, stall_temp, stall_env, command, install_timeout=6)
            prep = stalled["preparation"]
            if stalled["outcome"] != "FAIL" or prep["outcome"] != "FAIL" or prep["timed_out"] is not True:
                raise AssertionError(f"stalled install was not attributed as a timeout: {prep!r}")
            if prep["timeout_seconds"] != 6 or prep["duration_seconds"] < 6:
                raise AssertionError(f"stalled install duration does not reflect its hard timeout: {prep!r}")
            if not any("timeout after 6s" in line for line in prep["stderr_tail"]):
                raise AssertionError(f"stalled install omitted its timeout reason: {prep['stderr_tail']!r}")
            progress = prep["last_progress"]
            if not progress.get("available") or not any("stalled-dep" in line for line in progress["lines"]):
                raise AssertionError(f"stalled install shows no last progress: {progress!r}")
            if (stall_temp / "website-validation/website/dist").exists():
                raise AssertionError("stalled install still ran the build")

            ok_temp, ok_env = scenario_env("success")
            ok_repo = base / "success-candidate"
            write_website_install_fixture(ok_repo, "ok-dep", registry, ok_tarball)
            done = website_build_evidence(ok_repo, ok_temp, ok_env, command)
            ok_prep = done["preparation"]
            if done["outcome"] != "PASS" or ok_prep["outcome"] != "PASS" or ok_prep["timed_out"] is not False:
                raise AssertionError(f"successful install did not pass: {ok_prep!r}")
            if ok_prep["exit_code"] != 0 or ok_prep["duration_seconds"] <= 0:
                raise AssertionError(f"successful install lacks its own exit and duration: {ok_prep!r}")
            if not ok_prep["last_progress"].get("available"):
                raise AssertionError(f"successful install shows no last progress: {ok_prep['last_progress']!r}")
            if (ok_temp / "website-validation/website/dist/built").read_text() != "built":
                raise AssertionError("successful install did not reach the build")

            for label, row in (("stalled", stalled), ("successful", done)):
                text = json.dumps(row, sort_keys=True)
                for leaked in (secret, registry, "127.0.0.1", "http://"):
                    if leaked in text:
                        raise AssertionError(f"{label} install leaked {leaked!r} into release evidence")

        samples = {
            "npm http fetch GET 200 https://user:pw-leak@registry.example.invalid/pkg 9ms": ["pw-leak", "registry.example"],
            "connect ETIMEDOUT 10.1.2.3:443": ["10.1.2.3"],
            "tarball from [2001:db8::7]:443": ["2001:db8"],
            "authorization: Bearer header-leak": ["header-leak"],
        }
        for raw, forbidden in samples.items():
            redacted = redacted_install_line(raw)
            for needle in forbidden:
                if needle in redacted:
                    raise AssertionError(f"install redaction kept {needle!r}: {redacted!r}")
        return {"stalled": stalled, "success": done}
    finally:
        release.set()
        server.shutdown()
        server.server_close()
        serving.join(timeout=5)


def contract_self_test():
    """Output, evidence and decision contracts over synthetic records."""
    grouped = "Usage: orbit task <COMMAND>\n\nTasks:\n  add  Create task\nHealth:\n  recheck-blocked\n               Requeue\nOptions:\n  --json\nExamples:\n  orbit task add\n"
    if cli_help_children(grouped) != ["add", "recheck-blocked"]:
        raise AssertionError("grouped CLI help omitted commands or admitted examples")
    optional = "Usage: orbit doctor [OPTIONS] [COMMAND]\nCommands:\n  providers  Diagnose providers\n  fs-access  Inspect filesystem boundary\n"
    if cli_help_children(optional) != ["providers", "fs-access"]:
        raise AssertionError("optional CLI subcommands were omitted from discovery")
    continued = optional.replace("Usage: orbit doctor [OPTIONS] [COMMAND]", "Usage: orbit doctor [OPTIONS]\n       orbit doctor <COMMAND>")
    if cli_help_children(continued) != ["providers", "fs-access"]:
        raise AssertionError("continued CLI usage omitted focused doctor commands")
    if cli_help_children("Usage: orbit task show <ID>\nArguments:\n  id  Task ID\n"):
        raise AssertionError("leaf CLI arguments were mistaken for commands")
    command = ["cargo", "test", "--lib", "renamed_filter"]
    # The three non-empty fixtures each carry a valid target announcement and
    # an outer `running` frame, so each reaches the guard it names: removing
    # the zero-passing, FAILED-summary or malformed-summary guard lets its
    # fixture pass. The empty-output fixture has no outer report at all, so
    # it is rejected by the generic missing-report precondition instead.
    cargo_stderr = "     Running unittests src/lib.rs (target/debug/deps/fixture)\n"
    for output in ("",
                   "running 0 tests\n"
                   "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
                   "running 1 test\ntest first ... ok\n"
                   "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n"
                   "test result: truncated",
                   "running 2 tests\ntest first ... ok\ntest second ... FAILED\n"
                   "test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s"):
        try:
            validate_cargo_test_evidence(command, {"stdout": output, "stderr": cargo_stderr, "exit_code": 0})
        except ValueError:
            continue
        raise AssertionError(f"vacuous or failed cargo evidence passed: {output!r}")
    completed_tests = {"stdout": "running 4 tests\ntest first ... ok\ntest second ... ok\ntest third ... ok\ntest fourth ... ignored\ntest result: ok. 3 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s",
                       "stderr": "     Running unittests src/lib.rs (target/debug/deps/fixture)\n", "exit_code": 0}
    validate_cargo_test_evidence(command, completed_tests)
    if completed_tests["test_counts"] != {"passed": 3, "failed": 0, "ignored": 1, "suites": 1}:
        raise AssertionError("completed Rust test counts were not retained")
    unrelated = {"stdout": "running 1 test\ntest unrelated ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
                 "stderr": "     Running unittests src/lib.rs (target/debug/deps/fixture)\n", "exit_code": 0}
    try:
        validate_cargo_test_evidence(command, unrelated, ["required_behavior"])
    except ValueError:
        pass
    else:
        raise AssertionError("an unrelated passing test earned the scenario's assertions")
    named = {"stdout": "running 1 test\ntest required_behavior ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
             "stderr": "     Running unittests src/lib.rs (target/debug/deps/fixture)\n", "exit_code": 0}
    validate_cargo_test_evidence(command, named, ["required_behavior"])
    if named["passing_tests"] != ["required_behavior"]:
        raise AssertionError("named behavioral evidence was not retained")
    node_command = ["node", "--test", "--test-reporter=tap", "fixture.test.mjs"]
    executed_tap = ("TAP version 13\nok 1 - mock case\nok 2 - browser case executes\n"
                    "1..2\n# tests 2\n# pass 2\n# fail 0\n# skipped 0\n")
    node_evidence = {"stdout": executed_tap, "stderr": "", "exit_code": 0}
    validate_node_test_evidence(node_command, node_evidence, ["browser case executes"])
    if node_evidence["executed_cases"] != ["browser case executes", "mock case"]:
        raise AssertionError("executed Node cases were not retained")
    for tap, label in (
            (executed_tap.replace("ok 2 - browser case executes", "ok 2 - browser case executes # SKIP"), "skipped"),
            (executed_tap.replace("browser case executes", "renamed case"), "missing"),
            (executed_tap.replace("ok 2 - browser case executes", "not ok 2 - browser case executes"), "failed")):
        try:
            validate_node_test_evidence(node_command, {"stdout": tap, "stderr": "", "exit_code": 0},
                                        ["browser case executes"])
        except ValueError:
            continue
        raise AssertionError(f"{label} Node case earned measurement evidence")
    packages = {"fixture": [{"name": "boundary", "kind": ["test"]},
                            {"name": "fixture", "kind": ["lib"], "test": True}]}
    for selector in (["--test", "boundary"], ["--lib"]):
        validate_cargo_target(["cargo", "test", "-p", "fixture", *selector], packages)
    for command in (["cargo", "test", "-p", "fixture", "--test", "retired"],
                    ["cargo", "test", "-p", "missing", "--lib"],
                    ["cargo", "test", "-p", "fixture"],
                    ["cargo", "test", "--test", "boundary"]):
        try:
            validate_cargo_target(command, packages)
        except ValueError:
            continue
        raise AssertionError(f"invalid Cargo target selection passed: {command}")
    for listing in ({"exit_code": 0, "stdout": "0 tests, 0 benchmarks", "stderr": ""},
                    {"exit_code": 0, "stdout": "unrelated: test\n", "stderr": ""},
                    {"exit_code": 1, "stdout": "required_behavior: test\n", "stderr": "failed"},
                    {"exit_code": 0, "stdout": "required_behavior: test\n", "stderr": "",
                     "output_truncated": True}):
        try:
            validate_cargo_case_listing(listing, ["required_behavior"])
        except ValueError:
            continue
        raise AssertionError(f"invalid Cargo case discovery passed: {listing}")
    validate_cargo_case_listing({"exit_code": 0, "stdout": "module::required_behavior: test\n",
                                 "stderr": "", "cleanup_verified": True}, ["module::required_behavior"])
    inventory = {"scenarios": [{"id":"required", "required":True,
                                "assertions":["exact-json", "persisted-effect"]}],
                 "required_capability_gaps": {}}
    candidate = "candidate-a"
    valid = [{"scenario":"required", "outcome":"PASS", "candidate_id":candidate,
              "assertions":["exact-json", "persisted-effect"]}]
    if not scenario_decision(inventory, valid, candidate)[0]:
        raise AssertionError("valid evidence did not pass")
    mutations = [
        [{**valid[0], "assertions":[]}],
        [{**valid[0], "assertions":["exact-json"]}],
        [{**valid[0], "candidate_id":"stale-candidate"}],
        [valid[0], {**valid[0], "candidate_id":"stale-candidate"}],
        [{**valid[0], "outcome":"FAIL"}],
        [{**valid[0], "outcome":"NOT_RUN"}],
    ]
    for evidence in mutations:
        if scenario_decision(inventory, evidence, candidate)[0]:
            raise AssertionError(f"invalid evidence passed: {evidence}")
    with_gap = {**inventory, "required_capability_gaps":{"mcp:missing":"not exercised"}}
    if scenario_decision(with_gap, valid, candidate)[0]:
        raise AssertionError("required capability gap passed")
    coverage_gap = {"scenarios": [{**inventory["scenarios"][0], "kind": "coverage-gap",
                                   "coverage_gap": "retired case has no boundary replacement"}]}
    if scenario_decision(coverage_gap, valid, candidate)[0]:
        raise AssertionError("unrelated PASS evidence concealed a required behavioral gap")
    unresolved = {"scenarios": [{**inventory["scenarios"][0],
                                 "coverage_gaps": {"old::case": "still required"}}],
                  "required_capability_gaps": {}}
    if scenario_decision(unresolved, valid, candidate)[0]:
        raise AssertionError("unresolved coverage_gaps passed on unrelated evidence")
    disposed = {"scenarios": [{**inventory["scenarios"][0], "retired_cases": [
        {"retired": "old::case", "disposition": "verified-equivalent"}]}],
                "required_capability_gaps": {}}
    if not scenario_decision(disposed, valid, candidate)[0]:
        raise AssertionError("a verified retired-case disposition blocked passing evidence")
    retired_command = ["cargo", "test", "-p", "fixture", "--test", "boundary", "kept"]
    commanded = {"scenarios": [{**inventory["scenarios"][0], "retired_cases": [
        {"retired": "old::case", "command": retired_command}]}],
                 "required_capability_gaps": {}}
    if scenario_decision(commanded, valid, candidate)[0]:
        raise AssertionError("a retired command with no execution passed")
    executed = [valid[0], {**valid[0], "assertions": [], "command": retired_command}]
    if not scenario_decision(commanded, executed, candidate)[0]:
        raise AssertionError("an executed retired command did not pass")
    deferred = [valid[0], {**valid[0], "assertions": [], "command": retired_command, "outcome": "NOT_RUN"}]
    if scenario_decision(commanded, deferred, candidate)[0]:
        raise AssertionError("a deferred retired command passed")
    retired_case_self_test()
    if scenario_decision(inventory, [], candidate)[0]:
        raise AssertionError("missing required scenario passed")
    for stdout in ("", "{}", '{"wrong":true}'):
        evidence = {"exit_code":0, "stdout":stdout, "stderr":""}
        try:
            body = parse_json(evidence, "fake command")
            if body.get("expected") != "value":
                raise ValueError("wrong JSON")
        except ValueError:
            continue
        raise AssertionError(f"wrong or empty exit-zero output passed: {stdout!r}")


def browser_boundary_self_test():
    """Browser inputs, candidate identity and the shell wrapper's forwarding."""
    with tempfile.TemporaryDirectory(prefix="orbit-qa-browser-self-test-") as tmp:
        temp = Path(tmp)
        browser_cache = temp / "browsers"
        browser_libs = f"{temp / 'sysroot'}:{temp / 'extra-libraries'}"
        fontconfig = temp / "fonts.conf"
        fontconfig.write_text("<fontconfig/>\n")
        browser_cache.mkdir()
        isolated = isolated_environment(temp, {
            "PATH": os.environ.get("PATH", ""), "ORBIT_ROOT": "must-not-leak",
            "PLAYWRIGHT_BROWSERS_PATH": "/host/browser-cache",
            "LD_LIBRARY_PATH": "/host/browser-libraries",
            "FONTCONFIG_FILE": "/host/fonts.conf",
        })
        playwright_module = temp / "playwright/index.mjs"
        browser = browser_environment(isolated, browser_cache, browser_libs, fontconfig,
                                      playwright_module)
        if browser.get("PLAYWRIGHT_MODULE") != str(playwright_module):
            raise AssertionError("declared Playwright module was dropped")
        if browser.get("PLAYWRIGHT_BROWSERS_PATH") != str(browser_cache):
            raise AssertionError("declared Playwright browser cache was dropped")
        if browser.get("LD_LIBRARY_PATH") != str(browser_libs):
            raise AssertionError("declared browser library path was dropped")
        if any(key in isolated for key in ("ORBIT_ROOT", "PLAYWRIGHT_BROWSERS_PATH",
                                          "LD_LIBRARY_PATH", "FONTCONFIG_FILE")):
            raise AssertionError("isolated environment inherited host configuration")
        observed = run(["python3", "-c", "import json, os; print(json.dumps({key: os.getenv(key) for key in ['PLAYWRIGHT_MODULE', 'PLAYWRIGHT_BROWSERS_PATH', 'LD_LIBRARY_PATH', 'FONTCONFIG_FILE', 'ORBIT_ROOT']}))"],
                       cwd=temp, env=browser)
        child = parse_json(observed, "browser environment regression")
        if child != {"PLAYWRIGHT_MODULE": str(playwright_module),
                     "PLAYWRIGHT_BROWSERS_PATH": str(browser_cache),
                     "LD_LIBRARY_PATH": browser_libs, "FONTCONFIG_FILE": str(fontconfig),
                     "ORBIT_ROOT": None}:
            raise AssertionError(f"browser child environment is not bounded: {child!r}")
        native = browser_environment(isolated, browser_cache, None)
        if "LD_LIBRARY_PATH" in native or "FONTCONFIG_FILE" in native:
            raise AssertionError("native browser capability inherited Linux kit inputs")
        evidence = temp / "retained-evidence"
        evidence.mkdir()
        (evidence / "failure.png").write_bytes(b"failure evidence")
        # Exercise candidate_source itself in a scratch repo: the retained
        # evidence is an untracked candidate input until excluded the way
        # main() excludes it, so dropping the exclusion fails this check.
        candidate_repo = temp / "candidate-repo"
        candidate_repo.mkdir()
        retained = candidate_repo / "retained-evidence"
        retained.mkdir()
        (retained / "failure.png").write_bytes(b"failure evidence")
        (candidate_repo / "keep.txt").write_text("candidate input\n")
        for git_args in (["init", "-q"],
                         ["-c", "user.name=qa-full-sweep", "-c", "user.email=qa@example.invalid",
                          "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "fixture"]):
            subprocess.run(["git", "-C", str(candidate_repo), *git_args],
                           check=True, capture_output=True, text=True)
        included_paths = [path for path, *_ in candidate_source(candidate_repo)["untracked"]]
        if "retained-evidence/failure.png" not in included_paths:
            raise AssertionError("candidate fixture did not list retained evidence as an input")
        excluded_source = candidate_source(candidate_repo, [retained.relative_to(candidate_repo)])
        excluded_paths = [path for path, *_ in excluded_source["untracked"]]
        if "retained-evidence/failure.png" in excluded_paths:
            raise AssertionError("retained browser evidence is not excluded from candidate inputs")
        if "keep.txt" not in excluded_paths:
            raise AssertionError("candidate exclusion dropped an unrelated candidate input")
        if any("retained-evidence" in line for line in excluded_source["status"]):
            raise AssertionError("retained browser evidence leaked into candidate status")

        # git status C-quotes names with spaces or non-ASCII bytes and reports
        # a rename as "old -> new". The changed paths must carry the real
        # names, or main() hashes nothing for them and the report omits them.
        with tempfile.TemporaryDirectory() as path_temp:
            path_repo = Path(path_temp)
            git_identity = ["-c", "user.name=qa-full-sweep", "-c", "user.email=qa@example.invalid",
                            "-c", "commit.gpgsign=false"]
            (path_repo / "old.md").write_text("moved\n", encoding="utf-8")
            (path_repo / "tracked-link").symlink_to("old.md")
            for git_args in (["init", "-q"], ["add", "old.md", "tracked-link"],
                             [*git_identity, "commit", "-q", "-m", "fixture"],
                             ["mv", "old.md", "renamed.md"]):
                subprocess.run(["git", "-C", str(path_repo), *git_args],
                               check=True, capture_output=True, text=True)
            (path_repo / "with space.md").write_text("spaced\n", encoding="utf-8")
            (path_repo / "café.md").write_text("accented\n", encoding="utf-8")
            (path_repo / "new").mkdir()
            (path_repo / "new/leaf.md").write_text("leaf\n")
            (path_repo / "link.md").symlink_to("missing-target")
            (path_repo / "tracked-link").unlink()
            (path_repo / "tracked-link").symlink_to("renamed.md")
            source = candidate_source(path_repo)
            changed = set(source["changed_paths"])
            hashes = changed_file_hashes(path_repo, source)
            identities = {path: digest for path, _, digest in source["untracked"]}
            if (hashes.get("link.md") != identities["link.md"] or "new/leaf.md" not in hashes
                    or hashes.get("tracked-link") != hashlib.sha256(b"renamed.md").hexdigest()):
                raise AssertionError(f"candidate changed file identities disagree: {hashes}")
            if changed != {"renamed.md", "with space.md", "café.md", "new/leaf.md", "link.md", "tracked-link"}:
                raise AssertionError(f"candidate changed paths drop quoted or renamed files: {sorted(changed)}")

        # Exercise the shell boundary too: python3 is a capture fixture, so no
        # full sweep or candidate build is launched by this regression check.
        capture = temp / "bin/python3"
        capture.parent.mkdir()
        capture.write_text(f"#!{sys.executable}\nimport json, sys\nprint(json.dumps(sys.argv[1:]))\n")
        capture.chmod(0o755)
        wrapper_args = ["--playwright-module", str(temp / "playwright/index.mjs"),
                        "--playwright-browsers-path", str(browser_cache),
                        "--browser-ld-library-path", browser_libs,
                        "--browser-fontconfig-file", str(fontconfig), "--website-build"]
        wrapper = run(["bash", str(Path(__file__).parents[1] / "qa-full-sweep.sh"),
                       "--orbit-bin", sys.executable, *wrapper_args],
                      cwd=temp, env={**isolated, "PATH": f"{capture.parent}:{isolated['PATH']}"})
        forwarded = parse_json(wrapper, "sweep shell capability forwarding")
        if forwarded[-len(wrapper_args):] != wrapper_args:
            raise AssertionError(f"shell dropped or rewrote declared kit inputs: {forwarded!r}")


def website_build_self_test():
    """The website installs and builds in a scratch copy."""
    with tempfile.TemporaryDirectory(prefix="orbit-qa-website-self-test-") as tmp:
        temp = Path(tmp)
        repo = temp / "candidate"
        website = repo / "website"
        website.mkdir(parents=True)
        package = {"name": "qa-website-fixture", "version": "1.0.0",
                   "scripts": {"build": "node build.cjs"}}
        (website / "package.json").write_text(json.dumps(package))
        (website / "package-lock.json").write_text(json.dumps({
            "name": package["name"], "version": package["version"], "lockfileVersion": 3,
            "packages": {"": {"name": package["name"], "version": package["version"]}}}))
        (repo / "CHANGELOG.md").write_text("fixture changelog\n")
        (website / "build.cjs").write_text(
            "const fs = require('node:fs'); "
            "if (fs.readFileSync('../CHANGELOG.md', 'utf8') !== 'fixture changelog\\n') process.exit(2); "
            "fs.mkdirSync('dist'); fs.writeFileSync('dist/built', 'built'); "
            "console.log(JSON.stringify({cache: process.env.npm_config_cache, orbit: process.env.ORBIT_ROOT ?? null}));\n")
        for generated in ("node_modules", "dist", ".astro"):
            (website / generated).mkdir()
            (website / generated / "sentinel").write_text("candidate output must survive\n")
        env = isolated_environment(temp, {"PATH": os.environ.get("PATH", ""),
                                          "ORBIT_ROOT": "must-not-leak",
                                          "npm_config_cache": "/host/npm-cache"})
        command = ["npm", "--prefix", "website", "run", "build"]
        built = website_build_evidence(repo, temp, env, command)
        root = temp / "website-validation"
        if built["outcome"] != "PASS" or built["preparation"]["outcome"] != "PASS":
            raise AssertionError(f"isolated website install/build failed: {built!r}")
        observed = json.loads(built["stdout"].splitlines()[-1])
        if observed != {"cache": str(root / "npm-cache"), "orbit": None}:
            raise AssertionError(f"website build inherited host state: {observed!r}")
        if (root / "website/dist/built").read_text() != "built":
            raise AssertionError("website command did not produce a scratch build")
        for generated in ("node_modules", "dist", ".astro"):
            if (website / generated / "sentinel").read_text() != "candidate output must survive\n":
                raise AssertionError(f"website validation changed candidate {generated}")
        failed_temp = temp / "failed-preparation"
        failed_temp.mkdir()
        (website / "package.json").write_text("invalid package JSON\n")
        failed = website_build_evidence(repo, failed_temp, env, command)
        if failed["outcome"] != "FAIL" or failed["preparation"]["exit_code"] == 0:
            raise AssertionError(f"failed website install earned a build pass: {failed!r}")
        if (failed_temp / "website-validation/website/dist").exists():
            raise AssertionError("website build ran after dependency preparation failed")


def hosted_evidence_self_test():
    """Hosted macOS certificates are refused unless every content check holds."""
    with tempfile.TemporaryDirectory(prefix="orbit-qa-platform-self-test-") as tmp:
        repo = Path(tmp)
        identity_paths = NATIVE_SOURCE_PATHS
        for relative in identity_paths:
            path = repo / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(relative + "\n")
        (repo / ".github/workflows/ci-macos.yml").write_text("python3 scripts/qa/test-qa-full-sweep.py --record-native-command cargo test -p native --lib\n")
        scenario = {
            "command": ["./scripts/ci/check-ci-macos.sh"],
            "assertions": ["workflow-current", "matching-revision"],
        }
        hosted = {
            "evidence_type": "orbit-macos-platform", "platform": "macos",
            "source_revision": "a" * 40, "command": scenario["command"], "outcome": "PASS",
            "assertions": scenario["assertions"],
            "producer": {"system": "github-actions", "repository": "owner/orbit",
                         "run_id": "123", "run_attempt": "1",
                         "workflow_ref": "owner/orbit/.github/workflows/ci-macos.yml@refs/heads/main",
                         "workflow_sha": "b" * 40},
            "execution": [{"command": ["cargo", "test", "-p", "native", "--lib"],
                           "executed_command": ["cargo", "test", "-p", "native", "--lib", "--", "--show-output"],
                           "source_revision": "a" * 40, "source_status": [], "source_stable": True, "exit_code": 0,
                           "cleanup_verified": True,
                           "stdout": "running 1 test\ntest native_boundary ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s", "stderr": "     Running unittests src/lib.rs (target/debug/deps/native)\n"}],
            "source_identity": {
                path: hashlib.sha256((repo / path).read_bytes()).hexdigest()
                for path in identity_paths
            },
        }
        candidate = {"head": "a" * 40, "status": []}
        validate_hosted_macos_evidence(hosted, scenario, candidate, repo)
        mutations = [
            {**hosted, "source_revision": "c" * 40},
            {**hosted, "command": ["./wrong-command"]},
            {**hosted, "outcome": "FAIL"},
            {**hosted, "outcome": "NOT_RUN"},
            {**hosted, "assertions": ["workflow-current"]},
            {**hosted, "producer": {**hosted["producer"], "run_id": ""}},
            {**hosted, "source_identity": {}},
            {**hosted, "execution": []},
            {**hosted, "execution": [{**hosted["execution"][0], "stdout": "native_boundary: test\n1 test, 0 benchmarks"}]},
            {**hosted, "execution": [{**hosted["execution"][0], "stderr": "SKIP: sandbox-exec cannot apply a profile: Operation not permitted"}]},
            {**hosted, "execution": [{**hosted["execution"][0], "cleanup_verified": False,
                                      "stderr": hosted["execution"][0]["stderr"] + "detached worker settlement failed: fixture settlement refusal"}]},
        ]
        for mutation in mutations:
            try:
                validate_hosted_macos_evidence(mutation, scenario, candidate, repo)
            except ValueError:
                continue
            raise AssertionError(f"invalid hosted macOS evidence passed: {mutation!r}")
        # Unchecked assertion shapes must stay ValueError and name both sides.
        for observed in ([{}], [["workflow-current"]], ["workflow-current", "matching-revision", 1, "z"]):
            try:
                validate_hosted_macos_evidence({**hosted, "assertions": observed}, scenario, candidate, repo)
            except ValueError as error:
                if repr(observed) not in str(error) or repr(scenario["assertions"]) not in str(error):
                    raise AssertionError(f"hosted assertion refusal does not name both sides: {error}")
                continue
            raise AssertionError(f"invalid hosted macOS assertions passed: {observed!r}")
        try:
            validate_hosted_macos_evidence(hosted, scenario,
                                           {**candidate, "status": [" M scripts/file"]}, repo)
        except ValueError:
            pass
        else:
            raise AssertionError("hosted evidence passed for a dirty candidate")
