"""Result finalising, evidence validators and the scenario decision."""

from __future__ import annotations

import hashlib
import json
import re
import runpy
from pathlib import Path

# A release-readiness mount holds its inputs side by side; a checkout groups them.
_NPM_CHECKER = Path(__file__).with_name("check_npm_package.py")
if not _NPM_CHECKER.is_file():
    _NPM_CHECKER = Path(__file__).parents[2] / "release/check_npm_package.py"
validate_npm_evidence = runpy.run_path(str(_NPM_CHECKER))["validate_evidence"]


def is_cargo_test(command):
    return len(command) >= 2 and Path(command[0]).name == "cargo" and command[1] == "test"


def finalize_result(evidence, assertions, candidate_id, failure=None, accept_nonzero=False):
    """Classify one command without letting a capability notice hide a failure.

    An exit-zero command whose evidence is otherwise valid is NOT_RUN when it
    only lacks a capability. A nonzero exit (unless the caller accepts that
    exit), an unknown exit status, unverified cleanup, a validation failure, or
    truncated output is FAIL. Notices and the original diagnostics stay on the
    row in either case.
    """
    evidence["assertions"] = assertions
    evidence["candidate_id"] = candidate_id
    notices = execution_notices(evidence)
    if evidence.get("output_truncated"):
        failure = (failure + "; " if failure else "") + "command output was truncated; execution evidence is incomplete"
    failed = (type(evidence["exit_code"]) is not int
              or (evidence["exit_code"] != 0 and not accept_nonzero)
              or evidence.get("cleanup_verified") is not True or bool(failure))
    if notices:
        evidence["missing_capabilities"] = notices
    if notices and not failed:
        evidence["outcome"] = "NOT_RUN"
        evidence["assertions"] = []
        return evidence
    if failed:
        evidence["outcome"] = "FAIL"
        evidence["assertions"] = []
        if failure:
            evidence["stderr"] = (evidence.get("stderr") or "") + "\nassertion: " + failure
    else:
        evidence["outcome"] = "PASS"
    return evidence


def execution_notices(evidence):
    """A harness success cannot override an explicitly unavailable behavior."""
    output = evidence.get("stdout", "") + "\n" + evidence.get("stderr", "")
    notices = re.findall(r"^(?:SKIP:|DEFERRED:|skipping\b)[^\n]*",
                         output, re.MULTILINE | re.IGNORECASE)
    # A projected install record keeps its notices from the raw output it no longer carries.
    notices.extend(evidence.get("capability_notices") or [])
    if isinstance(evidence.get("preparation"), dict):
        notices.extend(execution_notices(evidence["preparation"]))
    return sorted(set(notices))


def verify_retained_evidence(results):
    """Reopen every referenced byte after all producers have finished."""
    for result in results:
        retained = result.get("retained_evidence")
        if not retained:
            continue
        try:
            directory = Path(retained["directory"]).resolve()
            files = retained["files"]
            if not files:
                raise ValueError("retained evidence manifest is empty")
            for item in files:
                path = (directory / item["path"]).resolve()
                if not path.is_relative_to(directory):
                    raise ValueError(f"retained evidence escapes its directory: {path} is outside {directory}")
                if not path.is_file():
                    raise ValueError(f"retained evidence is missing: {path} is not a file under {directory}")
                if hashlib.sha256(path.read_bytes()).hexdigest() != item["sha256"]:
                    raise ValueError(f"retained evidence hash mismatch: {path}")
        except (OSError, ValueError, KeyError, TypeError) as error:
            result["outcome"] = "FAIL"
            result["assertions"] = []
            result["retained_evidence_error"] = str(error)


def parse_json(evidence, description):
    if evidence["exit_code"] != 0:
        raise ValueError(f"{description} exited {evidence['exit_code']}")
    if not evidence.get("stdout", "").strip():
        raise ValueError(f"{description} returned empty output")
    try:
        return json.loads(evidence["stdout"])
    except json.JSONDecodeError as error:
        raise ValueError(f"{description} returned invalid JSON: {error}") from error


def validate_npm_result(repo, command, evidence):
    if command != ["./scripts/release/smoke-npm-install.sh", "--local-package-check"]:
        raise ValueError("npm assertions require the local candidate package command")
    body = parse_json(evidence, "local npm package check")
    validate_npm_evidence(repo, body)
    evidence["npm_package_evidence"] = body
    archive = repo / body["archive"]["path"]
    evidence["retained_evidence"] = {
        "directory": str(archive.parent),
        "files": [{"path": archive.name, "sha256": body["archive"]["sha256"]}]}
    return body["assertions"]


def validate_plugin_result(repo, command, evidence):
    if command != ["./scripts/plugins/smoke-plugin-install.sh"]:
        raise ValueError("plugin assertions require the plugin-install smoke command")
    if evidence.get("exit_code") != 0:
        raise ValueError(f"plugin-install smoke exited {evidence.get('exit_code')}")
    stdout = evidence.get("stdout", "")
    required = (
        "plugin-installs-from-candidate-assets",
        "plugin-invalid-install-is-refused",
    )
    # The smoke prints each delimited `label:` only after exercising it: the
    # valid-install label after the scratch installs are checked, and the
    # refusal label only after both validators reject an invalid candidate.
    missing = [label for label in required if f"{label}:" not in stdout]
    if missing:
        raise ValueError(f"plugin-install smoke did not exercise: {', '.join(missing)}")
    return list(required)


def cargo_outer_suites(command, evidence):
    """Attribute libtest reports to outer suites, never to captured test output.

    Cargo's target announcements and each libtest running/count/results frame
    must agree. With --show-output, diagnostic blocks belong to a named outer
    case and end only at the complete outer successes/failures table. Raw
    diagnostics remain available to notice and behavioral-row classification.
    Unframed/interleaved reports (including ambiguous --nocapture) fail closed.
    """
    stdout = re.sub(r"\x1b\[[0-9;]*m", "", evidence.get("stdout", ""))
    stderr = re.sub(r"\x1b\[[0-9;]*m", "", evidence.get("stderr", ""))
    targets = re.findall(r"^\s*Running (.+)$|^\s*Doc-tests (.+)$", stderr, re.MULTILINE)
    targets = [running or f"Doc-tests {doc}" for running, doc in targets]
    if not targets:
        raise ValueError("cargo test has no authoritative outer target announcements")
    if re.search(r"^test result:", stderr, re.MULTILINE):
        raise ValueError("cargo test has ambiguous summaries on stderr")
    if "--test" in command:
        name = command[command.index("--test") + 1]
        source = rf"tests/{re.escape(name)}(?:\.rs|/main\.rs)"
        binary = re.escape(name.replace("-", "_"))
        if len(targets) != 1 or not re.fullmatch(rf"{source} \(.*/{binary}-[^/]+\)", targets[0]):
            raise ValueError("cargo test executed the wrong or extra test target")
    if "--lib" in command and (len(targets) != 1 or not targets[0].startswith("unittests ")):
        raise ValueError("cargo test executed the wrong or extra library target")
    suites = []
    active = None
    diagnostic = False
    child_owner = None
    pending_case = None
    tables = {}
    lines = stdout.splitlines()
    index = 0
    while index < len(lines):
        line = lines[index]
        index += 1
        if child_owner is not None:
            if line == f"qa-child-output-end: {child_owner}":
                child_owner = None
            continue
        # Serial libtest writes the case prefix before invoking it. A locked
        # stdout frame can therefore split its result row across child output.
        child_start = re.fullmatch(
            r"(?:(test (\S+)(?: - should panic)? \.\.\. ))?qa-child-output-begin: (\S+)", line)
        if child_start and not diagnostic:
            if not active:
                raise ValueError("cargo test child output has no owning outer suite")
            child_owner = child_start[3]
            if child_start[1]:
                if pending_case or child_start[2] != child_owner:
                    raise ValueError("cargo test child frame disagrees with pending outer case")
                pending_case = (child_start[1], child_start[2])
            if pending_case and pending_case[1] != child_owner:
                raise ValueError("cargo test child frame disagrees with pending outer case")
            active["child_owners"].add(child_owner)
            continue
        if line.startswith("qa-child-output-end:") and not diagnostic:
            raise ValueError("cargo test child output has an unmatched end")
        if pending_case:
            if not line.strip():
                continue
            if not re.fullmatch(r"(ok|FAILED|ignored)(?:, .*)?", line):
                raise ValueError("cargo test has an incomplete pending outer result")
            line = pending_case[0] + line
            pending_case = None
        # Libtest encloses captured output under a known case. A diagnostic
        # may itself contain running/results/FAILED lines; none owns a suite.
        header = re.fullmatch(r"---- (.+) stdout ----", line)
        if header and active and len(active["cases"]) == active["selected"]:
            if header[1] not in active["cases"] or active["cases"][header[1]] == "ignored":
                raise ValueError("cargo test captured output has ambiguous case ownership")
            diagnostic = True
            tables = {}
            continue
        if active and len(active["cases"]) == active["selected"] and line in ("successes:", "failures:"):
            status = "ok" if line == "successes:" else "FAILED"
            names = []
            cursor = index
            while cursor < len(lines) and lines[cursor].startswith("    "):
                names.append(lines[cursor].strip())
                cursor += 1
            expected = {name for name, outcome in active["cases"].items() if outcome == status}
            if names and len(names) == len(set(names)) and set(names) == expected:
                tables[status] = expected
                index = cursor
                continue
        summary = re.fullmatch(
            r"test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; "
            r"0 measured; \d+ filtered out; finished in [0-9.]+s", line)
        if summary:
            if not active:
                raise ValueError("cargo test summary has no owning outer suite")
            expected_tables = {status for status in ("ok", "FAILED")
                               if status in active["cases"].values()}
            if diagnostic and not expected_tables.issubset(tables):
                continue
            counts = [sum(outcome == status for outcome in active["cases"].values())
                      for status in ("ok", "FAILED", "ignored")]
            if len(active["cases"]) != active["selected"] or counts != [int(summary[n]) for n in (2, 3, 4)]:
                raise ValueError("cargo test outer rows and completed counts disagree")
            if any(active["cases"].get(owner) != "ok" for owner in active["child_owners"]):
                raise ValueError("cargo test forwarded child output has no passing outer owner")
            active["child_owners"] = sorted(active["child_owners"])
            active.update(outcome=summary[1], passed=counts[0], failed=counts[1], ignored=counts[2])
            suites.append(active)
            active = None
            diagnostic = False
            tables = {}
            continue
        if diagnostic:
            continue
        if line.startswith("test result:"):
            raise ValueError("cargo test has a malformed or truncated outer summary")
        running = re.fullmatch(r"running (\d+) tests?", line)
        if running:
            if active:
                raise ValueError("cargo test has ambiguous overlapping outer suites")
            active = {"selected": int(running[1]), "cases": {}, "child_owners": set()}
            continue
        case = re.fullmatch(r"test (.+?)(?: - should panic)? \.\.\. (ok|FAILED|ignored)(?:, .*)?", line)
        if case:
            if not active or case[1] in active["cases"]:
                raise ValueError("cargo test row has no unique outer owner")
            active["cases"][case[1]] = case[2]
    if active or child_owner is not None or pending_case is not None or len(suites) != len(targets):
        raise ValueError("cargo test has missing or incomplete outer target reports")
    for suite, target in zip(suites, targets):
        suite["target"] = target
    return suites


def validate_cargo_test_evidence(command, evidence, required_tests=(), required_rows=()):
    """Require completed, non-vacuous Rust tests, including command-kind suites."""
    if not is_cargo_test(command):
        return
    if evidence.get("exit_code") != 0:
        raise ValueError("cargo test command did not exit successfully")
    if evidence.get("output_truncated"):
        raise ValueError("cargo test output was truncated; behavioral evidence is incomplete")
    suites = cargo_outer_suites(command, evidence)
    evidence["outer_suites"] = suites
    passed = sum(row["passed"] for row in suites)
    failed = sum(row["failed"] for row in suites)
    evidence["test_counts"] = {"passed": passed, "failed": failed,
                               "ignored": sum(row["ignored"] for row in suites),
                               "suites": len(suites)}
    passing_tests = sorted({name for suite in suites for name, status in suite["cases"].items() if status == "ok"})
    evidence["passing_tests"] = passing_tests
    if failed or any(row["outcome"] != "ok" for row in suites):
        raise ValueError("cargo test reported failing outer tests")
    if passed == 0:
        raise ValueError("cargo test executed zero passing tests; check the selection")
    missing = set(required_tests) - set(passing_tests)
    if missing:
        raise ValueError(f"cargo test did not pass the required behavioral cases: {sorted(missing)}")
    completed_rows = sorted(set(re.findall(
        r"^qa-scenario-pass: (\S+)$",
        evidence.get("stdout", "") + "\n" + evidence.get("stderr", ""), re.MULTILINE)))
    evidence["passing_rows"] = completed_rows
    missing_rows = set(required_rows) - set(completed_rows)
    if missing_rows:
        raise ValueError(f"cargo test did not complete required behavioral rows: {sorted(missing_rows)}")


def is_node_test(command):
    return (len(command) >= 2 and Path(command[0]).name == "node"
            and "--test" in command)


class NodeTestSkipped(ValueError):
    """Node evidence is otherwise valid but includes unavailable cases."""


def validate_node_test_evidence(command, evidence, required_cases=()):
    """Require named Node TAP cases to have actually executed and passed.

    A successful Node exit alone cannot establish that a browser measurement
    ran: a required case may be skipped (kit unavailable / launch failure
    converted to a skip) or absent (renamed/filtered). Mock cases in the same
    files execute either way, so only the named cases are measurement evidence.
    Populates executed/skipped/failed case lists on ``evidence`` before raising.
    """
    if not is_node_test(command):
        return
    output = evidence.get("stdout", "") + "\n" + evidence.get("stderr", "")
    executed, skipped, failed = [], [], []
    for raw in output.splitlines():
        match = re.match(r"^(ok|not ok) \d+ - (.+)$", raw.strip())
        if not match:
            continue
        name = match.group(2).strip()
        directive = None
        if " # " in name:
            name, directive = (part.strip() for part in name.split(" # ", 1))
        if match.group(1) == "not ok":
            failed.append(name)
        elif directive and directive.upper().startswith(("SKIP", "TODO")):
            skipped.append(name)
        else:
            executed.append(name)
    # Suite rows (e.g. a describe block) are not cases; required names are
    # leaf cases, so suite pass/fail is covered by its leaf rows and exit code.
    evidence["executed_cases"] = sorted(set(executed))
    evidence["skipped_cases"] = sorted(set(skipped))
    evidence["failed_cases"] = sorted(set(failed))
    summary = {}
    for key in ("tests", "pass", "fail", "skipped"):
        found = re.search(rf"^# {key} (\d+)$", output, re.MULTILINE)
        if found:
            summary[key] = int(found.group(1))
    if summary:
        evidence["node_test_counts"] = summary
    if evidence.get("exit_code") != 0:
        raise ValueError("node test command did not exit successfully")
    if evidence.get("output_truncated"):
        raise ValueError("node test output was truncated; behavioral evidence is incomplete")
    if failed or summary.get("fail"):
        raise ValueError(f"node test reported failing cases: {sorted(set(failed))}")
    missing = sorted(set(required_cases) - set(executed) - set(skipped))
    if missing:
        raise ValueError(f"node test did not execute the required browser cases: {missing}")
    skipped_required = sorted(set(required_cases) & set(skipped))
    if skipped_required:
        raise NodeTestSkipped(f"required browser case skipped: {skipped_required}")
    if skipped:
        raise NodeTestSkipped(f"node test skipped cases: {sorted(set(skipped))}")
    if not executed:
        raise ValueError("node test executed zero passing cases; check the selection")


def scenario_finding(scenario, kind, detail):
    """One finding: the typed scenario and kind, beside the text readers see."""
    return {"scenario": scenario, "kind": kind, "finding": f"{scenario}: {detail}"}


def scenario_decision(inventory, results, candidate_id):
    """Return whether the sweep passes, and a finding record for each reason it does not."""
    verify_retained_evidence(results)
    failures = []
    for scenario in inventory["scenarios"]:
        if not scenario["required"]:
            continue
        if scenario.get("kind") == "coverage-gap":
            failures.append(scenario_finding(
                scenario["id"], "coverage-gap",
                f"required coverage gap: {scenario.get('coverage_gap')}"))
            continue
        if scenario.get("coverage_gaps"):
            failures.append(scenario_finding(
                scenario["id"], "boundary-coverage-gap",
                f"required boundary coverage gaps: {scenario['coverage_gaps']}"))
            continue
        rows = [row for row in results if row["scenario"] == scenario["id"]]
        if scenario.get("capability") == "browser":
            for row in rows:
                if row["outcome"] == "PASS" and not row.get("retained_evidence"):
                    row.update(outcome="FAIL", assertions=[],
                               retained_evidence_error="browser execution has no retained evidence manifest")
        observed = {item for row in rows for item in row.get("assertions", [])}
        required = set(scenario["assertions"])
        if not rows:
            failures.append(scenario_finding(
                scenario["id"], "missing-evidence", "missing evidence"))
        elif any(row["outcome"] not in ("PASS", "NOT_RUN") for row in rows):
            failures.append(scenario_finding(
                scenario["id"], "failed-evidence", "failed evidence"))
        elif any(row["outcome"] != "PASS" for row in rows):
            failures.append(scenario_finding(scenario["id"], "unrun-evidence", "unrun evidence"))
        elif observed != required:
            failures.append(scenario_finding(
                scenario["id"], "assertion-mismatch",
                f"assertions missing={sorted(required-observed)} "
                f"unexpected={sorted(observed-required)}"))
        elif any(row.get("candidate_id") != candidate_id for row in rows):
            failures.append(scenario_finding(
                scenario["id"], "stale-candidate", "mixed or stale candidate evidence"))
        else:
            for case in scenario.get("retired_cases") or []:
                command = case.get("command") if isinstance(case, dict) else None
                if command and not any(row.get("command") == command for row in rows):
                    failures.append(scenario_finding(
                        scenario["id"], "retired-case-unexecuted",
                        f"retired case {case.get('retired')} has no executed command"))
    for surface, reason in inventory.get("required_capability_gaps", {}).items():
        failures.append({"surface": surface, "kind": "capability-gap",
                         "finding": f"{surface}: required capability gap: {reason}"})
    return not failures, failures
