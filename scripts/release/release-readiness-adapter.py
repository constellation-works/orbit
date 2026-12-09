#!/usr/bin/env python3
"""Judge release-readiness evidence for Orbit's `release-readiness/v1` contract.

Reads one JSON document on stdin and prints one verdict on stdout. The input's
`trusted` block and `tasks` come from the owner's records; `evidence` is what the
run left, which this script checks but never believes. It owns this workspace's
QA, security and preparation policy. It writes nothing, reaches nothing, and any
gap answers `unavailable`, so only complete evidence can pass.

Forms:
  qa-full-sweep    the full QA report and supplemental forecast scenarios
  security-review  the structured scope, evidence and finding references
  release-prep     the actual canonical preparation handoff; a board-busy or
                   nothing-to-release probe is a valid outcome that never passes

Exit status is 0 for every verdict, so nonzero means the adapter itself failed.
"""

import copy
import functools
import hashlib
import json
import os
import platform
import re
import runpy
import sys
from pathlib import Path

SCHEMA_VERSION = 1
CONTRACT = "release-readiness/v1"
SHA_RE = re.compile(r"[0-9a-f]{40}")
DIGEST_RE = re.compile(r"[0-9a-f]{64}")
# Writer classes the owner stamps from the write path itself: an operator
# surface outside any agent run, or Orbit's own machinery. An agent-attached
# artifact has no class, whatever its content says about its origin.
AUTHORITATIVE_WRITERS = {"operator", "system"}
NATIVE_CLAIM = "native-certificate-claim"
# The OS this adapter itself runs on: the owner's sandbox, not the candidate's
# report. A Linux scenario row that was not imported ran on this host.
HOST_OS = platform.system()

QA_REPORT = "qa-full-sweep-report.json"
QA_FORECAST = "forecast-history-qa.json"
QA_CAPABILITY_EVIDENCE = "capability-gap-evidence.json"
QA_INVENTORY = "qa-full-sweep-inventory.json"
# The native definition's required supplemental forecast scenarios.
QA_FORECAST_SCENARIOS = ("legacy-history", "forecast-contract", "rendered-behavior", "historical-evidence")

SECURITY_EVIDENCE = "security-review-evidence.json"
SECURITY_AREAS = ("application-code", "dependencies", "secret-handling", "configuration")
BLOCKING_PRIORITIES = {"high", "critical"}
RESOLVED_STATUSES = {"done", "rejected"}

PREP_EVIDENCE = "release-prep-evidence.json"
PREP_TITLE_RE = re.compile(r"Prepare v(\d+)\.(\d+)\.(\d+) release")
PREP_TAGS = {"release", "no-diff-expected"}
PREP_CONTEXT = {"file:CHANGELOG.md", "file:Cargo.toml", "file:Cargo.lock", "file:npm/package.json"}
OPEN_STATUSES = {"backlog", "proposed", "in-progress", "review", "blocked"}


class Verdict(Exception):
    """Stop judging with one normalized result."""

    def __init__(self, status, code, detail):
        super().__init__(detail)
        self.status = status
        self.code = code
        self.detail = detail


def unavailable(code, detail):
    raise Verdict("unavailable", code, detail)


def blocked(code, detail):
    raise Verdict("blocked", code, detail)


def artifact_json(request, path):
    """A listed artifact's parsed JSON; a missing or unparsable one is a gap."""
    entry = request["evidence"]["artifacts"].get(path)
    if entry is None:
        unavailable("evidence-missing", f"the evidence does not list `{path}`")
    body = entry.get("json")
    if not isinstance(body, dict):
        unavailable("evidence-malformed", f"`{path}` is not a JSON object")
    return body


def expect_revision(actual, trusted, where):
    if actual != trusted:
        unavailable("evidence-stale", f"{where} covers revision {actual!r}, not {trusted}")


def expect_refs_listed(request, refs, where):
    """Every evidence reference must name an artifact the manifest digests."""
    listed = request["evidence"]["artifacts"]
    if not isinstance(refs, list) or not refs:
        unavailable("evidence-missing", f"{where} cites no evidence")
    for ref in refs:
        if not isinstance(ref, str) or ref not in listed:
            unavailable("evidence-missing", f"{where} cites `{ref}`, which the manifest does not list")


def load_inventory():
    root = os.environ.get("ORBIT_SCRIPT_IN")
    if not root:
        unavailable("inventory-unavailable", "no inventory file was mounted for the adapter")
    path = Path(root) / QA_INVENTORY
    try:
        raw = path.read_bytes()
        return json.loads(raw), hashlib.sha256(raw).hexdigest()
    except (OSError, ValueError) as error:
        unavailable("inventory-unavailable", f"the QA inventory is unreadable: {error}")


def authenticated_native_certificate(request, row, name):
    """The certificate a native row names, read from an owner-authenticated artifact.

    The row's certificate, producer fields, transcripts and source hashes are
    all candidate-written, so none of them authenticates itself. The owner's
    trusted artifact authority must record a trusted writer for an evidence
    artifact whose exact digest is the row's native_certificate_sha256, and
    that artifact must be the very certificate the row carries."""
    digest = row.get("native_certificate_sha256")
    if not isinstance(digest, str) or not DIGEST_RE.fullmatch(digest):
        unavailable("platform-evidence-unauthenticated", f"{name} names no native certificate digest")
    authority = request["trusted"].get("artifact_authority")
    if not isinstance(authority, dict):
        unavailable("platform-evidence-unauthenticated",
                    f"{name}: the owner supplied no artifact authority for native evidence")
    artifacts = request["evidence"]["artifacts"]
    for path, entry in authority.items():
        if not (isinstance(entry, dict) and entry.get("sha256") == digest
                and entry.get("writer") in AUTHORITATIVE_WRITERS):
            continue
        listed = artifacts.get(path)
        if not isinstance(listed, dict) or listed.get("sha256") != digest:
            continue
        certificate = listed.get("json")
        if isinstance(certificate, dict) and certificate == row.get("native_evidence"):
            return certificate
    unavailable("platform-evidence-unauthenticated",
                f"{name}: no operator- or Orbit-written artifact has the native certificate digest {digest}")


@functools.lru_cache(maxsize=1)
def load_harness():
    """Load the QA sweep harness module from the mounted inputs or checkout."""
    root = os.environ.get("ORBIT_SCRIPT_IN")
    path = Path(root) / "test-qa-full-sweep.py" if root else Path(__file__).parents[1] / "qa/test-qa-full-sweep.py"
    return runpy.run_path(str(path))


def judge_native_rows(request, scenario, rows):
    """A macOS scenario earns its assertions only from an authenticated certificate.

    The QA sweep records an imported certificate as a NOT_RUN claim; this is
    where it is credited, through the harness's content validator after the
    owner's artifact authority has bound its exact digest."""
    name = scenario["id"]
    inputs = Path(os.environ["ORBIT_SCRIPT_IN"])
    source_files = {
        path: inputs / Path(path).name
        for path in (
            "scripts/ci/check-ci-macos.sh", "scripts/qa/qa-full-sweep-inventory.json",
            "scripts/qa/test-qa-full-sweep.py", ".github/workflows/ci-macos.yml",
        )
    }
    for row in rows:
        if row.get("evidence_type") != NATIVE_CLAIM:
            unavailable("platform-evidence-missing", f"{name} has a row that is not a native certificate claim")
        certificate = authenticated_native_certificate(request, row, name)
        if row.get("certificate_assertions") != certificate.get("assertions"):
            unavailable("assertions-mismatch", f"{name} claims assertions its certificate does not carry")
    try:
        validate_native = load_harness()["validate_hosted_macos_evidence"]
        report = artifact_json(request, QA_REPORT)
        candidate = {"head": report["candidate"]["source_revision"],
                     "status": report["source_state"]["status"]}
        for row in rows:
            validate_native(row["native_evidence"], scenario, candidate, inputs, source_files=source_files)
    except (OSError, ImportError, KeyError, TypeError, AttributeError, ValueError) as error:
        unavailable("platform-evidence-missing", f"{name} has no valid macOS evidence: {error}")


def imported_linux_qa_passes(body, scenario, candidate_id, revision, inventory_sha, *, harness=None):
    """Whether an owner-authenticated artifact is a clean Linux QA report for this
    candidate that passes `scenario`: the candidate, pinned revision and coverage
    inventory match, the checkout was clean, the report ran on Linux, and every
    row for the scenario is a PASS for this candidate with the scenario's command,
    per-row required assertions, and valid harness execution evidence."""
    if not isinstance(body, dict) or body.get("schema_version") != 2:
        return False
    candidate = body.get("candidate")
    if not isinstance(candidate, dict) or candidate.get("id") != candidate_id \
            or candidate.get("source_revision") != revision:
        return False
    if body.get("inventory_sha256") != inventory_sha:
        return False
    state, environment = body.get("source_state"), body.get("environment")
    if not isinstance(state, dict) or state.get("status") != []:
        return False
    if not isinstance(environment, dict) or environment.get("os") != "Linux":
        return False
    results = body.get("results")
    if not isinstance(results, list):
        return False
    rows = [row for row in results if isinstance(row, dict) and row.get("scenario") == scenario["id"]]
    if not rows:
        return False
    if harness is None:
        try:
            harness = load_harness()
        except (OSError, ImportError):
            return False
    expected_command = scenario.get("command")
    expected_assertions = set(scenario.get("assertions", []))
    required_tests = scenario.get("required_tests", [])
    required_rows = scenario.get("required_rows", [])
    required_cases = scenario.get("required_cases", [])
    is_cargo_kind = scenario.get("kind") == "cargo-test"
    for row in rows:
        if row.get("candidate_id") != candidate_id or row.get("outcome") != "PASS" \
                or row.get("command") != expected_command:
            return False
        assertions = row.get("assertions")
        if not isinstance(assertions, list) or not all(isinstance(item, str) for item in assertions):
            return False
        if set(assertions) != expected_assertions:
            return False
        row_copy = copy.deepcopy(row)
        try:
            if is_cargo_kind and not harness["is_cargo_test"](row_copy["command"]):
                return False
            harness["validate_cargo_test_evidence"](
                row_copy["command"], row_copy, required_tests, required_rows,
            )
            harness["validate_node_test_evidence"](
                row_copy["command"], row_copy, required_cases,
            )
            finalized = harness["finalize_result"](row_copy, list(assertions), candidate_id)
        except (KeyError, TypeError, AttributeError, ValueError):
            return False
        if finalized.get("outcome") != "PASS" or set(finalized.get("assertions", [])) != expected_assertions:
            return False
    return True


def authenticated_imported_evidence(request, report, scenario, row):
    """An imported Linux row, bound to an owner-authenticated Linux QA report.

    `imported_from` and `evidence_sha256` are candidate-written, so a truthy
    value proves nothing. The digest must be exact and name an artifact the
    owner's authority records as operator- or Orbit-written. That artifact must
    itself be a clean Linux QA report for this candidate that passes the
    scenario (see `imported_linux_qa_passes`). Any other authenticated artifact,
    such as a macOS certificate, earns no Linux row."""
    name = scenario["id"]
    digest = row.get("evidence_sha256")
    if not isinstance(row.get("imported_from"), str) or not row["imported_from"]:
        unavailable("platform-evidence-missing", f"{name} has an imported row with no source")
    if not isinstance(digest, str) or not DIGEST_RE.fullmatch(digest):
        unavailable("platform-evidence-missing", f"{name} has an imported row with no exact evidence digest")
    authority = request["trusted"].get("artifact_authority")
    if not isinstance(authority, dict):
        unavailable("platform-evidence-unauthenticated",
                    f"{name}: the owner supplied no artifact authority for imported evidence")
    artifacts = request["evidence"]["artifacts"]
    revision = request["trusted"]["source_revision"]
    for path, entry in authority.items():
        if not (isinstance(entry, dict) and entry.get("sha256") == digest
                and entry.get("writer") in AUTHORITATIVE_WRITERS):
            continue
        listed = artifacts.get(path)
        if not isinstance(listed, dict) or listed.get("sha256") != digest:
            continue
        if imported_linux_qa_passes(listed.get("json"), scenario, report["candidate"]["id"], revision,
                                    report["inventory_sha256"]):
            return
        unavailable("platform-evidence-missing",
                    f"{name}: the authenticated artifact `{path}` is not a clean Linux QA report "
                    f"that passes this scenario for this candidate")
    unavailable("platform-evidence-unauthenticated",
                f"{name}: no operator- or Orbit-written artifact has the imported evidence digest {digest}")


def judge_linux_rows(request, report, scenario, rows):
    """A Linux scenario's rows ran on this trusted Linux host, or were imported
    from a Linux QA report the owner authenticated. The report's own environment
    block is candidate-written, so it can only agree with the host, never replace it."""
    for row in rows:
        if row.get("imported_from") or row.get("evidence_sha256"):
            authenticated_imported_evidence(request, report, scenario, row)
        elif HOST_OS != "Linux" or (report.get("environment") or {}).get("os") != "Linux":
            unavailable("platform-evidence-missing", f"{scenario['id']} has no matching Linux evidence")


def judge_qa_results(request, inventory, report, candidate_id):
    """The inventory is the read-only coverage contract: every required scenario
    needs a passing, same-candidate result with exactly its required assertions.
    A macOS scenario instead needs an authenticated native certificate for each
    claim row. Returns the scenarios discharged that way."""
    results = report.get("results")
    if not isinstance(results, list):
        unavailable("report-malformed", "the report has no results")
    discharged = set()
    for scenario in inventory["scenarios"]:
        if not scenario.get("required"):
            continue
        name = scenario["id"]
        if scenario.get("kind") == "coverage-gap" or scenario.get("coverage_gaps"):
            unavailable("required-coverage-gap", f"{name} has a required coverage gap")
        rows = [row for row in results if isinstance(row, dict) and row.get("scenario") == name]
        if not rows:
            unavailable("scenario-missing", f"required scenario {name} has no result")
        capability = scenario.get("capability")
        if capability == "macos":
            if any(row.get("candidate_id") != candidate_id for row in rows):
                unavailable("evidence-stale", f"required scenario {name} ran on another candidate")
            judge_native_rows(request, scenario, rows)
            discharged.add(name)
            continue
        if any(row.get("outcome") != "PASS" for row in rows):
            unavailable("scenario-not-passed", f"required scenario {name} did not pass")
        if any(row.get("candidate_id") != candidate_id for row in rows):
            unavailable("evidence-stale", f"required scenario {name} ran on another candidate")
        observed = {item for row in rows for item in row.get("assertions", [])}
        if observed != set(scenario.get("assertions", [])):
            unavailable("assertions-mismatch", f"required scenario {name} has different assertions")
        # Parity with producer scenario_decision in test-qa-full-sweep.py:
        # a required browser PASS row needs a retained-evidence manifest with
        # a directory and at least one file (verify_retained_evidence rejects
        # an empty one), and every retired case with a command needs a row
        # that executed that command.
        if scenario.get("capability") == "browser" and any(
                not (isinstance(row.get("retained_evidence"), dict)
                     and row["retained_evidence"].get("directory")
                     and row["retained_evidence"].get("files")) for row in rows):
            unavailable("retained-evidence-missing",
                        f"required scenario {name} has a browser PASS row without a non-empty retained_evidence manifest")
        for case in scenario.get("retired_cases") or []:
            command = case.get("command") if isinstance(case, dict) else None
            if command and not any(row.get("command") == command for row in rows):
                unavailable("retired-case-not-executed",
                            f"required scenario {name} retired case {case.get('retired')} has no executed command")
        if capability == "linux":
            judge_linux_rows(request, report, scenario, rows)
        # Builtin probes are independent commands; refusals deliberately exit
        # nonzero, while all other commands must exit zero. Inventory-guard is
        # an in-process inventory evaluation, not an executed command.
        if scenario.get("kind") == "builtin" and name != "inventory-guard":
            refusal_assertions = {
                "cross-workspace-task-read-refused", "invalid-setting-refused-without-byte-change",
                "immutable-machine-id-refused-without-mutation", "immutable-task-prefix-refused-without-mutation",
                "workspace-scoped-machine-key-refused-without-mutation", "invalid-rename-refused-without-mutation",
                "legacy-dry-run-reports-pending-without-mutation", "newer-state-refused-without-mutation",
            }
            for row in rows:
                command = row.get("command")
                assertions = row.get("assertions")
                is_refusal = isinstance(assertions, list) and len(assertions) == 1 and assertions[0] in refusal_assertions
                code = row.get("exit_code")
                if (not isinstance(command, list) or not command or not all(isinstance(arg, str) and arg for arg in command)
                        or type(code) is not int or (code == 0 if is_refusal else code != 0)
                        or row.get("cleanup_verified") is not True or row.get("output_truncated")
                        or not isinstance(row.get("stdout"), str) or not isinstance(row.get("stderr"), str)):
                    unavailable("execution-evidence-invalid", f"required scenario {name} has invalid builtin command evidence")
        # Builtins contain independently validated commands, some deliberately
        # nonzero. Command scenarios and retired checks have a declared argv
        # and must carry the producer's execution proof on every local row.
        if scenario.get("kind") != "builtin" and scenario.get("command"):
            try:
                harness = load_harness()
                expected = scenario["command"]
                if capability == "browser":
                    module = (report.get("browser") or {}).get("playwright_module")
                    directory = (rows[0].get("retained_evidence") or {}).get("directory")
                    if not isinstance(module, str) or not module or not directory:
                        raise ValueError("browser runtime paths missing")
                    expected = harness["expand_scenario_command"](expected, module, directory)
                if not any(row.get("command") == expected for row in rows):
                    raise ValueError("the scenario command was not executed")
                retired = {tuple(case["command"]): case for case in scenario.get("retired_cases", [])
                           if isinstance(case, dict) and case.get("command")}
                for row in rows:
                    # Imported Linux evidence is independently authenticated and
                    # validated by judge_linux_rows above.
                    if capability == "linux" and (row.get("imported_from") or row.get("evidence_sha256")):
                        continue
                    command = row.get("command")
                    case = retired.get(tuple(command)) if isinstance(command, list) else None
                    if command != expected and case is None:
                        raise ValueError("command does not match the scenario or retired check")
                    assertions = row.get("assertions")
                    if (not isinstance(assertions, list) or not all(isinstance(item, str) for item in assertions)
                            or set(assertions) != (set() if case else set(scenario.get("assertions", [])))):
                        raise ValueError("command row assertions do not match its required checks")
                    proof = copy.deepcopy(row)
                    if scenario.get("kind") == "cargo-test" and case is None and not harness["is_cargo_test"](command):
                        raise ValueError("scenario is not a cargo test")
                    harness["validate_cargo_test_evidence"](
                        command, proof, case.get("command_tests", []) if case else scenario.get("required_tests", []),
                        case.get("command_rows", []) if case else scenario.get("required_rows", []))
                    harness["validate_node_test_evidence"](command, proof, [] if case else scenario.get("required_cases", []))
                    if harness["finalize_result"](proof, row.get("assertions", []), candidate_id).get("outcome") != "PASS":
                        raise ValueError("command execution did not pass")
            except (OSError, ImportError, KeyError, TypeError, AttributeError, ValueError) as error:
                unavailable("execution-evidence-invalid", f"required scenario {name} has invalid execution evidence: {error}")
    return discharged


def judge_capability_gaps(request, inventory, report, candidate_id, revision, native_discharged=()):
    """A required capability gap stays unavailable until evidence for this exact
    candidate discharges it. The report's own decision may then be INCOMPLETE
    only for gaps discharged that way, and for native scenarios whose claim an
    authenticated certificate discharged (the sweep itself never credits one)."""
    gaps = inventory.get("required_capability_gaps", {})
    decision = report.get("decision")
    reported = report.get("findings", [])
    if not isinstance(reported, list):
        unavailable("report-malformed", "the report's findings are not a list")
    if decision == "INCOMPLETE" and not reported:
        # INCOMPLETE must be accounted for: a gap or native finding below. A
        # report that names nothing missing cannot be incomplete.
        unavailable("report-incomplete", "the report is INCOMPLETE but records no finding that accounts for it")
    native_findings = {f"{name}: missing, failed, or unrun evidence" for name in native_discharged}
    findings = [finding for finding in reported if finding not in native_findings]
    if decision in ("PASS", "INCOMPLETE") and not findings and not gaps:
        return
    if decision not in ("PASS", "INCOMPLETE"):
        unavailable("report-malformed", f"the report decision is {decision!r}")
    if gaps and QA_CAPABILITY_EVIDENCE not in request["evidence"]["artifacts"]:
        unavailable("capability-gap", f"required capability gaps are not discharged: {sorted(gaps)}")
    discharged = {}
    if gaps:
        body = artifact_json(request, QA_CAPABILITY_EVIDENCE)
        if body.get("candidate_id") != candidate_id:
            unavailable("evidence-stale", "the capability evidence is for another candidate")
        expect_revision(body.get("source_revision"), revision, "the capability evidence")
        discharged = body.get("surfaces") if isinstance(body.get("surfaces"), dict) else {}
    for surface in gaps:
        entry = discharged.get(surface)
        if not isinstance(entry, dict) or entry.get("outcome") != "PASS":
            unavailable("capability-gap", f"required capability gap {surface} is not discharged")
        expect_refs_listed(request, entry.get("evidence"), f"capability gap {surface}")
    for finding in findings:
        surface = str(finding).split(": required capability gap:", 1)[0]
        if surface == str(finding) or surface not in gaps:
            unavailable("report-incomplete", f"the report records: {finding}")


def judge_qa_forecast(request, candidate_id, revision):
    forecast = artifact_json(request, QA_FORECAST)
    if forecast.get("candidate_id") != candidate_id:
        unavailable("evidence-stale", "the forecast scenarios ran on another candidate")
    expect_revision(forecast.get("source_revision"), revision, "the forecast scenarios")
    scenarios = forecast.get("scenarios")
    if not isinstance(scenarios, list):
        unavailable("evidence-malformed", "the forecast evidence has no scenarios")
    by_id = {row.get("id"): row for row in scenarios if isinstance(row, dict)}
    for name in QA_FORECAST_SCENARIOS:
        row = by_id.get(name)
        if row is None:
            unavailable("scenario-missing", f"forecast scenario {name} has no result")
        if row.get("outcome") != "PASS":
            unavailable("scenario-not-passed", f"forecast scenario {name} did not pass")
        expect_refs_listed(request, row.get("evidence"), f"forecast scenario {name}")


def judge_qa(request):
    revision = request["trusted"]["source_revision"]
    report = artifact_json(request, QA_REPORT)
    if report.get("schema_version") != 2:
        unavailable("report-malformed", "the report has an unknown schema_version")
    candidate = report.get("candidate")
    if not isinstance(candidate, dict) or not candidate.get("id"):
        unavailable("report-malformed", "the report has no candidate")
    expect_revision(candidate.get("source_revision"), revision, "the QA report")
    state = report.get("source_state")
    # The sweep records a clean checkout as an empty status-line list; a
    # missing, null or otherwise shaped status is not proof of a clean one.
    if not isinstance(state, dict) or state.get("status") != []:
        unavailable("candidate-dirty", "the QA report's checkout was not a clean candidate")
    inventory, inventory_sha = load_inventory()
    if report.get("inventory_sha256") != inventory_sha:
        unavailable("inventory-mismatch", "the report ran a different coverage inventory")
    candidate_id = candidate["id"]
    native_discharged = judge_qa_results(request, inventory, report, candidate_id)
    judge_capability_gaps(request, inventory, report, candidate_id, revision, native_discharged)
    judge_qa_forecast(request, candidate_id, revision)


def judge_security(request):
    trusted = request["trusted"]
    body = artifact_json(request, SECURITY_EVIDENCE)
    expect_revision(body.get("source_revision"), trusted["source_revision"], "the security review")
    scope = body.get("scope")
    if not isinstance(scope, list):
        unavailable("evidence-malformed", "the security review has no scope")
    reviewed = {area.get("area"): area for area in scope if isinstance(area, dict)}
    for name in SECURITY_AREAS:
        area = reviewed.get(name)
        if area is None:
            unavailable("scope-incomplete", f"review area {name} is not covered")
        if not area.get("summary"):
            unavailable("scope-incomplete", f"review area {name} has no summary")
        expect_refs_listed(request, area.get("evidence"), f"review area {name}")
    findings = body.get("findings")
    if not isinstance(findings, list):
        unavailable("evidence-malformed", "the security review has no findings list")
    bound = trusted["task_id"]
    spawned = {task["id"]: task for task in request["tasks"]["spawned"]}
    referenced = {task["id"]: task for task in request["tasks"]["referenced"]}
    cited = set()
    unresolved = []
    for finding in findings:
        if not isinstance(finding, dict) or not finding.get("task_id"):
            unavailable("finding-malformed", "a finding names no task")
        disposition = finding.get("disposition", "new")
        if disposition not in ("new", "duplicate"):
            unavailable("finding-malformed", "a finding has an unknown disposition")
        task_id = finding["task_id"]
        cited.add(task_id)
        task = referenced.get(task_id) if disposition == "duplicate" else (
            spawned.get(task_id) or referenced.get(task_id)
        )
        if task is None or task.get("status") == "missing":
            unavailable("finding-unresolved", f"finding task {task_id} does not exist")
        edge = any(
            relation.get("type") == "spawned_from" and relation.get("target") == bound
            for relation in task.get("relations", [])
        )
        if disposition == "duplicate":
            # Duplicates are read back through task_refs, retaining their
            # original provenance. A current-review spawn cannot opt out of
            # the new-finding contract by calling itself a duplicate.
            if task_id in spawned or edge:
                unavailable("finding-not-duplicate", f"finding task {task_id} belongs to this review")
        elif not edge:
            unavailable("finding-unlinked", f"finding task {task_id} is not spawned from this review")
        severity = str(finding.get("severity", "")).lower()
        if (severity in BLOCKING_PRIORITIES or task.get("priority") in BLOCKING_PRIORITIES) and (
            task.get("status") not in RESOLVED_STATUSES
        ):
            unresolved.append(task_id)
    # Trusted spawned work the review omitted is a gap in the evidence itself.
    omitted = sorted(set(spawned) - cited)
    if omitted:
        unavailable("finding-omitted", f"spawned tasks are not reported as findings: {omitted}")
    if unresolved:
        blocked("unresolved-findings", f"release-blocking findings are open: {sorted(unresolved)}")


def expected_version(latest_tag, breaking):
    """This workspace's pre-1.0 policy: a patch bump, or a minor bump for a break."""
    match = re.fullmatch(r"v(\d+)\.(\d+)\.(\d+)", latest_tag or "")
    if match is None:
        unavailable("survey-malformed", f"the survey's latest tag is {latest_tag!r}")
    major, minor, patch = (int(part) for part in match.groups())
    if major != 0:
        unavailable("survey-malformed", "the pre-1.0 version policy does not cover this tag")
    return f"{major}.{minor + 1}.0" if breaking else f"{major}.{minor}.{patch + 1}"


def trusted_prep_survey(trusted):
    """Pinned survey facts the owner obtained independently of the candidate.

    Core derives them from Git at the pinned revision and from owner task
    records (see `run_adapter` in completion.rs) and supplies them in the
    trusted block; a handoff without them has nothing to be checked against.
    """
    survey = trusted.get("release_survey")
    if not isinstance(survey, dict):
        unavailable("trusted-survey-missing",
                    "the owner supplied no independently verified release survey")
    if survey.get("head") != trusted.get("source_revision"):
        unavailable("trusted-survey-malformed", "the trusted survey does not end at the pinned revision")
    commits = survey.get("commits")
    if not isinstance(commits, list) or not all(
            isinstance(commit, str) and SHA_RE.fullmatch(commit) for commit in commits):
        unavailable("trusted-survey-malformed", "the trusted survey has no valid commit range")
    if not isinstance(survey.get("breaking"), bool):
        unavailable("trusted-survey-malformed", "the trusted survey has no breaking classification")
    if not isinstance(survey.get("latest_tag"), str):
        unavailable("trusted-survey-malformed", "the trusted survey has no latest tag")
    return survey


def task_id_order(task):
    """Numeric task-ID order: `ORB-99999` precedes `ORB-100000`."""
    prefix, _, number = str(task["id"]).rpartition("-")
    return (prefix, int(number), "") if prefix and number.isdecimal() else (str(task["id"]), -1, task["id"])


def judge_prep(request):
    trusted = request["trusted"]
    body = artifact_json(request, PREP_EVIDENCE)
    expect_revision(body.get("source_revision"), trusted["source_revision"], "the preparation report")
    scenario = body.get("scenario")
    if scenario == "blocked":
        blocked("prep-board-busy", "the probe reported a busy board; no preparation was accepted")
    if scenario == "no_release":
        blocked("prep-nothing-to-release", "the probe found nothing to release; no preparation was accepted")
    if scenario != "handoff":
        unavailable("evidence-malformed", f"the preparation scenario is {scenario!r}")
    if body.get("blockers"):
        unavailable("prep-inconsistent", "a handoff reports blockers")
    survey = body.get("survey")
    if not isinstance(survey, dict) or not survey.get("commits"):
        unavailable("survey-malformed", "the handoff has no commit survey")
    if survey.get("head") != trusted["source_revision"]:
        unavailable("evidence-stale", "the survey does not end at the pinned revision")
    # Agreement between the candidate evidence and the canonical task (both
    # agent-authored) is not proof: the tag, range and breaking classification
    # must equal the owner's independently verified pinned facts, and the
    # version is derived from those facts, not from the candidate's fields.
    trusted_survey = trusted_prep_survey(trusted)
    if not trusted_survey["commits"]:
        unavailable("survey-mismatch", "the trusted survey is empty; there is nothing to release")
    if survey.get("latest_tag") != trusted_survey["latest_tag"]:
        unavailable("survey-mismatch",
                    f"the handoff tag is {survey.get('latest_tag')!r}; "
                    f"the pinned source gives {trusted_survey['latest_tag']}")
    if sorted(survey.get("commits")) != sorted(trusted_survey["commits"]):
        unavailable("survey-mismatch", "the handoff commit range does not match the pinned source")
    if survey.get("breaking") is not trusted_survey["breaking"]:
        unavailable("survey-mismatch", "the handoff breaking classification does not match the pinned source")
    version = body.get("version")
    expected = expected_version(trusted_survey["latest_tag"], trusted_survey["breaking"])
    if version != expected:
        unavailable("version-mismatch", f"the handoff names {version!r}; the pinned survey gives {expected}")

    canonical = sorted(
        (task for task in request["tasks"]["tagged"]
         if PREP_TITLE_RE.fullmatch(task.get("title", "")) and task.get("status") in OPEN_STATUSES),
        key=task_id_order,
    )
    if not canonical:
        unavailable("handoff-missing", "no open canonical preparation task exists")
    chosen = canonical[0]
    if body.get("canonical_task_id") != chosen["id"]:
        unavailable("handoff-mismatch",
                    f"the handoff names {body.get('canonical_task_id')!r}, not the canonical {chosen['id']}")
    if chosen["title"] != f"Prepare v{version} release":
        unavailable("handoff-mismatch", f"the canonical task is `{chosen['title']}`")
    if not PREP_TAGS.issubset(chosen.get("tags", [])):
        unavailable("handoff-mismatch", "the canonical task lacks its required tags")
    if not PREP_CONTEXT.issubset(chosen.get("context_files", [])):
        unavailable("handoff-mismatch", "the canonical task lacks its release selectors")
    description = chosen.get("description", "")
    if trusted["source_revision"] not in description or version not in description:
        unavailable("handoff-mismatch", "the canonical task does not record its revision and version")


FORMS = {"qa-full-sweep": judge_qa, "security-review": judge_security, "release-prep": judge_prep}


def judge(request):
    form = request.get("form")
    judge_form = FORMS.get(form)
    if judge_form is None:
        unavailable("form-unknown", f"this adapter has no form {form!r}")
    if request.get("contract") != CONTRACT:
        unavailable("contract-unknown", f"this adapter judges {CONTRACT}")
    trusted = request.get("trusted")
    if not isinstance(trusted, dict) or not SHA_RE.fullmatch(str(trusted.get("source_revision"))):
        unavailable("input-malformed", "the input has no trusted source revision")
    if not isinstance(request.get("evidence"), dict) or not isinstance(request["evidence"].get("artifacts"), dict):
        unavailable("input-malformed", "the input has no evidence")
    if not isinstance(request.get("tasks"), dict):
        unavailable("input-malformed", "the input has no task records")
    judge_form(request)


def verdict_for(request):
    status, reasons = "passed", []
    try:
        judge(request)
    except Verdict as verdict:
        status, reasons = verdict.status, [{"code": verdict.code, "detail": verdict.detail}]
    except (KeyError, TypeError, AttributeError, ValueError) as error:
        status = "unavailable"
        reasons = [{"code": "evidence-malformed", "detail": f"the evidence has an unexpected shape: {error!r}"}]
    trusted = request.get("trusted") if isinstance(request.get("trusted"), dict) else {}
    return {
        "schema_version": SCHEMA_VERSION,
        "contract": str(request.get("contract", "")),
        "form": str(request.get("form", "")),
        "task_id": str(trusted.get("task_id", "")),
        "source_revision": str(trusted.get("source_revision", "")),
        "status": status,
        "reasons": reasons,
    }


def main():
    try:
        request = json.load(sys.stdin)
    except ValueError as error:
        request, malformed = {}, error
    else:
        malformed = None if isinstance(request, dict) else "the input is not an object"
        request = request if isinstance(request, dict) else {}
    result = verdict_for(request)
    if malformed is not None:
        result["status"] = "unavailable"
        result["reasons"] = [{"code": "input-malformed", "detail": str(malformed)}]
    json.dump(result, sys.stdout, sort_keys=True)
    print()


if __name__ == "__main__":
    main()
