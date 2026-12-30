"""Offline provider for the public CI producer/adapter/completion regressions."""
import json
from pathlib import Path
import subprocess
import sys

root = Path(sys.argv[1])
args = sys.argv[2:]
config = json.loads((root / "retry-config.json").read_text())
applied = (root / "retry-applied").exists()
phase = int((root / "retry-applied").read_text() or "2") if applied else 1
recovered = applied and (not config.get("repeat") or phase > config.get("fail_attempts", 1000))
merged = (root / "retry-merged").exists()
repo = {"id": 500, "full_name": "orbit/test", "url": "https://api.github.com/repos/orbit/test"}
app = {"id": 901 if config.get("wrong_app") else 900, "slug": "github-actions"}
head, base = config["head"], config["base"]
branch, base_branch = "orbit/landing-candidate", "agent-main"
names = config.get("job_names", ["test", "lint", "independent"])
job_steps = config.get("job_steps", {})
pending_jobs = config.get("pending_jobs", {})

def next_commit_jobs_read():
    counter = root / "commit-jobs-reads"
    count = int(counter.read_text()) if counter.exists() else 0
    count += 1
    counter.write_text(str(count))
    return count

def current_commit_jobs_read():
    counter = root / "commit-jobs-reads"
    return int(counter.read_text()) if counter.exists() else 0

def is_pending_job(name, reads):
    if name not in pending_jobs:
        return False
    until_reads = pending_jobs[name]
    return until_reads is None or reads < until_reads

def outcome(name, is_base=False):
    if is_base:
        # Absent `base_failures` keeps every base job green.
        if name in {str(item) for item in config.get("base_failures", [])}:
            return "failure"
        return "success"
    named = config.get("conclusions", {}).get(name)
    if isinstance(named, str):
        return named
    return "success" if (name == "independent" and not config.get("candidate")) or (recovered) else "failure"

def refuse_log(job):
    with (root / "retry-log-reads").open("a") as file:
        file.write(f"{job}\n")
    if str(job) in {str(item) for item in config.get("log_rate_limited_jobs", [])}:
        print("HTTP 403: API rate limit exceeded for user ID 270255973.", file=sys.stderr)
        print("X-RateLimit-Remaining: 0", file=sys.stderr)
        print(f"X-RateLimit-Reset: {config['rate_limit_reset']}", file=sys.stderr)
        raise SystemExit(1)
    if config.get("clear_log_404_after_send") and (root / "retry-sends").exists():
        pass
    elif str(job) in {str(item) for item in config.get("log_404_jobs", [])}:
        print("gh: HTTP 404", file=sys.stderr)
        raise SystemExit(1)
    if str(job) in {str(item) for item in config.get("log_truncated_jobs", [])}:
        print("the job log is truncated and has no complete failing command", file=sys.stderr)
        raise SystemExit(1)

def emit(value):
    print(json.dumps(value))
    raise SystemExit

def source(path, revision):
    blob = subprocess.check_output(["git", "rev-parse", f"{revision}:{path}"], cwd=config["workspace"], text=True).strip()
    size = int(subprocess.check_output(["git", "cat-file", "-s", blob], cwd=config["workspace"], text=True))
    return {"type": "file", "path": path, "sha": blob, "size": size}

def run(is_base=False):
    sha = base if is_base else head
    result = {"id": 701 if is_base else 700, "name": "CI", "workflow_id": 600,
              "run_attempt": 1 if is_base else phase, "check_suite_id": 800,
              "path": ".github/workflows/retry.yml", "head_sha": sha,
              "head_branch": base_branch if is_base else branch,
              "event": "push" if is_base else "pull_request",
              "repository": repo, "head_repository": repo, "actor": {"id": 123},
              "status": "completed", "conclusion": "success" if (recovered) or is_base else "failure",
              "run_started_at": "2026-10-29T10:00:00Z",
              "pull_requests": [] if is_base else [{"number": 42, "head": {"sha": head}, "base": {"sha": base, "ref": base_branch, "repo": repo}}]}
    if is_base and config.get("base_unproven"):
        result["conclusion"] = "failure"
    if not is_base:
        result.update(config.get("run_override", {}))
    return result

def jobs(is_base=False, producing=False, reads=None):
    sha = base if is_base else head
    rows = []
    for index, name in enumerate(names):
        step = job_steps.get(name, "Wait" if name == "lint" else "Tests")
        conclusion = outcome(name, is_base)
        pending = (not is_base and not producing and reads is not None and is_pending_job(name, reads))
        status = "in_progress" if pending else "completed"
        row_conclusion = None if pending else conclusion
        rows.append({"id": (2000 if is_base else 1000) + index + (10 * (phase - 1) if applied else 0), "run_id": 701 if is_base else 700,
                     "run_attempt": 1 if is_base else phase, "head_sha": sha, "name": name,
                     "status": status, "conclusion": row_conclusion,
                     "started_at": "2026-10-29T10:02:00Z" if applied else "2026-10-29T10:00:00Z",
                     "completed_at": None if pending else ("2026-10-29T10:03:00Z" if applied else "2026-10-29T10:01:00Z"),
                     "check_run_url": f"https://api.github.com/repos/orbit/test/check-runs/{1100 + index}",
                     "steps": [{"name": step, "number": 1, "status": status, "conclusion": row_conclusion}]})
    waiter_idx = names.index("lint")
    rows[waiter_idx]["steps"][0]["number"] = 2
    rows[waiter_idx]["steps"].insert(0, {"name": "Check out producer", "number": 1, "status": "completed", "conclusion": "success"})
    rows[waiter_idx]["steps"].append({"name": "Own check", "number": 3, "status": "completed", "conclusion": "failure" if config.get("own_step") and not is_base else "success"})
    if producing:
        rows[waiter_idx]["status"] = "in_progress"
        rows[waiter_idx]["conclusion"] = None
        rows[waiter_idx]["steps"][1].update(status="in_progress", conclusion=None)
    if not is_base and not producing:
        for row in rows:
            row.update(config.get("job_overrides", {}).get(str(row["id"]), {}))
    for row in rows:
        for index, step in enumerate(row["steps"]):
            starts = ["00", "10", "50"] if len(row["steps"]) == 3 else ["00"]
            ends = ["10", "50", "60"] if len(row["steps"]) == 3 else ["60"]
            step.setdefault("started_at", f"2026-10-29T10:00:{starts[index]}Z")
            end = f"2026-10-29T10:00:{ends[index]}Z" if ends[index] != "60" else "2026-10-29T10:01:00Z"
            step.setdefault("completed_at", end)
    result = {"total_count": len(rows), "jobs": rows}
    if config.get("incomplete") and not is_base and not producing:
        result["total_count"] += 1
    return result

if args[:2] == ["run", "rerun"]:
    if not (root / "retry-reserved").exists():
        raise SystemExit("rerun without durable reservation")
    sends_path = root / "retry-sends"
    send_index = len(sends_path.read_text().splitlines()) if sends_path.exists() else 0
    with sends_path.open("a") as file:
        file.write(" ".join(args) + "\n")
    replies = config.get("replies")
    reply = (
        replies[send_index]
        if isinstance(replies, list) and send_index < len(replies)
        else config.get("reply")
    )
    if reply != "unknown":
        (root / "retry-applied").write_text(str(phase + 1))
    if reply in ("lost", "unknown"):
        print("lost provider reply", file=sys.stderr)
        raise SystemExit(1)
    raise SystemExit
if args[:2] == ["run", "view"]:
    if "--json" in args:
        rows = [dict(row, databaseId=row["id"]) for row in jobs()["jobs"]]
        if config.get("fallback_name"):
            rows[0]["name"] = "foreign"
        emit({"databaseId": 700, "url": "https://github.com/orbit/test/actions/runs/700", "jobs": rows})
    if config.get("raw_fallback"):
        raise SystemExit
    job = args[args.index("--job") + 1]
    refuse_log(job)
    print((root / f"retry-log-{job}").read_text(), end="")
    raise SystemExit
if args[:2] == ["pr", "view"]:
    emit({"number": 42, "url": "https://github.com/orbit/test/pull/42", "state": "MERGED" if merged else "OPEN",
          "headRefName": branch, "baseRefName": base_branch, "headRefOid": head,
          "mergeStateStatus": "CLEAN" if recovered and all(outcome(name) == "success" for name in names) else "BLOCKED", "reviewDecision": "APPROVED",
          "isDraft": False, "mergedAt": "2026-10-29T10:02:00Z" if merged else None, "mergeCommit": {"oid": head} if merged else None,
          "statusCheckRollup": [{"__typename": "CheckRun", "name": name, "workflowName": "CI",
                                 "status": "COMPLETED", "conclusion": outcome(name).upper()} for name in names]})
if args[0] != "api":
    raise SystemExit(77)
if args[1] == "graphql":
    if any("requiredStatusChecks" in arg for arg in args):
        emit({"data": {"repository": {"pullRequest": {"headRefOid": head, "baseRefName": base_branch, "reviewDecision": "APPROVED", "baseRef": {"branchProtectionRule": {"requiredStatusChecks": [{"context": name, "app": {"databaseId": 900}} for name in config.get("required", names)]}}}}}})
    if any("statusCheckRollup" in arg for arg in args):
        contexts = {"pageInfo": {"hasNextPage": False}, "nodes": [{"__typename": "CheckRun", "name": name, "workflowName": "CI", "status": "COMPLETED", "conclusion": outcome(name).upper(), "isRequired": name in config.get("required", names)} for name in names]}
        emit({"data": {"repository": {"pullRequest": {"headRefOid": head, "baseRefName": base_branch, "baseRef": {"target": {"oid": base}}, "commits": {"nodes": [{"commit": {"oid": head, "statusCheckRollup": {"contexts": contexts}}}]}}}}})
    raise SystemExit(77)
endpoint = next((arg for arg in args[1:] if arg.startswith("repos/")), "")
if "/actions/jobs/" in endpoint and endpoint.endswith("/logs"):
    job = endpoint.split("/actions/jobs/", 1)[1].split("/", 1)[0]
    refuse_log(job)
    print((root / f"retry-log-{job}").read_text(), end="")
    raise SystemExit
if "--include" in args and "actions/runs/700/jobs" in endpoint:
    print("HTTP/2 200 OK\nContent-Type: application/json\n")
    print(json.dumps(jobs(producing=True)))
    raise SystemExit
if endpoint == "repos/{owner}/{repo}":
    emit(repo)
if "/pulls/42" in endpoint:
    emit({"number": 42, "state": "open", "merged": False, "merge_commit_sha": config["merge"], "head": {"sha": head, "ref": branch, "repo": repo}, "base": {"sha": base, "ref": base_branch, "repo": repo}})
if "/rules/branches/" in endpoint:
    emit([])
if "/git/commits/" in endpoint:
    revision = endpoint.rsplit("/", 1)[1]
    parents = subprocess.check_output(["git", "show", "-s", "--format=%P", revision], cwd=config["workspace"], text=True).split()
    emit({"sha": revision, "parents": [{"sha": parent} for parent in parents]})
if "/contents/" in endpoint:
    path, revision = endpoint.split("/contents/", 1)[1].split("?ref=", 1)
    value = source(path, revision)
    if config.get("changed_helper") and path.endswith(".py") and revision == head:
        value["sha"] = "f" * 40
    if config.get("changed_workflow") and path.endswith(".yml") and revision == head:
        value["sha"] = "f" * 40
    emit(value)
if "/actions/workflows/" in endpoint:
    emit({"id": 600, "path": ".github/workflows/retry.yml"})
if "/check-suites/" in endpoint:
    emit({"id": 800, "head_sha": head, "app": app, "repository": repo})
if "/check-runs?" in endpoint:
    emit({"total_count": len(names), "check_runs": [{"id": 1100 + index, "head_sha": head, "name": name, "app": app, "check_suite": {"id": 800}, "status": "completed", "conclusion": outcome(name)} for index, name in enumerate(names)]})
if "/status?" in endpoint:
    emit({"sha": head, "repository": repo, "total_count": 0, "statuses": []})
if "/actions/runs" in endpoint:
    is_base = any(arg == f"head_sha={base}" or arg == "event=push" for arg in args) or f"head_sha={base}" in endpoint
    is_commit_jobs = "--jq" in args
    if endpoint.endswith("/jobs") or "/jobs?" in endpoint:
        if "/701/" in endpoint:
            emit(jobs(is_base=True))
        if is_commit_jobs and not is_base and config.get("extra_commit_runs"):
            queue_path = root / "extra-commit-jobs-queue.json"
            if queue_path.exists():
                queue = json.loads(queue_path.read_text())
                if queue:
                    entry = queue.pop(0)
                    queue_path.write_text(json.dumps(queue))
                    if entry is not None:
                        emit({"total_count": len(entry), "jobs": entry})
        reads = next_commit_jobs_read() if (is_commit_jobs and not is_base) else current_commit_jobs_read()
        listing = jobs(is_base=False, reads=reads if pending_jobs else None)
        if config.get("incomplete_proof") and not is_commit_jobs:
            listing["total_count"] += 1
        emit(listing)
    if endpoint.endswith("/700"):
        emit(run())
    workflow_runs = [run(is_base)]
    if is_commit_jobs and not is_base and config.get("extra_commit_runs"):
        queue = [None]
        for extra in config["extra_commit_runs"]:
            extra_run = dict(run(False))
            extra_run.update(extra["run"])
            workflow_runs.append(extra_run)
            queue.append(extra["jobs"])
        (root / "extra-commit-jobs-queue.json").write_text(json.dumps(queue))
    emit({"total_count": len(workflow_runs), "workflow_runs": workflow_runs})
raise SystemExit(77)
