#!/usr/bin/env python3
"""Run the task-pilot origin suite from an operator checkout."""

import argparse
import hashlib
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import tomllib
import uuid
from contextlib import closing
from pathlib import Path

import yaml

from suite import ACTIVITY, REPEATS, ROOT, comparison, expand, load_cases, majority, materialize, score


JOB = "pilot_origin_fixture"
STEP = "pilot"
LANE = {
    "activity": "agent_implement",
    "tools": ["orbit.task.show", "orbit.task.add", "orbit.task.update", "orbit.task.artifact",
              "orbit.task.artifact:put", "proc.spawn"],
    "artifact_attachment": {
        "owner": "orbit.task.artifact:put",
        "owner_granted": True,
        "claimed": "task_artifacts handoff",
    },
}
CREW_REF = re.compile(r"[a-zA-Z0-9_-]+(?:@[a-zA-Z0-9_-]+)?")
SHA256 = re.compile(r"[a-f0-9]{64}")


class OrbitError(RuntimeError):
    """A CLI or evidence error in the isolated job."""


def orbit(cwd, *args, root=None, allow_failure=False):
    command = ["orbit", "--json"]
    if root:
        command += ["--root", str(root)]
    process = subprocess.run([*command, *args], cwd=cwd, text=True, capture_output=True)
    try:
        value = json.loads(process.stdout)
    except ValueError:
        value = None
    if (process.returncode and not allow_failure) or value is None:
        detail = value.get("error") if isinstance(value, dict) else process.stderr.strip()
        raise OrbitError(f"orbit {' '.join(args[:2])}: {detail or 'missing JSON response'}")
    return value


def tool(cwd, name, arguments, root=None):
    return orbit(cwd, "tool", "run", name, "--input", json.dumps(arguments), root=root)


def crew_pool(settings, requested):
    pool = (
        requested
        or settings.get("workflow.purpose_crews.task_pilot")
        or settings.get("workflow.low_complexity_crews")
        or [settings.get("workflow.default_crew")]
    )
    crews = []
    for member in pool:
        if not isinstance(member, str):
            raise ValueError("No pilot crew configured")
        crew = member.split(":", 1)[0]
        if not CREW_REF.fullmatch(crew):
            raise ValueError(f"Invalid pilot crew reference {crew!r}")
        base = crew.split("@", 1)[0]
        if not requested and settings.get(f"crews.{base}.enabled") is False:
            continue
        if crew not in crews:
            crews.append(crew)
    if not crews:
        raise ValueError("The pilot pool has no enabled crews")
    return crews


def toml_value(value):
    if isinstance(value, dict):
        return "{ " + ", ".join(
            f"{json.dumps(key)} = {toml_value(item)}" for key, item in value.items()
        ) + " }"
    if isinstance(value, list):
        return "[" + ", ".join(map(toml_value, value)) + "]"
    return json.dumps(value, ensure_ascii=False)


def configure(root, configuration, crews, note):
    """Keep the isolated identity and reproduce the host's selected crew settings."""
    config = root / "config.toml"
    document = tomllib.loads(config.read_text(encoding="utf-8"))
    # Init seeds crew names inferred from local CLIs. The selected crews must
    # use the operator checkout's settings, including an explicit unset effort.
    configured = {crew.split("@", 1)[0] for crew in crews}
    for name in configured:
        document.get("crews", {}).pop(name, None)
    for key, value in configuration["settings"].items():
        items = key.split(".")
        if key.startswith("execution.") or key.startswith("workflow.auto_effort.") or (
            len(items) == 3 and items[0] == "crews" and items[1] in configured
        ):
            if value is None:
                continue
            table = document
            for part in items[:-1]:
                table = table.setdefault(part, {})
            table[items[-1]] = value
    document.setdefault("workflow", {})["default_crew"] = crews[0].split("@", 1)[0]
    if note:
        document["workflow"]["pilot_notes"] = {
            note["label"]: {"instruction": note["path"]},
        }
    config.write_text(
        "".join(f"{json.dumps(key)} = {toml_value(value)}\n" for key, value in document.items()),
        encoding="utf-8",
    )
    for kind in ("executor", "policy"):
        source = Path(configuration["persistence"][kind]["path"])
        if source.is_dir():
            shutil.copytree(source, root / "resources" / source.name, dirs_exist_ok=True)


def initialize(directory, case, configuration, crews):
    checkout = directory / "source"
    root = checkout / ".orbit"
    revision, tree = materialize(checkout, case["tree"])
    orbit(directory, "init", "--non-interactive", "--skip-host-prerequisites",
          "--machine-name", "Pilot fixture", "--task-prefix", "PFX", root=root)
    configure(root, configuration, crews, case.get("pilot_note"))
    workspace = orbit(checkout, "workspace", "init", "--name", "pilot-fixture",
                      "--base-branch", "fixture", "--ship-mode", "local", root=root)
    if Path(workspace["orbit_dir"]).resolve() != root or Path(workspace["root"]).resolve() != checkout:
        raise OrbitError("Fixture workspace did not bind to its isolated checkout and store")
    bindings = {"revision": revision}
    for name, related in case.get("related", {}).items():
        record = expand(related, bindings)
        artifact = record.pop("artifact", None)
        rejection = record.pop("reject", None)
        task_id = add_task(checkout, root, record)
        bindings[name] = task_id
        if artifact:
            attach(checkout, task_id, artifact["path"], artifact["content"], root=root)
        if rejection:
            tool(checkout, "orbit.task.update", {
                "id": task_id, "status": "rejected", "note": rejection, "field": "status",
            }, root)
    task_id = add_task(checkout, root, expand(case["task"], bindings))
    bindings["task"] = task_id
    if case.get("comment"):
        tool(checkout, "orbit.task.update", {
            "id": task_id, "comment": expand(case["comment"], bindings), "field": "id",
        }, root)
    return root, checkout, revision, tree, bindings


def add_task(checkout, root, record):
    return tool(checkout, "orbit.task.add", {"complexity": "low", **record, "field": "id"}, root)


def attach(checkout, task_id, path, content, root=None):
    scratch = checkout / ".orbit/tmp"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="pilot-report-", dir=scratch) as directory:
        source = Path(directory) / "artifact.json"
        source.write_text(content, encoding="utf-8")
        tool(checkout, "orbit.task.artifact", {
            "action": "put", "id": task_id, "path": path,
            "source_path": source.relative_to(checkout).as_posix(),
        }, root)


def job_input(case, bindings, checkout, crew):
    task_id = bindings["task"]
    revision = bindings["revision"]
    prepared = expand(case.get("prepared", {}), bindings)
    partition = prepared.pop("partition", {})
    partition.update(partition_index=0, task_ids=[task_id])
    selection = {"crew": crew}
    if crew.endswith("@auto"):
        selection = {"crew_config_key": "workflow.purpose_crews.task_pilot"}
        partition["auto_effort_signal"] = {"complexity": case["task"].get("complexity", "low")}
    return {
        "task_ids": [task_id], "workspace_path": str(checkout), "base_branch": "fixture",
        "partition_index": 0, "partition": partition, "source_revision": revision,
        "inspection_revision": revision, "implementation_lane": LANE, **prepared, **selection,
    }


def telemetry(root, checkout, run_id):
    """Read byte lengths and provider usage from this fixture's own audit store."""
    events = orbit(checkout, "run", "events", run_id, "--type", "cli.invocation.started",
                   root=root)["events"]
    prompt_bytes = 0
    attempts = []
    for event in events:
        ref = event.get("stdin_blob_ref")
        if not isinstance(ref, str) or not SHA256.fullmatch(ref):
            raise OrbitError("Missing audit prompt reference")
        blob = root / "state/audit/blobs" / ref[:2] / ref
        prompt_bytes += blob.stat().st_size
        attempts.append({key: event.get(key) for key in ("provider", "model", "reasoning_effort")})
    database = (root / "orbit.db").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(database, uri=True)) as connection:
        usage = connection.execute(
            """SELECT input_tokens, cache_read_tokens, cache_create_tokens, cache_create_1h_tokens
               FROM invocations WHERE job_run_id = ? AND activity_id = ? ORDER BY id""",
            (run_id, STEP),
        ).fetchall()
    if not attempts or len(usage) != len(attempts) or any(sum(row) == 0 for row in usage):
        raise OrbitError("Incomplete pilot prompt or token telemetry")
    keys = ("input_tokens", "cache_read_tokens", "cache_create_tokens", "cache_create_1h_tokens")
    return {"prompt_bytes": prompt_bytes, "prompt_tokens": sum(map(sum, usage)),
            "invocations": [entry | dict(zip(keys, row)) for entry, row in zip(attempts, usage)]}


def pilot(root, checkout, job, inputs, expected, revision, tree, crew, timeout):
    receipt = orbit(checkout, "run", "job", str(job), "--wait", "--timeout-seconds",
                    str(timeout), root=root, allow_failure=True)
    run_id = receipt.get("run_id")
    attempt = {"outcome": "inconclusive", "run_id": run_id, "prompt_bytes": None, "prompt_tokens": None}
    if receipt.get("wait_timeout") and run_id:
        orbit(checkout, "run", "cancel", run_id, "--confirm", root=root)
    if run_id:
        try:
            attempt.update(telemetry(root, checkout, run_id))
        except (OrbitError, OSError, sqlite3.Error) as error:
            attempt["telemetry_error"] = str(error)[:500]
    if receipt.get("state") != "success" or receipt.get("wait_timeout") or not run_id:
        attempt["error"] = str(receipt.get("error") or receipt.get("state") or "Job refused")[:500]
        return attempt
    run = orbit(checkout, "run", "show", run_id, root=root)["run"]
    invocations = run["agent_executions"]
    actual = [entry.get("crew") for entry in invocations if entry["activity_id"] == STEP]
    if not actual or any(not same_crew(crew, resolved) for resolved in actual):
        attempt["error"] = f"Expected crew {crew}, observed {actual}"
        return attempt
    attempt["resolved_crews"] = actual
    step = orbit(checkout, "run", "show", run_id, "--step", STEP, root=root)
    failures = score(step["step_output"], expected, inputs["task_ids"][0],
                     revision, tree, inputs["partition"])
    attempt.update(outcome="fail" if failures else "pass", assertions_failed=failures)
    return attempt


def same_crew(requested, resolved):
    if not isinstance(resolved, str):
        return False
    if "@" not in requested or requested.endswith("@auto"):
        return requested.split("@", 1)[0] == resolved.split("@", 1)[0]
    return requested == resolved


def write_job(path, inputs):
    document = {
        "schemaVersion": 2, "kind": "Job", "metadata": {"name": JOB},
        "spec": {
            "state": "enabled", "kind": "workflow", "max_active_runs": 1,
            "steps": [{"id": STEP, "target": "activity:task_pilot", "default_input": inputs}],
        },
    }
    path.write_text(yaml.safe_dump(document, sort_keys=False), encoding="utf-8")


def write_activity(root, activity, text):
    asset = root / "resources/activities/task_pilot.yaml"
    variant = activity | {"spec": activity["spec"] | {"instruction": text}}
    asset.write_text(yaml.safe_dump(variant, sort_keys=False), encoding="utf-8")


def run_matrix(scratch, cases, configuration, crews, activity, instructions, timeout):
    results = {label: {} for label in instructions}
    for index, (origin, case) in enumerate(cases.items(), 1):
        print(f"Pilot fixture {index}/{len(cases)} {origin}", file=sys.stderr, flush=True)
        with tempfile.TemporaryDirectory(prefix=f"case-{index}-", dir=scratch) as directory:
            case_home = Path(directory)
            root, checkout, revision, tree, bindings = initialize(
                case_home, case, configuration, crews
            )
            expected = expand(case["expect"], bindings)
            job = case_home / "pilot.yaml"
            for label, instruction in instructions.items():
                write_activity(root, activity, instruction)
                crew_results = results[label][origin] = {}
                for crew in crews:
                    inputs = job_input(case, bindings, checkout, crew)
                    if crew.endswith("@auto"):
                        orbit(checkout, "config", "set", "workflow.purpose_crews.task_pilot",
                              json.dumps([crew]), root=root)
                    write_job(job, inputs)
                    attempts = []
                    for _ in range(REPEATS):
                        try:
                            attempt = pilot(root, checkout, job, inputs, expected,
                                            revision, tree, crew, timeout)
                        except (OrbitError, OSError, sqlite3.Error) as error:
                            attempt = {"outcome": "inconclusive", "prompt_bytes": None,
                                       "prompt_tokens": None, "error": str(error)[:500]}
                        if failure := attempt.get("error", attempt.get("telemetry_error")):
                            print(f"{label}/{crew}: {failure}", file=sys.stderr, flush=True)
                        attempts.append(attempt)
                    crew_results[crew] = {"revision": revision, "tree": tree, "attempts": attempts,
                                          "outcome": majority(attempts)}
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dry-run", action="store_true", help="Validate and plan without Orbit or providers")
    parser.add_argument("--task", help="Task in this checkout that receives the artifact")
    parser.add_argument("--instruction", type=Path, help="Baseline instruction text (default is shipped source)")
    parser.add_argument("--compare", type=Path, help="Candidate instruction text to compare against the baseline")
    parser.add_argument("--crew", action="append", help="Select a pilot crew reference (repeatable)")
    parser.add_argument("--timeout", type=int, default=3600, help="Wait limit in seconds for each pilot")
    args = parser.parse_args()
    cases, exclusions = load_cases()
    activity = yaml.safe_load(ACTIVITY.read_text(encoding="utf-8"))
    instructions = {"baseline": (args.instruction.read_bytes().decode("utf-8")
                                 if args.instruction else activity["spec"]["instruction"])}
    if args.compare:
        instructions["candidate"] = args.compare.read_bytes().decode("utf-8")
    if any(not instruction.strip() for instruction in instructions.values()):
        parser.error("Instruction text cannot be empty")
    if not 1 <= args.timeout <= 86400:
        parser.error("--timeout must be between 1 and 86400")
    digests = {label: {"sha256": hashlib.sha256(text.encode()).hexdigest(),
                       "instruction_bytes": len(text.encode())}
               for label, text in instructions.items()}
    report = {"schema_version": 1, "repeats": REPEATS, "exclusions": exclusions, "runs": digests}
    if args.dry_run:
        crews = crew_pool({}, args.crew) if args.crew else None
        print(json.dumps(report | {"mode": "dry-run", "cases": list(cases), "crews": crews,
                                   "attempts_per_crew": len(cases) * REPEATS * len(instructions)},
                         indent=2))
        return 0
    if os.environ.get("CI") or os.environ.get("ORBIT_MANAGED_RUN_CONTEXT"):
        parser.error("Live mode must run from an operator terminal outside CI or a managed activity")
    if not args.task:
        parser.error("Live mode requires --task")
    tool(ROOT, "orbit.task.show", {"id": args.task, "field": "id"})
    configuration = orbit(ROOT, "config", "show", "--all")
    crews = crew_pool(configuration["settings"], args.crew)
    scratch = ROOT / ".orbit/tmp"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="pilot-origin-", dir=scratch) as directory:
        results = run_matrix(Path(directory), cases, configuration, crews, activity,
                             instructions, args.timeout)
    for label, rows in results.items():
        report["runs"][label]["cases"] = rows
    if "candidate" in results:
        report["comparison"] = comparison(results["baseline"], results["candidate"])
    payload = json.dumps(report, separators=(",", ":")) + "\n"
    path = f"pilot/origin-suite-{uuid.uuid4().hex}.json"
    attach(ROOT, args.task, path, payload)
    print(json.dumps({"artifact": path, "crews": crews, "cases": len(cases),
                      "comparison": report.get("comparison")}, indent=2))
    if any(attempt["outcome"] == "inconclusive" or "telemetry_error" in attempt
           for rows in results.values() for group in rows.values()
           for pair in group.values() for attempt in pair["attempts"]):
        return 2
    return int(bool(report.get("comparison", {}).get("regressions")))


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (ValueError, OSError, OrbitError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
