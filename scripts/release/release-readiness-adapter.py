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
TASK_ID_RE = re.compile(r"[A-Za-z][A-Za-z0-9_-]{0,63}")
TAG_RE = re.compile(r"v\d+\.\d+\.\d+(?:[-+][A-Za-z0-9._-]+)?")
# Writer classes the owner stamps from the write path itself: an operator
# surface outside any agent run, or Orbit's own machinery. An agent-attached
# artifact has no class, whatever its content says about its origin.
AUTHORITATIVE_WRITERS = {"operator", "system"}
NATIVE_CLAIM = "native-certificate-claim"
# Kinds of the sweep's finding records that evidence can discharge.
UNRUN_FINDING = "unrun-evidence"
CAPABILITY_GAP_FINDING = "capability-gap"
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
SECURITY_BOUNDARIES = (
    "role-and-room-authorization",
    "secret-handling-in-shipped-procedures",
    "update-provenance",
    "command-rendering",
    "generated-context-trust",
)
SEGMENT_BOUNDARIES = set(SECURITY_BOUNDARIES) | {
    "authority",
    "secret_handling",
    "installers",
    "command_execution",
    "generated_context",
    "unmapped",
}
SECURITY_CLEARING_OUTCOMES = {"clean", "findings_filed"}
SECURITY_NON_CLEARING_OUTCOMES = {"incomplete", "skipped", "failed"}
SEGMENT_CERTIFYING_DECISIONS = {"clean", "findings_recorded", "findings_filed"}
SEGMENT_NON_CERTIFYING_DECISIONS = {"incomplete", "skipped", "failed"}
SEGMENT_KINDS = {"scoped_review", "full_review", "fresh_review"}
BASELINE_KINDS = {"release_tag", "accepted_review", "missing", "unrelated"}
BOUNDARY_STATUSES = {"verified", "finding", "gap", "not_applicable"}
PRIOR_MISS_GUARD_STATUSES = {"verified", "missing", "regressed"}
BLOCKING_PRIORITIES = {"high", "critical"}
RESOLVED_STATUSES = {"done", "rejected"}

PREP_EVIDENCE = "release-prep-evidence.json"
PREP_TAGS = {"release", "no-diff-expected"}
# The release runbook's context selectors (RELEASING.md section 6). A canonical
# task, created or reused, must carry all of them; extra owner selectors are fine.
PREP_CONTEXT = {
    "file:CHANGELOG.md", "file:Cargo.toml", "file:Cargo.lock",
    "file:desktop/Cargo.toml", "file:desktop/Cargo.lock",
    "file:npm/package.json", "file:server.json",
    "file:plugin/.claude-plugin/plugin.json", "file:plugin/.codex-plugin/plugin.json",
    "file:plugin/plugin.json", "file:plugin/mcp.json", "file:plugin/.mcp.json",
    "file:scripts/release/smoke-npm-install.sh", "file:scripts/plugins/smoke-plugin-install.sh",
}
OPEN_STATUSES = {"backlog", "proposed", "in-progress", "review", "blocked"}


class Verdict(Exception):
    """Stop judging with one normalized result."""

    def __init__(self, status, code, detail, reasons=None):
        super().__init__(detail)
        self.status = status
        self.code = code
        self.detail = detail
        self.reasons = reasons if reasons is not None else [{"code": code, "detail": detail}]


def unavailable(code, detail):
    raise Verdict("unavailable", code, detail)


def blocked(code, detail):
    raise Verdict("blocked", code, detail)


def is_sha(value):
    return isinstance(value, str) and bool(SHA_RE.fullmatch(value))


def is_task_id(value):
    return isinstance(value, str) and bool(TASK_ID_RE.fullmatch(value))


def extract_commit_sha(value):
    """Accept either a plain 40-char SHA or a SourceRevision object `{commit, tree}`."""
    if isinstance(value, dict):
        value = value.get("commit")
    return value if is_sha(value) else None


def format_commit_sample(commits):
    sample = ", ".join(commit[:12] for commit in commits[:5])
    return f"{sample} (and {len(commits) - 5} more)" if len(commits) > 5 else sample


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
    for row in rows:
        if row.get("evidence_type") != NATIVE_CLAIM:
            unavailable("platform-evidence-missing", f"{name} has a row that is not a native certificate claim")
        certificate = authenticated_native_certificate(request, row, name)
        if row.get("certificate_assertions") != certificate.get("assertions"):
            unavailable("assertions-mismatch", f"{name} claims assertions its certificate does not carry")
    try:
        harness = load_harness()
        source_files = {path: inputs / Path(path).name for path in harness["NATIVE_SOURCE_PATHS"]}
        validate_native = harness["validate_hosted_macos_evidence"]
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
    records = report.get("finding_records")
    if not isinstance(records, list) or not all(isinstance(record, dict) for record in records):
        unavailable("report-malformed", "the report has no structured finding records")
    # The records are what is judged, so none of the listed findings may lack one.
    if [record.get("finding") for record in records] != reported:
        unavailable("report-incomplete", "the report's finding records do not match its findings")
    findings = [record for record in records
                if record.get("kind") != UNRUN_FINDING
                or record.get("scenario") not in native_discharged]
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
    for record in findings:
        if record.get("kind") != CAPABILITY_GAP_FINDING or record.get("surface") not in gaps:
            unavailable("report-incomplete", f"the report records: {record.get('finding')}")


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


def trusted_security_survey(trusted):
    """Pinned release survey for security-review coverage verification."""
    survey = trusted.get("release_survey")
    if not isinstance(survey, dict):
        unavailable("trusted-survey-missing",
                    "the owner supplied no independently verified release survey")
    if survey.get("head") != trusted.get("source_revision"):
        unavailable("trusted-survey-malformed", "the trusted survey does not end at the pinned revision")
    commits = survey.get("commits")
    if not isinstance(commits, list) or not all(is_sha(commit) for commit in commits):
        unavailable("trusted-survey-malformed", "the trusted survey has no valid commit range")
    latest_tag = survey.get("latest_tag")
    if latest_tag is not None and (not isinstance(latest_tag, str) or not latest_tag.strip()):
        unavailable("trusted-survey-malformed", "the trusted survey has an invalid latest tag")
    tag_rev = survey.get("latest_tag_revision")
    if tag_rev is not None and (latest_tag is None or not is_sha(tag_rev)):
        unavailable("trusted-survey-malformed", "the trusted survey has an invalid latest tag revision")
    return survey


def trusted_security_baseline(trusted):
    """Optional owner-verified prior accepted security baseline."""
    baseline = trusted.get("security_baseline")
    if baseline is None:
        return None
    if not isinstance(baseline, dict):
        unavailable("trusted-baseline-malformed", "the trusted security baseline is not an object")
    if not is_sha(baseline.get("revision")) or type(baseline.get("related")) is not bool:
        unavailable("trusted-baseline-malformed", "the trusted security baseline has invalid revision or ancestry")
    commits = baseline.get("commits")
    if not isinstance(commits, list) or not all(is_sha(commit) for commit in commits):
        unavailable("trusted-baseline-malformed", "the trusted security baseline has an invalid commit range")
    task_id = baseline.get("task_id")
    if task_id is not None and not is_task_id(task_id):
        unavailable("trusted-baseline-malformed", "the trusted security baseline has an invalid task_id")
    return baseline


def check_security_refs(request, refs, where, gaps):
    """Verify evidence refs exist in the manifest without echoing untrusted text."""
    listed = request["evidence"]["artifacts"]
    if not isinstance(refs, list) or not refs:
        gaps.append({"code": "evidence-missing", "detail": f"{where} cites no evidence"})
        return False
    for ref in refs:
        if not isinstance(ref, str) or ref not in listed:
            gaps.append({"code": "evidence-missing",
                         "detail": f"{where} cites an artifact not listed in the manifest"})
            return False
    return True


def prior_segment_artifact_matches(request, refs, seg_base, seg_head, seg_commits):
    """Verify at least one listed artifact independently proves a prior segment's range."""
    listed = request["evidence"]["artifacts"]
    for ref in refs:
        entry = listed.get(ref) if isinstance(ref, str) else None
        body = entry.get("json") if isinstance(entry, dict) else None
        if not isinstance(body, dict):
            continue
        if isinstance(body.get("security"), dict) and body.get("examination_complete") is False:
            continue
        proof = body.get("security") if isinstance(body.get("security"), dict) else body
        if extract_commit_sha(proof.get("base")) != seg_base:
            continue
        if extract_commit_sha(proof.get("head")) != seg_head:
            continue
        decision = proof.get("decision") if "decision" in proof else proof.get("outcome")
        if decision not in SEGMENT_CERTIFYING_DECISIONS:
            continue
        seg_gaps = proof.get("unresolved_gaps", [])
        if not isinstance(seg_gaps, list) or seg_gaps:
            continue
        if "commit_coverage" in proof:
            entries = proof["commit_coverage"]
            if not isinstance(entries, list) or [
                item.get("commit") if isinstance(item, dict) else None for item in entries
            ] != seg_commits:
                continue
        elif "commits" not in proof or proof["commits"] != seg_commits:
            continue
        return True
    return False


def judge_security_segments(request, coverage, expected_base, required_commits, referenced, gaps):
    """Validate continuous segment chain, commit completeness and fresh/prior proof."""
    trusted = request["trusted"]
    pinned, bound = trusted["source_revision"], trusted["task_id"]
    segments = coverage.get("segments")
    if not isinstance(segments, list):
        gaps.append({"code": "coverage-malformed", "detail": "continuous coverage requires a segments list"})
        return
    if required_commits == []:
        if expected_base != pinned:
            if not segments:
                gaps.append({"code": "fresh-review-required",
                             "detail": f"candidate advanced from {expected_base} to {pinned}; "
                                       f"a fresh review segment through {pinned} is required"})
                return
        else:
            if coverage.get("commits") not in (None, []):
                gaps.append({"code": "coverage-incomplete",
                             "detail": "coverage commits do not match the empty range since baseline"})
            if not segments:
                return
    if required_commits and not segments:
        gaps.append({"code": "coverage-incomplete",
                     "detail": f"no coverage segments cover the {len(required_commits)} commit(s) "
                               f"since baseline {expected_base}"})
        return

    covered_commits = []
    prev_head = expected_base
    for idx, seg in enumerate(segments):
        label = f"coverage segment {idx + 1}"
        if not isinstance(seg, dict):
            gaps.append({"code": "coverage-malformed", "detail": f"{label} is not an object"})
            continue
        seg_base, seg_head = seg.get("base"), seg.get("head")
        if not is_sha(seg_base) or not is_sha(seg_head):
            gaps.append({"code": "coverage-malformed",
                         "detail": f"{label} must record 40-character base and head SHAs"})
            continue
        if idx == 0 and seg_base != expected_base:
            gaps.append({"code": "coverage-incomplete",
                         "detail": f"{label} starts at {seg_base}, not baseline {expected_base}"})
        elif idx > 0 and seg_base != prev_head:
            gaps.append({"code": "coverage-incomplete",
                         "detail": f"coverage chain breaks between {prev_head} and {seg_base}"})
        prev_head = seg_head

        seg_commits = seg.get("commits")
        if not isinstance(seg_commits, list) or not all(is_sha(c) for c in seg_commits):
            gaps.append({"code": "coverage-malformed",
                         "detail": f"{label} ({seg_base[:12]}..{seg_head[:12]}) has an invalid commits list"})
            seg_commits = []
        elif (required_commits or seg_base != seg_head) and not seg_commits:
            gaps.append({"code": "coverage-incomplete",
                         "detail": f"{label} ({seg_base[:12]}..{seg_head[:12]}) covers no commits"})
        covered_commits.extend(seg_commits)

        if seg.get("kind") not in SEGMENT_KINDS:
            gaps.append({"code": "coverage-malformed",
                         "detail": f"{label} ({seg_base[:12]}..{seg_head[:12]}) has an unknown kind"})
        decision = seg.get("decision")
        if decision in SEGMENT_NON_CERTIFYING_DECISIONS:
            gaps.append({"code": "coverage-incomplete",
                         "detail": f"{label} ({seg_base[:12]}..{seg_head[:12]}) has non-certifying "
                                   f"decision `{decision}`"})
        elif decision not in SEGMENT_CERTIFYING_DECISIONS:
            gaps.append({"code": "coverage-malformed",
                         "detail": f"{label} ({seg_base[:12]}..{seg_head[:12]}) has an unknown decision"})
        seg_gaps = seg.get("unresolved_gaps", [])
        if not isinstance(seg_gaps, list):
            gaps.append({"code": "coverage-malformed",
                         "detail": f"{label} ({seg_base[:12]}..{seg_head[:12]}) unresolved_gaps is not a list"})
        elif seg_gaps:
            gaps.append({"code": "coverage-gap",
                         "detail": f"{label} ({seg_base[:12]}..{seg_head[:12]}) has "
                                   f"{len(seg_gaps)} unresolved gap(s)"})
        seg_boundaries = seg.get("affected_boundaries")
        if not isinstance(seg_boundaries, list) or not all(
            isinstance(item, str) and item in SEGMENT_BOUNDARIES for item in seg_boundaries
        ):
            gaps.append({"code": "coverage-malformed",
                         "detail": f"{label} ({seg_base[:12]}..{seg_head[:12]}) has invalid affected_boundaries"})
        refs_ok = check_security_refs(
            request, seg.get("evidence"), f"{label} ({seg_base[:12]}..{seg_head[:12]})", gaps)
        seg_task_id = seg.get("review_task_id")
        if not is_task_id(seg_task_id):
            gaps.append({"code": "coverage-unverified",
                         "detail": f"{label} ({seg_base[:12]}..{seg_head[:12]}) names no valid review_task_id"})
        elif seg_task_id != bound:
            task = referenced.get(seg_task_id)
            if (task is None or task.get("status") != "done"
                    or "security-review" not in (task.get("tags") or [])):
                gaps.append({"code": "coverage-unverified",
                             "detail": f"{label} ({seg_base[:12]}..{seg_head[:12]}) cites task "
                                       f"{seg_task_id}, which is not a completed security-review task"})
            elif refs_ok and not prior_segment_artifact_matches(
                request, seg.get("evidence"), seg_base, seg_head, seg_commits
            ):
                gaps.append({"code": "coverage-unverified",
                             "detail": f"{label} ({seg_base[:12]}..{seg_head[:12]}) has no matching "
                                       f"prior coverage proof artifact for task {seg_task_id}"})

    if segments and is_sha(prev_head) and prev_head != pinned:
        gaps.append({"code": "evidence-stale",
                     "detail": f"coverage segments end at {prev_head}, not pinned candidate {pinned}"})

    if len(covered_commits) != len(set(covered_commits)):
        gaps.append({"code": "coverage-malformed", "detail": "coverage segments contain duplicate commits"})
    if required_commits is not None:
        covered_set = set(covered_commits)
        missing = [c for c in required_commits if c not in covered_set]
        extra = [c for c in covered_commits if c not in set(required_commits)]
        if missing:
            gaps.append({"code": "coverage-incomplete",
                         "detail": f"coverage omits {len(missing)} commit(s) through {pinned}: "
                                   f"{format_commit_sample(missing)}"})
        elif extra:
            gaps.append({"code": "coverage-incomplete",
                         "detail": f"coverage includes {len(extra)} commit(s) outside the pinned range"})
        elif covered_commits != required_commits:
            gaps.append({"code": "coverage-incomplete",
                         "detail": "coverage commits are not in chronological order matching the trusted survey"})
        if coverage.get("commits") is not None and coverage.get("commits") != required_commits:
            gaps.append({"code": "coverage-incomplete",
                         "detail": "coverage commits list does not match the trusted range"})


def judge_security_coverage(request, body, trusted_survey, trusted_baseline, referenced, gaps):
    """Verify continuous commit coverage from the last verified baseline through pinned HEAD."""
    trusted = request["trusted"]
    pinned, bound = trusted["source_revision"], trusted["task_id"]
    coverage = body.get("coverage")
    if coverage is None:
        gaps.append({"code": "coverage-missing", "detail": "the security review has no coverage record"})
        return
    if not isinstance(coverage, dict):
        gaps.append({"code": "coverage-malformed", "detail": "the security review coverage must be an object"})
        return
    mode = coverage.get("mode")
    if mode not in ("full", "continuous"):
        gaps.append({"code": "coverage-malformed", "detail": "coverage mode must be `full` or `continuous`"})
        return
    cov_head = coverage.get("head")
    if not is_sha(cov_head):
        gaps.append({"code": "coverage-malformed", "detail": "coverage head must be a 40-character commit SHA"})
    elif cov_head != pinned:
        gaps.append({"code": "evidence-stale",
                     "detail": f"coverage ends at {cov_head}, not pinned candidate {pinned}"})

    baseline = coverage.get("baseline")
    if not isinstance(baseline, dict):
        gaps.append({"code": "baseline-missing", "detail": "coverage has no baseline record"})
        return
    b_kind = baseline.get("kind")
    b_rev = baseline.get("revision")
    b_ref = baseline.get("ref")
    b_task = baseline.get("task_id")
    if b_kind not in BASELINE_KINDS:
        gaps.append({"code": "coverage-malformed", "detail": "coverage baseline has an unknown kind"})
        return
    if b_rev is not None and not is_sha(b_rev):
        gaps.append({"code": "coverage-malformed",
                     "detail": "coverage baseline revision must be a 40-character commit SHA or null"})
        return

    if mode == "continuous":
        if b_kind == "missing" or b_rev is None:
            gaps.append({"code": "baseline-missing",
                         "detail": "continuous coverage requires a verified baseline; "
                                   "run a full security review when the baseline is missing"})
            return
        if b_kind == "unrelated":
            gaps.append({"code": "baseline-unrelated",
                         "detail": "continuous coverage cannot use an unrelated baseline; "
                                   "run a full security review"})
            return
        if b_kind == "release_tag":
            if trusted_survey["latest_tag"] is None:
                gaps.append({"code": "baseline-missing",
                             "detail": "no reachable release tag baseline exists; run a full security review"})
                return
            if b_ref != trusted_survey["latest_tag"]:
                tag_name = (trusted_survey["latest_tag"]
                            if TAG_RE.fullmatch(trusted_survey["latest_tag"]) else "the pinned release tag")
                gaps.append({"code": "baseline-unrelated",
                             "detail": f"coverage baseline tag does not match {tag_name}"})
                return
            tag_rev = trusted_survey.get("latest_tag_revision")
            if tag_rev is not None and b_rev != tag_rev:
                gaps.append({"code": "baseline-unrelated",
                             "detail": f"coverage baseline revision {b_rev} does not match "
                                       f"release tag revision {tag_rev}"})
                return
            required_commits = list(trusted_survey["commits"])
            if b_rev in required_commits:
                gaps.append({"code": "baseline-unrelated",
                             "detail": f"coverage baseline revision {b_rev} lies inside the surveyed range"})
                return
        else:  # accepted_review
            if trusted_baseline is None:
                gaps.append({"code": "baseline-missing",
                             "detail": "no owner-verified prior accepted security baseline exists; "
                                       "use a release tag baseline or run a full security review"})
                return
            self_revalidation = (
                trusted_baseline.get("task_id") == bound and trusted_baseline.get("revision") == pinned
            )
            if self_revalidation:
                prior_task = referenced.get(b_task) if is_task_id(b_task) else None
                if (prior_task is None or prior_task.get("status") != "done"
                        or "security-review" not in (prior_task.get("tags") or [])):
                    gaps.append({"code": "baseline-unverified",
                                 "detail": "accepted_review baseline task is not a completed security-review task"})
                    return
                if trusted_survey.get("latest_tag_revision") is not None and b_rev == trusted_survey["latest_tag_revision"]:
                    required_commits = list(trusted_survey["commits"])
                elif b_rev in trusted_survey["commits"]:
                    idx = trusted_survey["commits"].index(b_rev)
                    required_commits = list(trusted_survey["commits"][idx + 1:])
                elif b_rev == pinned and not trusted_survey["commits"]:
                    required_commits = []
                else:
                    gaps.append({"code": "baseline-unrelated",
                                 "detail": f"accepted_review baseline {b_rev} is unrelated to the pinned survey"})
                    return
            else:
                if not trusted_baseline["related"]:
                    gaps.append({"code": "baseline-unrelated",
                                 "detail": f"prior accepted security baseline {trusted_baseline['revision']} "
                                           f"is unrelated to pinned candidate {pinned}; run a full security review"})
                    return
                if b_rev != trusted_baseline["revision"]:
                    gaps.append({"code": "baseline-unrelated",
                                 "detail": f"coverage baseline revision {b_rev} does not match "
                                           f"trusted security baseline {trusted_baseline['revision']}"})
                    return
                if trusted_baseline.get("task_id") is not None and b_task != trusted_baseline["task_id"]:
                    gaps.append({"code": "baseline-unverified",
                                 "detail": "coverage baseline task_id does not match the trusted security baseline"})
                    return
                if trusted_survey["latest_tag"] is not None:
                    survey_commits = trusted_survey["commits"]
                    baseline_commits = set(trusted_baseline["commits"])
                    if (b_rev != trusted_survey.get("latest_tag_revision")
                            and b_rev not in survey_commits
                            and not set(survey_commits).issubset(baseline_commits)):
                        gaps.append({"code": "baseline-unrelated",
                                     "detail": f"accepted_review baseline {b_rev} is unrelated to the release tag range"})
                        return
                required_commits = list(trusted_baseline["commits"])
        judge_security_segments(request, coverage, b_rev, required_commits, referenced, gaps)
        return

    # mode == "full"
    if b_kind == "missing" and b_rev is not None:
        gaps.append({"code": "coverage-malformed",
                     "detail": "missing baseline must record revision as null"})
    elif b_kind == "release_tag":
        if trusted_survey["latest_tag"] is None or b_ref != trusted_survey["latest_tag"]:
            gaps.append({"code": "baseline-unrelated",
                         "detail": "full review baseline tag does not match the pinned release survey"})
        elif trusted_survey.get("latest_tag_revision") is not None and b_rev != trusted_survey["latest_tag_revision"]:
            gaps.append({"code": "baseline-unrelated",
                         "detail": f"full review baseline revision {b_rev} does not match "
                                   f"release tag revision {trusted_survey['latest_tag_revision']}"})
    elif b_kind == "accepted_review":
        self_revalidation = (
            trusted_baseline is not None
            and trusted_baseline.get("task_id") == bound
            and trusted_baseline.get("revision") == pinned
        )
        if trusted_baseline is None or (
            not self_revalidation and (not trusted_baseline["related"] or b_rev != trusted_baseline["revision"])
        ):
            gaps.append({"code": "baseline-unrelated",
                         "detail": "full review accepted_review baseline does not match a related trusted baseline"})
    survey_commits = trusted_survey["commits"]
    if survey_commits:
        cov_commits = coverage.get("commits")
        if not isinstance(cov_commits, list) or not all(is_sha(c) for c in cov_commits):
            gaps.append({"code": "coverage-incomplete",
                         "detail": f"full review must list all {len(survey_commits)} surveyed commit(s) "
                                   f"through {pinned}"})
        else:
            missing = [c for c in survey_commits if c not in set(cov_commits)]
            if missing:
                gaps.append({"code": "coverage-incomplete",
                             "detail": f"full review omits {len(missing)} commit(s) through {pinned}: "
                                       f"{format_commit_sample(missing)}"})
            elif cov_commits != survey_commits:
                gaps.append({"code": "coverage-incomplete",
                             "detail": "full review commits do not match the trusted survey range"})
    segments = coverage.get("segments")
    if segments is not None:
        if not isinstance(segments, list):
            gaps.append({"code": "coverage-malformed", "detail": "coverage segments must be a list"})
        else:
            for idx, seg in enumerate(segments):
                if not isinstance(seg, dict):
                    gaps.append({"code": "coverage-malformed", "detail": f"coverage segment {idx + 1} is not an object"})
                    continue
                decision = seg.get("decision")
                if decision in SEGMENT_NON_CERTIFYING_DECISIONS:
                    gaps.append({"code": "coverage-incomplete",
                                 "detail": f"coverage segment {idx + 1} has non-certifying decision `{decision}`"})
                elif decision not in SEGMENT_CERTIFYING_DECISIONS:
                    gaps.append({"code": "coverage-malformed",
                                 "detail": f"coverage segment {idx + 1} has an unknown decision"})
                seg_gaps = seg.get("unresolved_gaps", [])
                if not isinstance(seg_gaps, list) or seg_gaps:
                    gaps.append({"code": "coverage-gap",
                                 "detail": f"coverage segment {idx + 1} has unresolved gaps"})
                check_security_refs(request, seg.get("evidence"), f"coverage segment {idx + 1}", gaps)


def judge_security_boundaries(request, body, cited_findings, gaps):
    """Verify all five calibrated trust boundaries have evidence or explicit non-applicability."""
    boundaries = body.get("boundaries")
    if boundaries is None:
        gaps.append({"code": "boundaries-missing", "detail": "the security review has no trust-boundary evaluations"})
        return
    if not isinstance(boundaries, list):
        gaps.append({"code": "evidence-malformed", "detail": "the security review boundaries must be a list"})
        return
    by_id = {item.get("id"): item for item in boundaries if isinstance(item, dict)}
    for name in SECURITY_BOUNDARIES:
        entry = by_id.get(name)
        if entry is None:
            gaps.append({"code": "boundary-missing", "detail": f"trust boundary `{name}` is not covered"})
            continue
        applicable = entry.get("applicable")
        status = entry.get("status")
        if type(applicable) is not bool or status not in BOUNDARY_STATUSES:
            gaps.append({"code": "boundary-malformed",
                         "detail": f"trust boundary `{name}` has invalid applicable or status fields"})
            continue
        if not applicable:
            if status != "not_applicable":
                gaps.append({"code": "boundary-malformed",
                             "detail": f"non-applicable trust boundary `{name}` must have status `not_applicable`"})
            check_security_refs(request, entry.get("evidence"), f"trust boundary `{name}`", gaps)
            continue
        if status == "not_applicable":
            gaps.append({"code": "boundary-malformed",
                         "detail": f"applicable trust boundary `{name}` cannot have status `not_applicable`"})
        elif status == "gap":
            gaps.append({"code": "boundary-gap",
                         "detail": f"trust boundary `{name}` has an unresolved coverage gap"})
        elif status == "verified":
            if entry.get("gap"):
                gaps.append({"code": "boundary-gap",
                             "detail": f"trust boundary `{name}` records an unresolved coverage gap"})
            check_security_refs(request, entry.get("evidence"), f"trust boundary `{name}`", gaps)
        elif status == "finding":
            check_security_refs(request, entry.get("evidence"), f"trust boundary `{name}`", gaps)
            linked = entry.get("finding_task_ids")
            if not isinstance(linked, list) or not linked or not all(is_task_id(tid) for tid in linked):
                gaps.append({"code": "boundary-malformed",
                             "detail": f"trust boundary `{name}` with status `finding` must list finding_task_ids"})
            elif not set(linked).issubset(cited_findings):
                gaps.append({"code": "finding-omitted",
                             "detail": f"trust boundary `{name}` cites finding tasks omitted from findings"})


def judge_security_prior_misses(body, gaps):
    """Verify every recorded prior confirmed miss has a checklist update and surviving guard."""
    prior_misses = body.get("prior_misses", [])
    if not isinstance(prior_misses, list):
        gaps.append({"code": "evidence-malformed", "detail": "the security review prior_misses must be a list"})
        return
    for idx, entry in enumerate(prior_misses):
        if not isinstance(entry, dict):
            gaps.append({"code": "evidence-malformed", "detail": f"prior_misses entry {idx + 1} is not an object"})
            continue
        miss_ref = entry.get("miss_ref")
        if not is_task_id(miss_ref):
            gaps.append({"code": "evidence-malformed",
                         "detail": f"prior_misses entry {idx + 1} must carry an opaque task ID in miss_ref"})
            continue
        if entry.get("checklist_updated") is not True:
            gaps.append({"code": "prior-miss-unverified",
                         "detail": f"prior confirmed miss `{miss_ref}` has no verified checklist update"})
        checklist_ev = entry.get("checklist_evidence")
        if not ((isinstance(checklist_ev, str) and checklist_ev.strip())
                or (isinstance(checklist_ev, list) and checklist_ev)):
            gaps.append({"code": "prior-miss-unverified",
                         "detail": f"prior confirmed miss `{miss_ref}` has no checklist evidence"})
        guard_status = entry.get("guard_status")
        if guard_status not in PRIOR_MISS_GUARD_STATUSES:
            gaps.append({"code": "evidence-malformed",
                         "detail": f"prior confirmed miss `{miss_ref}` has an unknown guard_status"})
        elif guard_status != "verified":
            gaps.append({"code": "prior-miss-unverified",
                         "detail": f"prior confirmed miss `{miss_ref}` regression guard is `{guard_status}`"})
        guard_ev = entry.get("guard_evidence")
        if not ((isinstance(guard_ev, str) and guard_ev.strip())
                or (isinstance(guard_ev, list) and guard_ev)):
            gaps.append({"code": "prior-miss-unverified",
                         "detail": f"prior confirmed miss `{miss_ref}` has no regression guard evidence"})


def judge_security(request):
    trusted = request["trusted"]
    pinned = trusted["source_revision"]
    bound = trusted["task_id"]
    body = artifact_json(request, SECURITY_EVIDENCE)
    trusted_survey = trusted_security_survey(trusted)
    trusted_baseline = trusted_security_baseline(trusted)

    gaps = []
    actual_rev = body.get("source_revision")
    if not is_sha(actual_rev):
        gaps.append({"code": "evidence-malformed",
                     "detail": "the security review does not record a valid 40-character source_revision"})
    elif actual_rev != pinned:
        gaps.append({"code": "evidence-stale",
                     "detail": f"the security review covers revision {actual_rev}, not {pinned}"})

    spawned = {task["id"]: task for task in request["tasks"].get("spawned", []) if isinstance(task, dict)}
    referenced = {task["id"]: task for task in request["tasks"].get("referenced", []) if isinstance(task, dict)}

    judge_security_coverage(request, body, trusted_survey, trusted_baseline, referenced, gaps)

    scope = body.get("scope")
    if not isinstance(scope, list):
        gaps.append({"code": "evidence-malformed", "detail": "the security review has no scope"})
    else:
        reviewed = {area.get("area"): area for area in scope if isinstance(area, dict)}
        for name in SECURITY_AREAS:
            area = reviewed.get(name)
            if area is None:
                gaps.append({"code": "scope-incomplete", "detail": f"review area `{name}` is not covered"})
                continue
            if not (isinstance(area.get("summary"), str) and area["summary"].strip()):
                gaps.append({"code": "scope-incomplete", "detail": f"review area `{name}` has no summary"})
            check_security_refs(request, area.get("evidence"), f"review area `{name}`", gaps)

    findings = body.get("findings")
    cited = set()
    unresolved = []
    if not isinstance(findings, list):
        gaps.append({"code": "evidence-malformed", "detail": "the security review has no findings list"})
    else:
        for idx, finding in enumerate(findings):
            if not isinstance(finding, dict) or not is_task_id(finding.get("task_id")):
                gaps.append({"code": "finding-malformed",
                             "detail": f"finding {idx + 1} names no valid opaque task_id"})
                continue
            disposition = finding.get("disposition", "new")
            if disposition not in ("new", "duplicate"):
                gaps.append({"code": "finding-malformed",
                             "detail": f"finding task {finding['task_id']} has an unknown disposition"})
                continue
            task_id = finding["task_id"]
            cited.add(task_id)
            task = referenced.get(task_id) if disposition == "duplicate" else (
                spawned.get(task_id) or referenced.get(task_id)
            )
            if task is None or task.get("status") == "missing":
                gaps.append({"code": "finding-unresolved",
                             "detail": f"finding task {task_id} does not exist"})
                continue
            edge = any(
                relation.get("type") == "spawned_from" and relation.get("target") == bound
                for relation in task.get("relations", [])
            )
            if disposition == "duplicate":
                # Duplicates are read back through task_refs, retaining their
                # original provenance. A current-review spawn cannot opt out of
                # the new-finding contract by calling itself a duplicate.
                if task_id in spawned or edge:
                    gaps.append({"code": "finding-not-duplicate",
                                 "detail": f"finding task {task_id} belongs to this review"})
                    continue
            elif not edge:
                gaps.append({"code": "finding-unlinked",
                             "detail": f"finding task {task_id} is not spawned from this review"})
                continue
            severity = str(finding.get("severity", "")).lower()
            if (severity in BLOCKING_PRIORITIES or task.get("priority") in BLOCKING_PRIORITIES) and (
                task.get("status") not in RESOLVED_STATUSES
            ):
                unresolved.append(task_id)
        # Trusted spawned work the review omitted is a gap in the evidence itself.
        raw_omitted = set(spawned) - cited
        if raw_omitted:
            safe_omitted = sorted(tid for tid in raw_omitted if is_task_id(tid))
            detail = (
                f"spawned tasks are not reported as findings: {safe_omitted}"
                if len(safe_omitted) == len(raw_omitted)
                else f"{len(raw_omitted)} spawned task(s) are not reported as findings"
            )
            gaps.append({"code": "finding-omitted", "detail": detail})

    outcome = body.get("outcome")
    if outcome in SECURITY_NON_CLEARING_OUTCOMES:
        gaps.append({"code": "outcome-incomplete",
                     "detail": f"the security review outcome `{outcome}` cannot clear release readiness"})
    elif outcome not in SECURITY_CLEARING_OUTCOMES:
        gaps.append({"code": "evidence-malformed",
                     "detail": "the security review outcome must be `clean` or `findings_filed`"})
    elif outcome == "clean" and (cited or spawned):
        gaps.append({"code": "outcome-inconsistent",
                     "detail": "a security review reporting or spawning findings cannot claim outcome `clean`"})
    elif outcome == "findings_filed" and not cited and not spawned:
        gaps.append({"code": "outcome-inconsistent",
                     "detail": "a security review with zero findings must record outcome `clean`"})

    judge_security_boundaries(request, body, cited, gaps)
    judge_security_prior_misses(body, gaps)

    if gaps:
        raise Verdict("unavailable", gaps[0]["code"], gaps[0]["detail"], reasons=gaps)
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

    # Only the pinned version's tasks are eligible: an open task left over for
    # another version must not displace them, however low its ID.
    title = f"Prepare v{version} release"
    canonical = sorted(
        (task for task in request["tasks"]["tagged"]
         if task.get("title") == title and task.get("status") in OPEN_STATUSES),
        key=task_id_order,
    )
    if not canonical:
        unavailable("handoff-missing", f"no open canonical `{title}` task exists")
    chosen = canonical[0]
    if body.get("canonical_task_id") != chosen["id"]:
        unavailable("handoff-mismatch",
                    f"the handoff names {body.get('canonical_task_id')!r}, not the canonical {chosen['id']}")
    if not PREP_TAGS.issubset(chosen.get("tags", [])):
        unavailable("handoff-mismatch", "the canonical task lacks its required tags")
    missing = sorted(PREP_CONTEXT - set(chosen.get("context_files", [])))
    if missing:
        unavailable("handoff-mismatch", f"the canonical task lacks release selectors: {missing}")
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
        status, reasons = verdict.status, verdict.reasons
    except (KeyError, TypeError, AttributeError, ValueError) as error:
        status = "unavailable"
        detail = (
            "the security review evidence has an unexpected shape"
            if request.get("form") == "security-review"
            else f"the evidence has an unexpected shape: {error!r}"
        )
        reasons = [{"code": "evidence-malformed", "detail": detail}]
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
