#!/usr/bin/env python3
"""Inventory guard and isolated trial runner for qa-full-sweep."""

from __future__ import annotations

import argparse
import hashlib
import importlib
import importlib.util
import json
import os
import platform
import runpy
import shlex
import shutil
import sys
import tempfile
from contextlib import ExitStack
from datetime import datetime, timezone
from pathlib import Path

_MODULES = (
    "darwin_observation",
    "supervisor",
    "process",
    "inventory",
    "evidence",
    "capabilities",
    "builtin_scenarios",
    "native_evidence",
    "process_self_tests",
    "group_cleanup_self_tests",
    "contract_self_tests",
)


def _load_modules():
    """Import a private copy of the package and return its modules.

    Each load of this file is independent, so a name overridden for one load,
    or a copy in another checkout, never reaches another. Bytecode is not
    written: the checkout under test may be a candidate. A release-readiness
    mount holds the modules beside this file; a checkout has them in full_sweep/."""
    directory = Path(__file__).with_name("full_sweep")
    if not directory.is_dir():
        directory = Path(__file__).parent
    for name in [name for name in sys.modules if name.partition(".")[0] == "full_sweep"]:
        del sys.modules[name]
    write_bytecode, sys.dont_write_bytecode = sys.dont_write_bytecode, True
    try:
        spec = importlib.util.spec_from_file_location("full_sweep", directory / "__init__.py")
        sys.modules["full_sweep"] = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(sys.modules["full_sweep"])
        return tuple(importlib.import_module(f"full_sweep.{name}") for name in _MODULES)
    finally:
        sys.dont_write_bytecode = write_bytecode


# Every module that can bind a harness name. An override has to replace the
# name in each of them that does, not only here.
MODULES = _load_modules()

from full_sweep.process import (
    _LOCAL_COMMAND_CLEANUP, observe_local_command, run, settle_detached_workers_under,
    settlement_unverified_reason, unverified_local_commands,
)
from full_sweep.inventory import (
    candidate_source, cargo_inventory_errors, changed_file_hashes, cli_command_paths, discovery_scratch,
    demote_macos_listing, execute_retired_case_commands, managed_asset_manifest_record, validate_inventory,
)
from full_sweep.evidence import (
    finalize_result, NodeTestSkipped, scenario_decision, scenario_finding,
    validate_cargo_test_evidence, validate_node_test_evidence, validate_npm_result,
    validate_plugin_result,
)
from full_sweep.capabilities import (
    browser_environment, inspect_browser_capability, inspect_process_observation_capability,
    isolated_environment, probe_process_observation, sandbox_capability_gate, scenario_sandbox_probe,
    website_build_evidence,
)
from full_sweep.builtin_scenarios import run_builtins
from full_sweep.native_evidence import (
    expand_scenario_command, import_platform_evidence, record_native_execution,
)
from full_sweep.process_self_tests import process_self_test, signal_identity_self_test
from full_sweep.group_cleanup_self_tests import group_cleanup_self_test
from full_sweep.contract_self_tests import (
    browser_boundary_self_test, builtin_init_self_test, contract_self_test, hosted_evidence_self_test,
    npm_package_self_test, plugin_install_self_test, website_build_self_test,
    website_install_evidence_self_test,
)

# Not used here: callers that load this file by path read these names from it.
from full_sweep.darwin_observation import _DARWIN_PROC_TABLE
from full_sweep.supervisor import _DARWIN_PROC, _HELD_WORKER, _PROCESS_SUPERVISOR
from full_sweep.process import _proc_identity, _proc_snapshot, _proc_state, ProcessObservationUnavailable
from full_sweep.inventory import source_contracts
from full_sweep.evidence import execution_notices, is_cargo_test
from full_sweep.builtin_scenarios import dashboard_api_boundary
from full_sweep.native_evidence import (
    native_execution_command, native_required_commands, native_required_rows, NATIVE_SOURCE_PATHS,
    validate_hosted_macos_evidence, validate_native_execution,
)


def self_test_cases():
    """Every fixture case as (name, needs process observation, case)."""
    regression = runpy.run_path(str(Path(__file__).with_name("qa_full_sweep_regression.py")))
    return [
        *regression["self_test_cases"](),
        ("signal_identity_self_test", False, signal_identity_self_test),
        ("process_self_test", True, process_self_test),
        ("group_cleanup_self_test", True, group_cleanup_self_test),
        ("builtin_init_self_test", False, builtin_init_self_test),
        ("npm_package_self_test", True, npm_package_self_test),
        ("plugin_install_self_test", True, plugin_install_self_test),
        ("contract_self_test", False, contract_self_test),
        ("browser_boundary_self_test", False, browser_boundary_self_test),
        ("website_build_self_test", True, website_build_self_test),
        ("website_install_evidence_self_test", True, website_install_evidence_self_test),
        ("hosted_evidence_self_test", False, hosted_evidence_self_test),
    ]


def self_test(observation_refused=False):
    """Run the fixture cases; return the names left NOT_RUN.

    Only a refused observation probe leaves a case out, and only a case that
    needs that observation."""
    not_run = []
    for name, needs_observation, case in self_test_cases():
        if observation_refused and needs_observation:
            print(f"qa-full-sweep: NOT_RUN {name}: needs process observation", flush=True)
            not_run.append(name)
        else:
            case()
    return not_run


def main():
    _LOCAL_COMMAND_CLEANUP.clear()
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo-root", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--orbit-bin", default=shutil.which("orbit"))
    parser.add_argument("--output", type=Path)
    parser.add_argument("--run-commands", action="store_true")
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--static", action="store_true",
                        help="with --check, validate inventory using offline metadata only; no fixture self-tests")
    parser.add_argument("--check-cargo-selections", action="store_true",
                        help="with --check, compile and list each exact Cargo selection without executing it")
    parser.add_argument("--playwright-module", type=Path)
    parser.add_argument("--playwright-browsers-path", type=Path)
    parser.add_argument("--browser-ld-library-path",
                        help="explicit loader search path, including colon-separated directories")
    parser.add_argument("--browser-fontconfig-file", type=Path)
    parser.add_argument("--browser-evidence-dir", type=Path)
    parser.add_argument("--website-build", action="store_true")
    parser.add_argument("--build-candidate", action="store_true")
    parser.add_argument("--platform-evidence", action="append", type=Path, default=[])
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--probe-process-observation", action="store_true",
                        help="read the process table once; exit 77 when the read is refused")
    parser.add_argument("--list-cli-paths", action="store_true",
                        help="discover executable help paths without claiming behavioral coverage")
    parser.add_argument("--native-execution-dir", type=Path)
    parser.add_argument("--record-native-command", nargs=argparse.REMAINDER)
    argv = sys.argv[1:]
    if "--record-native-command" in argv:
        index = argv.index("--record-native-command")
        args = parser.parse_args(argv[:index])
        args.record_native_command = argv[index + 1:]
        if not args.record_native_command:
            parser.error("--record-native-command requires a command")
    else:
        args = parser.parse_args(argv)
    if args.probe_process_observation:
        raise SystemExit(probe_process_observation())
    if args.static and (not args.check or args.check_cargo_selections or args.run_commands
                        or args.self_test or args.list_cli_paths or args.record_native_command):
        parser.error("--static requires --check without execution or case listing")
    repo = args.repo_root.resolve()
    if args.record_native_command:
        raise SystemExit(record_native_execution(args.record_native_command, repo, args.native_execution_dir))
    inventory_path = repo / "scripts/qa/qa-full-sweep-inventory.json"
    inventory = json.loads(inventory_path.read_text())
    errors, surfaces = validate_inventory(repo, inventory)
    if args.list_cli_paths:
        if not args.orbit_bin:
            parser.error("--list-cli-paths requires --orbit-bin")
        binary = str(Path(args.orbit_bin).resolve())
        try:
            with discovery_scratch(prefix="orbit-qa-cli-grammar-") as tmp:
                temp = Path(tmp)
                paths = cli_command_paths(binary, surfaces["cli"], temp, isolated_environment(temp))
        except ValueError as error:
            print(str(error), file=sys.stderr)
            raise SystemExit(1) from error
        print(json.dumps({"evidence_type": "help-grammar-discovery",
                          "behavioral_coverage": False, "command_paths": paths}, indent=2))
        return
    if args.self_test:
        self_test()
        print("qa-full-sweep self-tests: ok")
        return
    if args.check_cargo_selections and not args.check:
        parser.error("--check-cargo-selections requires --check")
    observation = inspect_process_observation_capability()
    observation_gap = observation if observation and observation["outcome"] != "PASS" else None
    # Only the --check guard may pass with a refused probe; a sweep records it.
    observation_refused = bool(args.check and observation_gap and observation_gap["outcome"] == "NOT_RUN")
    if args.check and observation_gap:
        print(f"qa-full-sweep: {observation_gap['outcome']} process observation probe\n"
              f"  command: {shlex.join(observation_gap['command'])}\n"
              f"  exit: {observation_gap['exit_code']}\n"
              f"  error: {observation_gap['stderr'].strip()}", flush=True)
    errors.extend(cargo_inventory_errors(repo, inventory,
                                         list_cases=args.check_cargo_selections or args.run_commands,
                                         offline=args.static,
                                         observation_refused=observation_refused))
    if args.check:
        if errors:
            print("\n".join(errors))
            raise SystemExit(1)
        not_run = [] if args.static else self_test(observation_refused)
        gap = f" ({len(not_run)} process-observation cases NOT_RUN)" if not_run else ""
        print(f"qa-full-sweep inventory: ok{gap}")
        return
    output = (args.output or repo / ".orbit/tmp/qa-full-sweep/qa-full-sweep-report.json").resolve()
    browser_evidence_dir = (args.browser_evidence_dir or
                            output.parent / f"{output.stem}.browser-evidence").resolve()
    excluded_paths = []
    try:
        excluded_paths.append(output.relative_to(repo))
    except ValueError:
        pass
    try:
        excluded_paths.append(browser_evidence_dir.relative_to(repo))
    except ValueError:
        pass
    candidate = candidate_source(repo, excluded_paths)
    candidate_id = candidate["candidate_id"]
    results = [{"scenario":"inventory-guard", "command":[str(Path(__file__).relative_to(repo))],
                "exit_code":0 if not errors else 1, "stdout":json.dumps(surfaces, sort_keys=True),
                "stderr":"\n".join(errors), "outcome":"PASS" if not errors else "FAIL",
                "assertions":["all-source-surfaces-explicitly-covered-or-gapped"],
                "candidate_id":candidate_id}]

    builtin_halt = "candidate binary has no passing source-build attestation"
    binary = None if args.build_candidate else (Path(args.orbit_bin).resolve() if args.orbit_bin else None)
    browser_inputs_valid = bool(args.playwright_module and args.playwright_module.is_file()
                                and args.playwright_browsers_path and args.playwright_browsers_path.is_dir()
                                and (not args.browser_fontconfig_file or args.browser_fontconfig_file.is_file()))
    capabilities = {"local": bool(binary) or args.build_candidate,
                    "browser": browser_inputs_valid,
                    "website-build": args.website_build,
                    "macos": platform.system() == "Darwin",
                    "linux": platform.system() == "Linux"}
    binary_record = {"path":str(binary) if binary else None, "version":None, "sha256":None}
    browser_record = {
        "playwright_module": str(args.playwright_module) if args.playwright_module else None,
        "playwright_module_sha256": (hashlib.sha256(args.playwright_module.read_bytes()).hexdigest()
                                      if args.playwright_module and args.playwright_module.is_file() else None),
        "playwright_browsers_path": str(args.playwright_browsers_path) if args.playwright_browsers_path else None,
        "browser_ld_library_path": str(args.browser_ld_library_path) if args.browser_ld_library_path else None,
        "browser_fontconfig_file": str(args.browser_fontconfig_file) if args.browser_fontconfig_file else None,
        "version": None,
        "capability_probe": None,
    }
    scratch = repo / ".orbit/tmp"
    scratch.mkdir(parents=True, exist_ok=True)
    # Retain roots on unknown cleanup, including an exception before settlement.
    # Register removal only after every command and the final cwd scan establish
    # cleanup. Ordinary removal errors must still never take the report with them.
    detached_worker_settlement = {"workers": []}
    with ExitStack() as scratch_cleanup:
        tmp = tempfile.mkdtemp(prefix="orbit-qa-full-", dir=scratch)
        temp = Path(tmp)
        env = isolated_environment(temp)
        browser_env = browser_environment(env, args.playwright_browsers_path,
                                          args.browser_ld_library_path, args.browser_fontconfig_file,
                                          args.playwright_module)
        if browser_inputs_valid:
            probe, browser_record["version"] = inspect_browser_capability(
                args.playwright_module, browser_env, repo)
            browser_record["capability_probe"] = {
                "command": probe["command"], "exit_code": probe["exit_code"],
                "stdout": probe["stdout"], "stderr": probe["stderr"],
                "cleanup_verified": probe.get("cleanup_verified"),
            }
            capabilities["browser"] = probe["exit_code"] == 0
        provenance = None
        if args.build_candidate and not errors:
            build = observe_local_command(run(
                ["cargo", "build", "--locked", "-p", "orbit-cli", "--bin", "orbit",
                 "--target-dir", str(temp / "candidate-target")], cwd=repo, env=env, timeout=1800))
            binary = temp / "candidate-target/debug/orbit"
            binary_record["path"] = "<disposable-candidate-build>"
            unchanged = candidate_source(repo, excluded_paths)["candidate_id"] == candidate_id
            failure = None
            if not (build["exit_code"] == 0 and binary.is_file()
                    and os.access(binary, os.X_OK) and unchanged):
                failure = "candidate build failed, executable unavailable, or source changed during build"
            if failure is None:
                try:
                    binary_record["sha256"] = hashlib.sha256(binary.read_bytes()).hexdigest()
                except OSError as error:
                    failure = f"candidate executable could not be hashed: {error}"
            provenance = finalize_result(build,
                ["binary-built-from-current-source", "source-stable-through-build", "binary-hash-recorded"],
                candidate_id, failure)
            provenance["scenario"] = "source-binary-provenance"
            results.append(provenance)
        elif binary:
            evidence = observe_local_command(run([str(binary), "--version"], cwd=repo, env=env))
            binary_record["version"] = evidence["stdout"].strip() if evidence["exit_code"] == 0 else None
            failure = "external binary has no build attestation; use --build-candidate"
            try:
                if binary.is_file():
                    binary_record["sha256"] = hashlib.sha256(binary.read_bytes()).hexdigest()
            except OSError as error:
                failure += f"; executable could not be hashed: {error}"
            results.append({"scenario":"source-binary-provenance",
                **finalize_result(evidence, [], candidate_id, failure)})
        if provenance and provenance["outcome"] == "PASS" and not errors:
            binary_record["version"] = observe_local_command(
                run([str(binary), "--version"], cwd=repo, env=env))["stdout"].strip()
            builtin_results, builtin_halt = run_builtins(repo, str(binary), temp, env, candidate_id)
            results.extend(builtin_results)
        browser_run_dir = None
        sandbox_probes = {}
        if args.run_commands and capabilities["browser"]:
            browser_evidence_dir.mkdir(parents=True, exist_ok=True)
            browser_run_dir = Path(tempfile.mkdtemp(prefix=f"{candidate_id[:12]}-", dir=browser_evidence_dir))
        for scenario in inventory["scenarios"]:
            if scenario["kind"] == "builtin" or scenario["id"] == "source-binary-provenance":
                continue
            if scenario["kind"] == "coverage-gap":
                results.append({"scenario": scenario["id"], "command": [], "exit_code": None,
                                "stdout": "", "stderr": scenario["coverage_gap"],
                                "outcome": "BLOCKED", "assertions": [], "candidate_id": candidate_id})
                continue
            if args.run_commands and capabilities.get(scenario["capability"], False):
                scenario_evidence_dir = browser_run_dir / scenario["id"] if browser_run_dir else browser_evidence_dir
                command = expand_scenario_command(scenario["command"], args.playwright_module,
                                                  scenario_evidence_dir)
                scenario_env = browser_env if scenario["capability"] == "browser" else env
                probe = scenario_sandbox_probe(scenario["id"], temp, scenario_env, repo, sandbox_probes)
                gated = sandbox_capability_gate(scenario["id"], command, candidate_id, probe)
                if gated is not None:
                    results.append(gated)
                    continue
                if scenario["id"] == "website-build":
                    evidence = website_build_evidence(repo, temp, env, command)
                else:
                    evidence = observe_local_command(run(command, cwd=repo, env=scenario_env, timeout=1800))
                if scenario["capability"] == "browser":
                    scenario_evidence_dir.mkdir(parents=True, exist_ok=True)
                    (scenario_evidence_dir / "harness-result.json").write_text(
                        json.dumps({"command": command, "exit_code": evidence["exit_code"],
                                    "stdout": evidence["stdout"], "stderr": evidence["stderr"],
                                    "browser_version": browser_record["version"],
                                    "candidate_id": candidate_id, "scenario": scenario["id"]}, indent=2) + "\n")
                unchanged = candidate_source(repo, excluded_paths)["candidate_id"] == candidate_id
                failure = None if unchanged else "source candidate changed while the scenario ran"
                assertions = scenario["assertions"]
                try:
                    validate_cargo_test_evidence(command, evidence, scenario.get("required_tests", []),
                                                 scenario.get("required_rows", []))
                    validate_node_test_evidence(command, evidence, scenario.get("required_cases", []))
                    if scenario["id"] == "npm-package":
                        assertions = []
                        assertions = validate_npm_result(repo, command, evidence)
                    if scenario["id"] == "plugin-install":
                        assertions = []
                        assertions = validate_plugin_result(repo, command, evidence)
                except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
                    # An exit-zero Node run whose only defect is a skipped case
                    # is an unavailable capability, not a failure: surface it
                    # as a SKIP notice so finalize_result keeps NOT_RUN.
                    if failure is None and isinstance(error, NodeTestSkipped):
                        evidence["stderr"] = (evidence.get("stderr") or "") + f"\nSKIP: {error}"
                    else:
                        failure = str(error) if failure is None else failure + "; " + str(error)
                if scenario["id"] in ("npm-package", "plugin-install") and failure:
                    assertions = []
                result = {"scenario":scenario["id"],
                          **finalize_result(evidence, assertions, candidate_id, failure)}
                if probe is not None:
                    result["capability_probe"] = probe
                demote_macos_listing(scenario, result)
                if scenario.get("coverage_gaps"):
                    result.update(outcome="BLOCKED", assertions=[], coverage_gaps=scenario["coverage_gaps"])
                if scenario["capability"] == "browser":
                    artifacts = []
                    if scenario_evidence_dir.is_dir():
                        for path in sorted(scenario_evidence_dir.rglob("*")):
                            if path.is_file():
                                artifacts.append({"path": str(path.relative_to(scenario_evidence_dir)),
                                                  "sha256": hashlib.sha256(path.read_bytes()).hexdigest()})
                    result["retained_evidence"] = {"directory": str(scenario_evidence_dir),
                                                   "files": artifacts}
                results.append(result)
                if not scenario.get("coverage_gaps"):
                    results.extend(execute_retired_case_commands(
                        scenario, repo=repo, env=scenario_env, candidate_id=candidate_id,
                        excluded_paths=excluded_paths))
            else:
                results.append({"scenario":scenario["id"], "command":scenario.get("command", []),
                                "exit_code":None, "stdout":"", "stderr":f"capability or execution not enabled: {scenario['capability']}",
                                "outcome":"NOT_RUN", "assertions":[], "candidate_id":candidate_id})

        try:
            imported = import_platform_evidence(args.platform_evidence, inventory, candidate, repo)
            imported_scenarios = {result["scenario"] for result in imported}
            results = [result for result in results
                       if not (result["scenario"] in imported_scenarios and result["outcome"] == "NOT_RUN")]
            results.extend(imported)
        except (OSError, ValueError, json.JSONDecodeError) as error:
            results.append({"scenario":"platform-evidence-import", "command":[], "exit_code":1,
                            "stdout":"", "stderr":str(error), "outcome":"FAIL",
                            "assertions":[], "candidate_id":candidate_id})

        try:
            detached_worker_settlement = settle_detached_workers_under(temp)
        except OSError as error:
            detached_worker_settlement = {"workers": [], "error": str(error)}
        # The aggregate covers commands whose rows are never displayed. Rows and
        # settlement remain part of the decision; an empty cwd scan never clears
        # an unproven command.
        unverified_commands = unverified_local_commands()
        scratch_retained = (
            bool(unverified_commands)
            or any(result.get("cleanup_verified") is False for result in results)
            or settlement_unverified_reason(detached_worker_settlement) is not None)
        if not scratch_retained:
            scratch_cleanup.callback(shutil.rmtree, tmp, ignore_errors=True)

    # Scratch removal above ignores cleanup errors, so a late
    # fixture write can leave paths behind. They are evidence of the race,
    # not of a scenario outcome, so record them as a warning on the report.
    scratch_leftovers = []
    scratch_leftover_error = None
    if Path(tmp).exists():
        try:
            scratch_leftovers = sorted(
                str(path.relative_to(tmp)) for path in Path(tmp).rglob("*"))
        except OSError as error:
            scratch_leftover_error = str(error)
    scratch_cleanup_warning = None
    if scratch_retained:
        scratch_cleanup_warning = "harness scratch retained because command or descendant cleanup is unverified"
    elif scratch_leftover_error:
        scratch_cleanup_warning = ("harness scratch cleanup did not finish; leftover walk failed: "
                                   f"{scratch_leftover_error}")
    elif scratch_leftovers:
        scratch_cleanup_warning = (f"harness scratch cleanup did not finish; {len(scratch_leftovers)} "
                                   "leftover path(s) remain under the scratch temp dir")
    detached_workers = detached_worker_settlement.get("workers") or []
    settlement_reason = settlement_unverified_reason(detached_worker_settlement)
    settlement_warning = (f"harness scratch cleanup did not finish; {settlement_reason}"
                          if settlement_reason else None)
    if settlement_warning:
        scratch_cleanup_warning = (f"{scratch_cleanup_warning}; {settlement_warning}"
                                   if scratch_cleanup_warning else settlement_warning)

    covered = {result["scenario"] for result in results}
    for scenario in inventory["scenarios"]:
        if scenario["id"] not in covered:
            results.append({"scenario":scenario["id"], "command":scenario.get("command", []),
                            "exit_code":None, "stdout":"", "stderr":builtin_halt or "builtin did not reach scenario",
                            "outcome":"NOT_RUN", "assertions":[], "candidate_id":candidate_id})
    full_pass, finding_records = scenario_decision(inventory, results, candidate_id)
    full_pass = full_pass and not errors
    capability_gaps = [{"scenario": row["scenario"],
                        "missing_capabilities": row["missing_capabilities"],
                        **({"capability_probe": row["capability_probe"]}
                           if row.get("capability_probe") else {})}
                       for row in results if row.get("missing_capabilities")]
    if observation_gap:
        preflight = scenario_finding(
            "process-observation", "preflight",
            f"preflight {observation_gap['outcome']}: {observation_gap['stderr'].strip()}")
        reason = preflight["finding"]
        full_pass = False
        finding_records.append(preflight)
        # Only a permission refusal (NOT_RUN, exit 77) is a capability gap.
        # A failed probe (FAIL: failed, empty or truncated listing, timeout)
        # is not: it stays INCOMPLETE via findings and retains its evidence
        # in process_observation_probe below, naming no missing capability.
        if observation_gap["outcome"] == "NOT_RUN":
            capability_gaps.append({"scenario": "process-observation", "missing_capabilities": [reason],
                                    "capability_probe": observation_gap})
    changed_hashes = changed_file_hashes(repo, candidate)
    report = {
        "schema_version": 2, "generated_at": datetime.now(timezone.utc).isoformat(),
        "candidate": {"id":candidate_id, "source_revision":candidate["head"]},
        "source_state": {"status": candidate["status"], "diff_sha256": candidate["diff_sha256"],
                         "changed_file_sha256": changed_hashes},
        "binary": binary_record, "browser": browser_record,
        "managed_assets": managed_asset_manifest_record(repo),
        "environment": {"os":platform.system(), "release":platform.release(), "architecture":platform.machine(),
                        "capabilities":capabilities},
        "inventory_sha256": hashlib.sha256(inventory_path.read_bytes()).hexdigest(),
        "scratch_cleanup": {"root": str(temp), "retained": scratch_retained,
                            "leftover_paths": scratch_leftovers,
                            "warning": scratch_cleanup_warning,
                            "detached_workers": detached_workers,
                            "observation_complete": detached_worker_settlement.get("observation_complete") is True,
                            "observation_errors": detached_worker_settlement.get("observation_errors") or [],
                            "unverified_commands": unverified_commands},
        "results": results, "findings": [record["finding"] for record in finding_records],
        "finding_records": finding_records,
        "capability_gaps": capability_gaps,
        "process_observation_probe": observation_gap,
        "post_publish_handoff": {"npm_freshness":"PENDING", "website_freshness":"PENDING",
                                  "part_of_pre_release_decision":False},
        "decision":"PASS" if full_pass else "INCOMPLETE"
    }
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
    print(f"qa-full-sweep: {report['decision']} ({output})")
    if errors:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
