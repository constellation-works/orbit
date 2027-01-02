"""Hosted and native macOS evidence: validation, recording and import."""

from __future__ import annotations

import hashlib
import json
import os
import re
import shlex
import sys

from .process import native_execution_refused, run
from .inventory import candidate_source
from .evidence import (
    execution_notices, finalize_result, validate_cargo_test_evidence, validate_node_test_evidence,
)

# The files whose digests bind a native certificate to its candidate: the
# hosted check, its inventory and workflow, and every module of this harness.
NATIVE_SOURCE_PATHS = (
    "scripts/ci/check-ci-macos.sh", "scripts/qa/qa-full-sweep-inventory.json",
    "scripts/qa/test-qa-full-sweep.py", ".github/workflows/ci-macos.yml",
    "scripts/qa/full_sweep/__init__.py",
    "scripts/qa/full_sweep/builtin_scenarios.py",
    "scripts/qa/full_sweep/capabilities.py",
    "scripts/qa/full_sweep/contract_self_tests.py",
    "scripts/qa/full_sweep/darwin_observation.py",
    "scripts/qa/full_sweep/evidence.py",
    "scripts/qa/full_sweep/group_cleanup_self_tests.py",
    "scripts/qa/full_sweep/inventory.py",
    "scripts/qa/full_sweep/native_evidence.py",
    "scripts/qa/full_sweep/process.py",
    "scripts/qa/full_sweep/process_self_tests.py",
    "scripts/qa/full_sweep/supervisor.py",
)

# Consolidated rows a native Mac must run, by the libtest filter that selects
# them. Such a row reports an unavailable capability with a note and lets its
# test pass, so only its pass marker shows that it ran.
NATIVE_REQUIRED_ROWS = {
    "run_observation::": (
        "a_script_that_ignores_sigterm_is_stopped",
        "a_program_that_outlives_its_script_is_stopped",
    ),
}


def _string_collection(value):
    """True for a list, tuple or set whose members are all strings."""
    return isinstance(value, (list, tuple, set)) and all(isinstance(item, str) for item in value)


def validate_hosted_macos_evidence(body, scenario, candidate, repo, *, source_files=None):
    """Check a native certificate's content against candidate files.

    Reads a checkout or an explicit repository-path mount map. This checks
    what the certificate says, never where it came from: producer fields,
    transcripts and source hashes are all writable by whoever wrote the file,
    and a source hash proves content, not execution origin. A certificate
    earns credit only through owner-recorded artifact authority for its exact
    digest (see native_certificate_claim and the readiness adapter)."""
    if body.get("evidence_type") != "orbit-macos-platform":
        raise ValueError(f"hosted evidence type is {body.get('evidence_type')!r}, expected 'orbit-macos-platform'")
    if body.get("platform") != "macos":
        raise ValueError(f"hosted evidence platform is {body.get('platform')!r}, expected 'macos'")
    if candidate.get("status"):
        raise ValueError("hosted evidence requires a clean exact-checkout candidate")
    if body.get("source_revision") != candidate.get("head"):
        raise ValueError(f"hosted evidence source_revision is {body.get('source_revision')!r}, "
                         f"expected candidate head {candidate.get('head')!r}")
    if body.get("command") != scenario.get("command"):
        raise ValueError("hosted evidence command does not match the required check")
    if body.get("outcome") != "PASS":
        raise ValueError(f"hosted evidence outcome is {body.get('outcome')!r}, expected 'PASS'")
    if body.get("assertions") != scenario.get("assertions"):
        observed = body.get("assertions")
        expected = scenario.get("assertions")
        # Certificate JSON is unchecked: set() and sorted() need hashable, orderable
        # strings, so any other shape takes the generic refusal below.
        if _string_collection(observed) and _string_collection(expected):
            missing = sorted(set(expected) - set(observed))
            unexpected = sorted(set(observed) - set(expected))
            if missing and unexpected:
                raise ValueError(f"hosted evidence assertions are missing {missing!r} "
                                 f"and unexpected {unexpected!r}")
            if missing:
                raise ValueError(f"hosted evidence assertions are missing {missing!r}")
            if unexpected:
                raise ValueError(f"hosted evidence assertions are unexpected {unexpected!r}")
            raise ValueError(f"hosted evidence assertions are {observed!r}, expected {expected!r}")
        raise ValueError(f"hosted evidence assertions are {observed!r}, expected {expected!r}")

    producer = body.get("producer", {})
    required_producer = ["repository", "run_id", "run_attempt", "workflow_ref", "workflow_sha"]
    if producer.get("system") != "github-actions" or any(not producer.get(key) for key in required_producer):
        raise ValueError("hosted evidence lacks its GitHub Actions producer fields")
    if not str(producer["run_id"]).isdigit() or not str(producer["run_attempt"]).isdigit():
        raise ValueError("hosted evidence has invalid GitHub Actions run identity")
    if ".github/workflows/ci-macos.yml@" not in str(producer["workflow_ref"]):
        raise ValueError("hosted evidence came from the wrong workflow")
    if not re.fullmatch(r"[0-9a-f]{40}", str(producer["workflow_sha"])):
        raise ValueError("hosted evidence has an invalid workflow revision")

    expected_identity = {
        path: hashlib.sha256(
            (source_files[path] if source_files is not None else repo / path).read_bytes()
        ).hexdigest()
        for path in NATIVE_SOURCE_PATHS
    }
    if body.get("source_identity") != expected_identity:
        raise ValueError("hosted evidence source identity does not match the checkout")
    workflow_path = source_files[".github/workflows/ci-macos.yml"] if source_files is not None else None
    validate_native_execution(body.get("execution", []), repo, candidate["head"],
                              workflow_path=workflow_path)


def native_required_commands(repo, *, workflow_path=None):
    commands = []
    workflow = workflow_path if workflow_path is not None else repo / ".github/workflows/ci-macos.yml"
    for line in workflow.read_text().splitlines():
        if line.lstrip().startswith("#") or "--record-native-command " not in line:
            continue
        tokens = shlex.split(line.split("# check-ci-macos:")[0])
        commands.append(tokens[tokens.index("--record-native-command") + 1:])
    if not commands:
        raise ValueError("macOS workflow has no recorded execution commands")
    return commands


def native_required_rows(command):
    """Rows that one recorded workflow command must complete."""
    return [row for argument in command for row in NATIVE_REQUIRED_ROWS.get(argument, ())]


def native_shell_status(evidence):
    """Status a native workflow step returns for one retained record.

    Unknown status and unverified cleanup fail the step. A nonzero command
    status is returned unchanged. The record keeps the original exit code
    and output either way.
    """
    code = evidence.get("exit_code")
    if type(code) is not int or (code == 0 and native_execution_refused(evidence)):
        return 1
    return code


def validate_native_execution(records, repo, head, *, workflow_path=None):
    expected = native_required_commands(repo, workflow_path=workflow_path)
    if sorted(json.dumps(row.get("command")) for row in records) != sorted(json.dumps(cmd) for cmd in expected):
        raise ValueError("macOS evidence does not record every exact required execution command")
    for row in records:
        if row.get("exit_code") != 0:
            raise ValueError(f"macOS execution exited {row.get('exit_code')!r} for command {row.get('command')!r}")
        if row.get("source_revision") != head:
            raise ValueError(f"macOS execution source_revision is {row.get('source_revision')!r}, expected {head!r}")
        if native_execution_refused(row):
            raise ValueError("macOS execution cleanup was not verified")
        if row.get("source_status") != []:
            raise ValueError(f"macOS execution source candidate is not clean: "
                             f"source_status={row.get('source_status')!r}")
        if row.get("source_stable") is not True:
            raise ValueError(f"macOS execution source candidate changed during the command: "
                             f"source_stable={row.get('source_stable')!r}")
        if execution_notices(row):
            raise ValueError("macOS execution self-skipped: " + "; ".join(execution_notices(row)))
        command = row["command"]
        if row.get("executed_command") != native_execution_command(command):
            raise ValueError("macOS evidence does not retain the actual execution arguments")
        validate_cargo_test_evidence(command[command.index("cargo"):], row,
                                     required_rows=native_required_rows(command))


def native_execution_command(command):
    # Wrapper options and delimiters belong to the prefix, not to Cargo or
    # libtest. Normalize only the arguments following the cargo test boundary.
    cargo_args = command.index("cargo") + 2
    prefix = list(command[:cargo_args])
    executed = list(command[cargo_args:])
    if "--list" in executed or "--no-run" in executed:
        raise ValueError("native execution cannot use a listing or compile-only command")
    if "--" not in executed:
        executed.append("--")
    # Interleaved child output has no trustworthy suite ownership. Libtest
    # still retains every success/failure diagnostic with --show-output.
    separator = executed.index("--")
    executed = executed[:separator + 1] + [flag for flag in executed[separator + 1:] if flag != "--nocapture"]
    if "--show-output" not in executed:
        executed.append("--show-output")
    return prefix + executed


def record_native_execution(command, repo, directory):
    """Run one workflow command and retain its actual output for the emitter."""
    if not directory or "cargo" not in command or command[command.index("cargo") + 1] != "test":
        raise ValueError("native execution requires an evidence directory and cargo test command")
    executed = native_execution_command(command)
    source = candidate_source(repo)
    evidence = run(executed, cwd=repo, env=dict(os.environ), timeout=1800)
    evidence["executed_command"] = executed
    evidence["command"] = command
    evidence["source_revision"] = source["head"]
    evidence["source_status"] = source["status"]
    evidence["source_stable"] = candidate_source(repo)["candidate_id"] == source["candidate_id"]
    directory.mkdir(parents=True, exist_ok=True)
    digest = hashlib.sha256(json.dumps(command).encode()).hexdigest()
    with (directory / f"{digest}.json").open("x") as stream:
        json.dump(evidence, stream, indent=2)
    print(evidence.get("stdout", ""), end="")
    print(evidence.get("stderr", ""), end="", file=sys.stderr)
    # SystemExit(None) means shell success. Retain the command's own status in
    # the record, and fail the workflow step when supervision cannot verify
    # cleanup, including when that status is 0.
    return native_shell_status(evidence)


def expand_scenario_command(command, playwright_module, evidence_dir):
    """Expand only the declared runtime paths, identically on execution and import."""
    return [part.replace("{playwright_module}", str(playwright_module))
            .replace("{evidence_dir}", str(evidence_dir)) for part in command]


NATIVE_CERTIFICATE_CLAIM = "native-certificate-claim"
NATIVE_AUTHORITY_GAP = ("owner-authenticated macOS run/artifact authority: the readiness task needs this exact "
                        "certificate (native_certificate_sha256) attached from an operator surface")


def native_certificate_claim(body, scenario, candidate_id, certificate_sha256, imported_from, evidence_sha256):
    """The row an imported native certificate earns here: a validated claim, never a PASS.

    The sweep cannot authenticate where a certificate came from, so the row
    keeps the certificate and its exact digest, and stays NOT_RUN without
    assertions. Only the readiness adapter credits it, and only when the owner
    records a trusted writer for an artifact with that digest."""
    if not re.fullmatch(r"[0-9a-f]{64}", str(certificate_sha256)):
        raise ValueError("native certificate has no exact sha256 digest")
    return {
        "scenario": scenario["id"], "command": body["command"], "exit_code": None,
        "stdout": json.dumps({"producer": body["producer"],
                              "source_revision": body["source_revision"]}, sort_keys=True),
        "stderr": NATIVE_AUTHORITY_GAP, "outcome": "NOT_RUN", "assertions": [],
        "evidence_type": NATIVE_CERTIFICATE_CLAIM, "certificate_assertions": body["assertions"],
        "missing_capabilities": [NATIVE_AUTHORITY_GAP],
        "cleanup_verified": True, "candidate_id": candidate_id,
        "imported_from": imported_from, "evidence_sha256": evidence_sha256,
        "native_certificate_sha256": certificate_sha256, "native_evidence": body,
    }


def import_platform_evidence(paths, inventory, candidate, repo):
    imported = []
    for path in paths:
        try:
            imported.extend(_import_platform_evidence([path], inventory, candidate, repo))
        except (AttributeError, TypeError, KeyError, ValueError, OSError) as error:
            raise ValueError(f"{path}: invalid platform evidence: {error}") from error
    return imported


def _require_matching_row(path, result, command, candidate_id):
    """Refuse an imported row that ran another command or another candidate."""
    if result.get("command") != command:
        raise ValueError(f"{path}: imported command does not match the required check")
    if result.get("candidate_id") != candidate_id:
        raise ValueError(f"{path}: result candidate does not match report candidate")


def _import_platform_evidence(paths, inventory, candidate, repo):
    imported = []
    candidate_id = candidate["candidate_id"]
    scenarios = {item["id"]: item for item in inventory["scenarios"]}
    for path in paths:
        body = json.loads(path.read_text())
        if body.get("schema_version") == 1:
            scenario = scenarios.get("macos-platform")
            if scenario is None:
                raise ValueError(f"{path}: macos-platform is absent from the inventory")
            validate_hosted_macos_evidence(body, scenario, candidate, repo)
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            imported.append(native_certificate_claim(body, scenario, candidate_id, digest, str(path), digest))
            continue
        if body.get("schema_version") != 2:
            raise ValueError(f"{path}: evidence schema_version is {body.get('schema_version')!r}, expected 2")
        if body.get("candidate", {}).get("id") != candidate_id:
            raise ValueError(f"{path}: evidence candidate id is {body.get('candidate', {}).get('id')!r}, "
                             f"expected {candidate_id!r}")
        for key in ("browser", "environment"):
            if key in body and not isinstance(body[key], dict):
                raise ValueError(f"{path}: {key} must be an object")
        results = body.get("results", [])
        if not isinstance(results, list) or any(not isinstance(result, dict) for result in results):
            raise ValueError(f"{path}: results must be an array of objects")
        for result in results:
            if "retained_evidence" in result and result["retained_evidence"] is not None and not isinstance(result["retained_evidence"], dict):
                raise ValueError(f"{path}: retained_evidence must be an object")
            # These are harness diagnostics, never behavioral scenario evidence.
            if result.get("scenario") in {"inventory-guard", "platform-evidence-import"}:
                continue
            scenario = scenarios.get(result.get("scenario"))
            if not scenario:
                raise ValueError(f"{path}: imported scenario is not declared")
            if scenario.get("capability") == "macos" and "native_evidence" in result:
                # A re-imported certificate stays a claim bound to its
                # original digest; a report row cannot promote it to PASS.
                _require_matching_row(path, result, scenario.get("command"), candidate_id)
                validate_hosted_macos_evidence(result["native_evidence"], scenario, candidate, repo)
                imported.append(native_certificate_claim(
                    result["native_evidence"], scenario, candidate_id,
                    result.get("native_certificate_sha256"), str(path),
                    hashlib.sha256(path.read_bytes()).hexdigest()))
                continue
            if scenario.get("capability") == "local" or result.get("outcome") != "PASS":
                continue
            expected_command = scenario.get("command")
            if scenario.get("capability") == "browser":
                module = body.get("browser", {}).get("playwright_module")
                retained = result.get("retained_evidence") or {}
                directory = retained.get("directory")
                if not isinstance(module, str) or not module or not isinstance(directory, str) or not directory:
                    raise ValueError(f"{path}: browser evidence lacks its recorded runtime paths")
                expected_command = expand_scenario_command(expected_command, module, directory)
            _require_matching_row(path, result, expected_command, candidate_id)
            if set(result.get("assertions", [])) != set(scenario["assertions"]):
                raise ValueError(f"{path}: imported assertions do not match the required guarantees")
            if scenario.get("capability") == "macos":
                raise ValueError(f"{path}: a macOS PASS row without its native certificate earns nothing")
            if scenario.get("capability") == "linux" and body.get("environment", {}).get("os") != "Linux":
                raise ValueError(f"{path}: Linux cases require Linux execution evidence")
            validate_cargo_test_evidence(result["command"], result, scenario.get("required_tests", []),
                                         scenario.get("required_rows", []))
            validate_node_test_evidence(result["command"], result, scenario.get("required_cases", []))
            result = finalize_result(dict(result), result["assertions"], candidate_id)
            imported.append({**result, "imported_from":str(path),
                             "evidence_sha256":hashlib.sha256(path.read_bytes()).hexdigest()})
    return imported
