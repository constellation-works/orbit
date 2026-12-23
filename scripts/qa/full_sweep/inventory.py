"""Inventory and Cargo selection validation, CLI help discovery and candidate identity."""

from __future__ import annotations

import hashlib
import json
import os
import platform
import re
import shutil
import stat
import subprocess
import sys
import tempfile
from contextlib import contextmanager
from pathlib import Path

from .process import _LOCAL_COMMAND_CLEANUP, observe_local_command, run
from .evidence import finalize_result, is_cargo_test, is_node_test, parse_json, validate_cargo_test_evidence
from .capabilities import isolated_environment


def source_contracts(repo: Path):
    command_source = (repo / "crates/orbit-cli/src/command/mod.rs").read_text()
    body = command_source.split("pub enum Commands {", 1)[1].split("}\n\n#[cfg(test)]", 1)[0]
    cli = set()
    pending_name = None
    for line in body.splitlines():
        named = re.search(r'name = "([^"]+)"', line)
        if named:
            pending_name = named.group(1)
            continue
        variant = re.match(r"\s*([A-Z][A-Za-z0-9]*)\s*\(", line)
        if variant:
            name = pending_name or re.sub(r"(?<!^)(?=[A-Z])", "-", variant.group(1)).lower()
            cli.add(name)
            pending_name = None

    jobs = {path.stem for path in (repo / "crates/orbit-core/assets/jobs").glob("*.yaml")}
    activities = {
        path.stem for path in (repo / "crates/orbit-core/assets/activities").glob("*.yaml")
    }
    mcp_snapshot = json.loads((repo / "crates/orbit-cli/tests/snapshots/mcp_tools_list.json").read_text())
    mcp = {entry["name"] for entry in mcp_snapshot}
    api_source = (repo / "crates/orbit-web/src/api/route.rs").read_text()
    api = set(re.findall(r'\.route\(\s*"([^"]+)"', api_source))
    web_source = (repo / "crates/orbit-web/src/serve.rs").read_text()
    web_source += (repo / "crates/orbit-web/src/assets.rs").read_text()
    dashboard = set(re.findall(r'\.route\(\s*"([^"]+)"', web_source))
    # Embedded dashboard files are routed from the `DASHBOARD_FILES` table; a
    # body is an embedded file or a joined constant such as `DASHBOARD_CSS`.
    dashboard |= set(re.findall(
        r'\(\s*"(/[^"]*)",\s*\w+,\s*(?:include_bytes!|[A-Z][A-Z0-9_]*\.as_bytes\(\))', web_source))
    return {"cli": cli, "job": jobs, "activity": activities,
            "mcp": mcp, "api": api, "dashboard": dashboard}


def validate_inventory(repo: Path, inventory: dict):
    actual = source_contracts(repo)
    expected_cli = set(inventory["surface_contracts"]["cli_top_level"])
    expected_jobs = set(inventory["surface_contracts"]["job_assets"])
    errors = []
    ids = [item["id"] for item in inventory["scenarios"]]
    if len(ids) != len(set(ids)):
        errors.append("scenario IDs must be unique")
    if not any(item.get("required") for item in inventory["scenarios"]):
        errors.append("inventory has no required scenarios")
    if actual["cli"] != expected_cli:
        errors.append(f"CLI drift added={sorted(actual['cli']-expected_cli)} removed={sorted(expected_cli-actual['cli'])}")
    if actual["job"] != expected_jobs:
        errors.append(f"job drift added={sorted(actual['job']-expected_jobs)} removed={sorted(expected_jobs-actual['job'])}")
    for kind, expected_hash in inventory["surface_contracts"]["sha256"].items():
        observed_hash = hashlib.sha256(("\n".join(sorted(actual[kind])) + "\n").encode()).hexdigest()
        if observed_hash != expected_hash:
            errors.append(f"{kind} surface drift: update its reviewed mapping and digest")

    scenario_ids = {item["id"] for item in inventory["scenarios"]}
    claims = {}
    for family in inventory["feature_families"]:
        missing = set(family["scenarios"]) - scenario_ids
        if missing:
            errors.append(f"family {family['id']} names missing scenarios {sorted(missing)}")
    gaps = inventory.get("required_capability_gaps", {})
    for scenario in inventory["scenarios"]:
        if not scenario.get("assertions"):
            errors.append(f"scenario {scenario['id']} has no concrete assertions")
        if scenario.get("kind") == "coverage-gap":
            reason = scenario.get("coverage_gap")
            if not isinstance(reason, str) or not reason.strip():
                errors.append(f"scenario {scenario['id']} has an unexplained coverage gap")
            if "command" in scenario or "required_tests" in scenario:
                errors.append(f"scenario {scenario['id']} claims executable coverage for a gap")
        elif "coverage_gap" in scenario:
            errors.append(f"scenario {scenario['id']} must declare kind coverage-gap")
        if is_cargo_test(scenario.get("command", [])) and "required_tests" not in scenario:
            errors.append(f"scenario {scenario['id']} has no required behavioral cases")
        if "required_tests" in scenario:
            tests = scenario["required_tests"]
            if (not isinstance(tests, list) or not tests
                    or any(not isinstance(name, str) or not name.strip() for name in tests)
                    or len(tests) != len(set(tests))):
                errors.append(f"scenario {scenario['id']} has invalid required behavioral cases")
        if "required_rows" in scenario:
            rows = scenario["required_rows"]
            if (not isinstance(rows, list) or not rows
                    or any(not isinstance(row, str) or not row.strip() for row in rows)
                    or len(rows) != len(set(rows))):
                errors.append(f"scenario {scenario['id']} has invalid required behavioral rows")
        if is_node_test(scenario.get("command", [])) and "required_cases" not in scenario:
            errors.append(f"scenario {scenario['id']} has no required browser cases")
        if "required_cases" in scenario:
            cases = scenario["required_cases"]
            if (not isinstance(cases, list) or not cases
                    or any(not isinstance(name, str) or not name.strip() for name in cases)
                    or len(cases) != len(set(cases))):
                errors.append(f"scenario {scenario['id']} has invalid required browser cases")
        for case, reason in scenario.get("coverage_gaps", {}).items():
            if not case or not isinstance(reason, str) or not reason.strip():
                errors.append(f"scenario {scenario['id']} has an unexplained boundary coverage gap")
        errors.extend(validate_retired_cases(scenario))
        for surface in scenario.get("surfaces", []):
            claims.setdefault(surface, []).append(scenario["id"])
    for surface, reason in gaps.items():
        if not isinstance(reason, str) or not reason.strip():
            errors.append(f"capability gap {surface} has no explanation")
    for kind, entries in actual.items():
        for entry in entries:
            surface = f"{kind}:{entry}"
            if surface not in claims and surface not in gaps:
                errors.append(f"unmapped surface {surface}")
            if surface in claims and surface in gaps:
                errors.append(f"surface {surface} is both claimed and a capability gap")
    known = {f"{kind}:{entry}" for kind, entries in actual.items() for entry in entries}
    for surface in set(claims) | set(gaps):
        if surface not in known:
            errors.append(f"coverage names absent surface {surface}")
    required_behaviors = {"normal", "failure"}
    for scenario in inventory["scenarios"]:
        if not required_behaviors.issubset(set(scenario["behavior"])):
            errors.append(f"scenario {scenario['id']} lacks normal/failure coverage")
    return errors, {kind: sorted(entries) for kind, entries in actual.items()}


_RETIRED_CASE_KEYS = {
    "retired", "guarantee", "disposition", "reason",
    "required_tests", "required_rows", "command", "command_tests", "command_rows",
}
_RETIRED_DISPOSITIONS = {"verified-equivalent", "standards-excluded"}


def _nonempty_unique_strings(value):
    return (isinstance(value, list) and bool(value)
            and all(isinstance(item, str) and item.strip() for item in value)
            and len(value) == len(set(value)))


def validate_retired_cases(scenario):
    """A disposition replaces a gap only when the sweep can execute its proof.

    Unresolved ``coverage_gaps`` stay fail-closed elsewhere. A retired identity
    cannot also be a gap, and a command must not select the retired test itself.
    ``standards-excluded`` is an AGENTS.md prohibition, not a missing proof:
    it still names the surviving executable cases.
    """
    errors = []
    identifier = scenario.get("id", "<unknown>")
    cases = scenario.get("retired_cases", [])
    if not cases:
        return errors
    if scenario.get("kind") == "coverage-gap":
        errors.append(f"scenario {identifier} cannot both be a coverage gap and record retired cases")
    if not isinstance(cases, list):
        return errors + [f"scenario {identifier} retired_cases must be a list"]
    gaps = scenario.get("coverage_gaps", {})
    if not isinstance(gaps, dict):
        gaps = {}
    scenario_tests = set(scenario.get("required_tests", []))
    scenario_rows = set(scenario.get("required_rows", []))
    seen = set()
    for case in cases:
        if not isinstance(case, dict):
            errors.append(f"scenario {identifier} has a malformed retired case")
            continue
        unknown = sorted(set(case) - _RETIRED_CASE_KEYS)
        if unknown:
            errors.append(f"scenario {identifier} retired case has unknown keys {unknown}")
        retired = case.get("retired")
        if not isinstance(retired, str) or not retired.strip() or retired in seen:
            errors.append(f"scenario {identifier} has an invalid or duplicate retired case identity")
            continue
        seen.add(retired)
        if retired in gaps:
            errors.append(
                f"scenario {identifier} retired case {retired} is also an unresolved coverage gap")
        guarantee = case.get("guarantee")
        if not isinstance(guarantee, str) or not guarantee.strip():
            errors.append(f"scenario {identifier} retired case {retired} has no observable guarantee")
        disposition = case.get("disposition")
        if disposition not in _RETIRED_DISPOSITIONS:
            errors.append(f"scenario {identifier} retired case {retired} has an invalid disposition")
        reason = case.get("reason")
        if not isinstance(reason, str) or not reason.strip():
            errors.append(f"scenario {identifier} retired case {retired} has no disposition reason")
        elif disposition == "standards-excluded" and "AGENTS.md" not in reason:
            errors.append(
                f"scenario {identifier} retired case {retired} standards exclusion must cite AGENTS.md")
        for key in ("required_tests", "required_rows", "command_tests", "command_rows"):
            if key in case and not _nonempty_unique_strings(case[key]):
                errors.append(f"scenario {identifier} retired case {retired} has invalid {key}")
        for key, universe in (("required_tests", scenario_tests), ("required_rows", scenario_rows)):
            named = case.get(key, [])
            if isinstance(named, list) and any(name not in universe for name in named if isinstance(name, str)):
                errors.append(
                    f"scenario {identifier} retired case {retired} {key} are not selected by the scenario")
        command = case.get("command")
        if ("command_tests" in case or "command_rows" in case) and command is None:
            errors.append(
                f"scenario {identifier} retired case {retired} command_tests or command_rows require an executable command")
        if command is not None:
            if (not isinstance(command, list) or not is_cargo_test(command)
                    or ("--test" not in command and "--lib" not in command)):
                errors.append(
                    f"scenario {identifier} retired case {retired} command must be cargo test with --test or --lib")
            elif any(isinstance(part, str) and retired in part for part in command):
                errors.append(
                    f"scenario {identifier} retired case {retired} command reselects the retired identity")
            if "command_tests" not in case and "command_rows" not in case:
                errors.append(
                    f"scenario {identifier} retired case {retired} command names no executable selection")
        for key in ("required_tests", "command_tests"):
            named = case.get(key, [])
            if isinstance(named, list) and retired in named:
                errors.append(
                    f"scenario {identifier} retired case {retired} reselects the retired identity as {key}")
        selections = []
        for key in ("required_tests", "required_rows", "command_tests", "command_rows"):
            named = case.get(key, [])
            if isinstance(named, list):
                selections.extend(name for name in named if isinstance(name, str) and name.strip())
        if not selections:
            errors.append(
                f"scenario {identifier} retired case {retired} names no surviving executable selection")
    return errors


def validate_cargo_target(command, packages):
    """Check the inventory's explicit package/target against Cargo metadata."""
    try:
        package = command[command.index("-p") + 1]
        targets = packages[package]
        if "--test" in command:
            target = command[command.index("--test") + 1]
            if not any(item["name"] == target and "test" in item["kind"] for item in targets):
                raise ValueError(f"no test target {target!r} in {package}")
        elif "--lib" in command:
            if not any("lib" in item["kind"] and item.get("test", True) for item in targets):
                raise ValueError(f"no testable library in {package}")
        else:
            raise ValueError("Cargo scenario must select an explicit --test target or --lib")
    except (IndexError, KeyError) as error:
        raise ValueError("Cargo scenario must select an existing package with -p") from error


@contextmanager
def discovery_scratch(prefix):
    """Keep a discovery cwd if any child could still be using it."""
    tmp = tempfile.mkdtemp(prefix=prefix)
    start = len(_LOCAL_COMMAND_CLEANUP)
    try:
        yield tmp
    finally:
        if any(item.get("cleanup_verified") is not True for item in _LOCAL_COMMAND_CLEANUP[start:]):
            print(f"discovery scratch retained: {tmp}", file=sys.stderr)
        else:
            shutil.rmtree(tmp)


def unverified_only_by_observation(evidence):
    """Whether unreadable process state is all that keeps cleanup unverified."""
    workers = evidence.get("detached_workers")
    return (evidence.get("observation_complete") is False and evidence.get("open_descendants") == 0
            and isinstance(workers, list) and all(worker.get("exited") is True for worker in workers))


def require_discovery_evidence(evidence, description, *, observation_refused=False):
    verified = (evidence.get("cleanup_verified") is True
                or (observation_refused and unverified_only_by_observation(evidence)))
    if evidence.get("exit_code") != 0:
        raise ValueError(f"{description} exited {evidence.get('exit_code')!r}: {evidence.get('stderr', '')}")
    if not verified:
        raise ValueError(f"{description} cleanup was not verified: {evidence.get('stderr', '')}")
    if evidence.get("output_truncated"):
        raise ValueError(f"{description} output was truncated: {evidence.get('stderr', '')}")
    if not evidence.get("stdout", "").strip():
        raise ValueError(f"{description} returned empty output: {evidence.get('stderr', '')}")


def cargo_inventory_errors(repo, inventory, *, list_cases=False, offline=False, observation_refused=False):
    """Check each Cargo selection against metadata and, on request, its listing.

    `observation_refused` lets the read-only metadata query be judged on its
    output. Its cleanup stays unverified and its scratch is kept; listings,
    which run build tools, get no such allowance."""
    scenarios = [item for item in inventory["scenarios"] if is_cargo_test(item.get("command", []))]
    errors = []
    with discovery_scratch(prefix="orbit-qa-cargo-inventory-") as tmp:
        env = isolated_environment(Path(tmp))
        metadata = observe_local_command(run(
            ["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked",
             *(["--offline"] if offline else [])],
            cwd=repo, env=env))
        try:
            require_discovery_evidence(metadata, "Cargo inventory metadata",
                                       observation_refused=observation_refused)
            packages = {item["name"]: item["targets"]
                        for item in parse_json(metadata, "Cargo inventory metadata")["packages"]}
        except (ValueError, KeyError) as error:
            return [str(error)]
        for scenario in scenarios:
            try:
                commands = [(scenario["command"], scenario.get("required_tests", []), None)]
                for case in scenario.get("retired_cases") or []:
                    if isinstance(case, dict) and case.get("command") is not None:
                        commands.append((case["command"], case.get("command_tests", []), case.get("retired")))
                for command, required_tests, retired in commands:
                    validate_cargo_target(command, packages)
                if list_cases and scenario.get("capability") == "linux" and platform.system() != "Linux":
                    print(json.dumps({"scenario": scenario["id"], "selection_status": "NOT_RUN",
                                      "missing_capability": "Linux-compiled behavioral cases",
                                      "behavioral_coverage": False}))
                    continue
                if not list_cases:
                    continue
                for command, required_tests, retired in commands:
                    listed = list(command)
                    if "--" not in listed:
                        listed.append("--")
                    listed.append("--list")
                    evidence = observe_local_command(run(listed, cwd=repo, env=env, timeout=1800))
                    selected = validate_cargo_case_listing(evidence, required_tests)
                    body = {"scenario": scenario["id"], "command": listed,
                            "selected_tests": selected, "behavioral_coverage": False}
                    if retired:
                        body["retired_case"] = retired
                    print(json.dumps(body))
            except ValueError as error:
                errors.append(f"{scenario['id']}: {error}")
    return errors


def validate_cargo_case_listing(evidence, required_tests):
    """Listing verifies selection only; passing execution is still required."""
    require_discovery_evidence(evidence, "Cargo case discovery")
    selected = set(re.findall(r"^(\S+): test$", evidence.get("stdout", ""), re.MULTILINE))
    if not selected:
        raise ValueError("Cargo selection lists zero behavioral cases")
    missing = set(required_tests) - selected
    if missing:
        raise ValueError(f"Cargo selection omits required behavioral cases: {sorted(missing)}")
    return sorted(selected)


def cli_help_children(help_text):
    help_body = help_text.split("\nOptions:", 1)[0]
    usage = re.search(r"^Usage: [^\n]*(?:\n[ \t]+[^\n]*)*", help_body, re.MULTILINE)
    if not usage or not re.search(r"(?:<COMMAND>|\[COMMAND\])", usage.group(0)):
        return []
    children = []
    for line in help_body.splitlines():
        match = re.fullmatch(r"  ([a-z][a-z0-9-]*)(?:\s{2,}.*)?", line)
        if match and match.group(1) != "help":
            children.append(match.group(1))
    return children


def cli_command_paths(orbit_bin, top_level, cwd, env):
    """Probe executable help grammar; this is discovery, never behavioral coverage."""
    pending = [(name,) for name in sorted(top_level) if name != "plugin-group"]
    paths = []
    while pending:
        path = pending.pop(0)
        evidence = observe_local_command(run([orbit_bin, *path, "--help"], cwd=cwd, env=env, timeout=30))
        require_discovery_evidence(evidence, f"help discovery for {' '.join(path)}")
        paths.append(" ".join(path))
        # Task and run use grouped templates (Tasks:, Health:, Workflows:),
        # while clap's standard template uses Commands:. Stop before options
        # and examples, and only recurse when Usage declares a command slot.
        pending.extend((*path, child) for child in cli_help_children(evidence["stdout"]))
        if len(paths) + len(pending) > 1000:
            raise ValueError("CLI command discovery exceeded 1000 paths")
    return sorted(paths)


def untracked_entry_identity(entry: Path):
    """Return `(git_mode, digest)` for one untracked entry, as Git would record it.

    The entry is never followed: a symlink is its own deliverable whose
    identity is the link text (dangling or not), a regular file is its bytes
    plus Git's single executable bit, and any other kind (such as a nested
    repository directory) is bound by kind so it cannot vanish from the ID.
    """
    status = os.lstat(entry)
    if stat.S_ISLNK(status.st_mode):
        return "120000", hashlib.sha256(os.readlink(os.fsencode(entry))).hexdigest()
    if stat.S_ISREG(status.st_mode):
        mode = "100755" if status.st_mode & stat.S_IXUSR else "100644"
        return mode, hashlib.sha256(entry.read_bytes()).hexdigest()
    return f"other-{stat.S_IFMT(status.st_mode):o}", ""


def porcelain_z_entries(output: bytes):
    """Parse `git status --porcelain=v1 -z` into (code, path, origin) tuples.

    With -z, git never C-quotes a path, so spaces and non-ASCII bytes come
    through unchanged. A rename or copy record is followed by its origin path
    as its own NUL-terminated field; that field is consumed here and never
    read as a record of its own.
    """
    fields = output.split(b"\0")
    entries = []
    index = 0
    while index < len(fields):
        field = fields[index]
        index += 1
        if not field:
            continue
        code = os.fsdecode(field[:2])
        path = os.fsdecode(field[3:])
        origin = None
        if "R" in code or "C" in code:
            origin = os.fsdecode(fields[index])
            index += 1
        entries.append((code, path, origin))
    return entries


def candidate_source(repo: Path, excluded_paths=()):
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
    diff = subprocess.check_output(["git", "diff", "--binary", "HEAD"], cwd=repo)
    status_output = subprocess.check_output(["git", "status", "--porcelain=v1", "-z"], cwd=repo)
    excluded = tuple(str(path) for path in excluded_paths)

    def is_excluded(path):
        return any(path == excluded_path or path.startswith(f"{excluded_path}/")
                   for excluded_path in excluded)

    entries = [(code, path, origin) for code, path, origin in porcelain_z_entries(status_output)
               if not is_excluded(path)]
    status_lines = [f"{code} {origin} -> {path}" if origin else f"{code} {path}"
                    for code, path, origin in entries]
    changed_paths = [path for _, path, _ in entries]
    untracked_output = subprocess.check_output(
        ["git", "ls-files", "--others", "--exclude-standard", "-z"], cwd=repo)
    untracked = []
    for raw_path in untracked_output.split(b"\0"):
        if not raw_path:
            continue
        path = os.fsdecode(raw_path)
        if is_excluded(path):
            continue
        try:
            untracked.append((path, *untracked_entry_identity(repo / path)))
        except FileNotFoundError:
            continue  # removed since listing: no longer part of the candidate
    changed_paths = list(dict.fromkeys([path for code, path, _ in entries if code != "??"]
                                       + [path for path, *_ in untracked]))
    material = json.dumps({"head": head, "diff": hashlib.sha256(diff).hexdigest(),
                           "untracked": untracked}, sort_keys=True).encode()
    return {"head": head, "diff_sha256": hashlib.sha256(diff).hexdigest(),
            "untracked": untracked, "candidate_id": hashlib.sha256(material).hexdigest(),
            "status": status_lines, "changed_paths": changed_paths}


def changed_file_hashes(repo, candidate):
    return {
        path: untracked_entry_identity(repo / path)[1]
        for path in candidate["changed_paths"]
        if (repo / path).is_symlink() or (repo / path).is_file()
    }


def execute_retired_case_commands(scenario, *, repo, env, candidate_id, excluded_paths):
    """Run each disposition command as its own result row.

    The row keeps the scenario id and carries no scenario assertions, so a
    pass cannot shrink or replace the primary assertion set. A failure,
    truncation, missing name, or skip/deferral notice stays on this row and
    fails the required scenario. Sandbox deferrals are not rewritten to PASS.
    """
    rows = []
    for case in scenario.get("retired_cases") or []:
        command = case.get("command") if isinstance(case, dict) else None
        if not command:
            continue
        evidence = observe_local_command(run(list(command), cwd=repo, env=env, timeout=1800))
        unchanged = candidate_source(repo, excluded_paths)["candidate_id"] == candidate_id
        failure = None if unchanged else "source candidate changed while the scenario ran"
        try:
            validate_cargo_test_evidence(command, evidence, case.get("command_tests", []),
                                         case.get("command_rows", []))
        except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
            failure = str(error) if failure is None else failure + "; " + str(error)
        extra = finalize_result(evidence, [], candidate_id, failure)
        extra["scenario"] = scenario["id"]
        extra["retired_case"] = case.get("retired")
        if scenario.get("capability") == "macos" and extra["outcome"] == "PASS":
            extra.update(outcome="NOT_RUN", assertions=[], evidence_type="inventory-listing",
                         inventory_assertions=["macos-required-workflow-is-current"],
                         missing_capabilities=["actual matching-candidate macOS execution evidence"])
        rows.append(extra)
    return rows


def managed_asset_manifest_record(repo: Path):
    """Digest the owner-managed manifests under the checkout, or mark the search unavailable.

    A managed worktree or candidate clone lacks the gitignored owner-managed
    manifests, so an empty map would read as a successful search with nothing to
    record. The record names the root it searched either way. The walk skips
    `.orbit/state` (other runs' worktrees and inspections) and `.orbit/tmp` (this
    sweep's scratch): their copies do not bind to this candidate.
    """
    root = repo / ".orbit"
    manifests = {}
    for directory, subdirs, files in os.walk(root):
        if directory == str(root):
            subdirs[:] = [name for name in subdirs if name not in ("state", "tmp")]
        if ".orbit-managed-assets.json" in files:
            path = Path(directory, ".orbit-managed-assets.json")
            manifests[str(path.relative_to(repo))] = hashlib.sha256(path.read_bytes()).hexdigest()
    record = {"searched_root": str(root.resolve()), "manifests": manifests}
    if manifests:
        return {"status": "resolved", **record}
    return {"status": "unavailable",
            "unavailable_reason": ("no .orbit-managed-assets.json under the searched root; managed worktrees "
                                   "and candidate clones do not carry owner-managed manifests"),
            **record}
