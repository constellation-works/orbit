//! Pending check-run polling regressions with a substitute `gh` counting every
//! call per poll across `handoff_land` and `BaseChecksPending` wakes.

use orbit_engine::landing_wait_gate_cleared;
use orbit_types::workflow::handoff::LandingWaitGate;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

const STALE_SHA: &str = "0000000000000000000000000000000000000000";

fn install_pending_gh(sandbox: &Path, forge: &Path) {
    let gh = sandbox.join("bin/gh");
    let script = r#"#!/usr/bin/env python3
import json, os, pathlib, re, subprocess, sys

if len(sys.argv) > 1 and sys.argv[1] == "__prime__":
    sys.exit(0)

forge = pathlib.Path("__FORGE__")
state = json.loads((forge / "state.json").read_text())
poll = (forge / "poll").read_text().strip() if (forge / "poll").exists() else "0"
args = sys.argv[1:]

with (forge / "calls.log").open("a") as fh:
    fh.write(f"{poll}\t{' '.join(args)}\n")

remote = (forge / "remote").read_text().strip()
branch = (forge / "pr-head").read_text().strip()
base_branch = (forge / "pr-base").read_text().strip()
head = state.get("override_head") or subprocess.check_output(
    ["git", f"--git-dir={remote}", "rev-parse", f"refs/heads/{branch}"], text=True
).strip()
base_tip = subprocess.check_output(
    ["git", f"--git-dir={remote}", "rev-parse", f"refs/heads/{base_branch}"], text=True
).strip()

checks = state["pr_checks"]
merged = (forge / "merged").exists()

def rollup_node(c, include_required):
    node = {
        "__typename": "CheckRun",
        "name": c["name"],
        "status": c["status"].upper(),
        "conclusion": (c["conclusion"] or "").upper(),
        "checkSuite": {"app": {"databaseId": 900}, "workflowRun": {"workflow": {"databaseId": 10, "name": c.get("workflow", "CI")}}},
    }
    if not include_required:
        node["workflowName"] = c.get("workflow", "CI")
    else:
        node["isRequired"] = c.get("required", True)
        node["databaseId"] = c["id"]
    return node

if args[:2] == ["pr", "view"]:
    if "identity_error" in state and "mergeStateStatus" not in " ".join(args):
        sys.stderr.write(state["identity_error"] + "\n")
        sys.exit(1)
    merge_state = "UNKNOWN" if merged else state.get("merge_state", "BLOCKED")
    out = {
        "number": 42,
        "state": "MERGED" if merged else state.get("pr_state", "OPEN"),
        "isDraft": False,
        "mergedAt": "2026-12-12T00:00:00Z" if merged else None,
        "mergeable": "UNKNOWN" if merged else "MERGEABLE",
        "mergeStateStatus": merge_state,
        "reviewDecision": "APPROVED",
        "headRefName": branch,
        "headRefOid": head,
        "baseRefName": state.get("override_base", base_branch),
        "mergeCommit": {"oid": head} if merged else None,
        "url": "https://github.com/orbit/test/pull/42",
        "autoMergeRequest": None,
        "statusCheckRollup": [rollup_node(c, False) for c in checks],
    }
    print(json.dumps(out))
    sys.exit(0)

if args[:2] == ["repo", "view"]:
    print(json.dumps({"nameWithOwner": "orbit/test", "url": "https://github.com/orbit/test"}))
    sys.exit(0)

if args[:2] == ["api", "graphql"]:
    query = " ".join(args)
    if "autoMergeAllowed" in query:
        print(json.dumps({
            "data": {
                "repository": {
                    "autoMergeAllowed": False,
                    "mergeCommitAllowed": True,
                    "rebaseMergeAllowed": False,
                    "squashMergeAllowed": False,
                    "pullRequest": {
                        "baseRefName": base_branch,
                        "baseRef": {"branchProtectionRule": {"requiresLinearHistory": False}},
                    },
                }
            }
        }))
        sys.exit(0)
    out = {
        "data": {
            "repository": {
                "pullRequest": {
                    "headRefOid": head,
                    "baseRefName": base_branch,
                    "baseRef": {"branchProtectionRule": {"requiredStatusChecks": [
                        {"context": check["name"], "app": None}
                        for check in checks if check.get("required", True)
                    ]}, "target": {"oid": "base-tip"}},
                    "commits": {
                        "nodes": [{
                            "commit": {
                                "oid": head,
                                "statusCheckRollup": {
                                    "contexts": {
                                        "pageInfo": {"hasNextPage": False},
                                        "nodes": [rollup_node(c, True) for c in checks],
                                    }
                                },
                                "checkSuites": {"pageInfo": {"hasNextPage": False}, "nodes": []},
                            }
                        }]
                    },
                }
            }
        }
    }
    print(json.dumps(out))
    sys.exit(0)

if args[:1] == ["api"] and "/branches/" in args[1] and args[1].endswith("/protection"):
    print("gh: Branch not protected (HTTP 404)", file=sys.stderr)
    sys.exit(1)

if args[:1] == ["api"] and "/rules/branches/" in args[1]:
    print("[]")
    sys.exit(0)

if args[:1] == ["api"] and len(args) >= 2 and "/check-runs?" in args[1]:
    endpoint = args[1]
    m_sha = re.search(r"/commits/([0-9a-f]+)/check-runs", endpoint)
    requested_sha = m_sha.group(1) if m_sha else head
    m_page = re.search(r"[?&]page=(\d+)", endpoint)
    page = int(m_page.group(1)) if m_page else 1
    if requested_sha == base_tip and "base_check_runs" in state:
        src = state["base_check_runs"]
    else:
        src = state.get("head_check_runs", checks)
    forced_sha = state.get("check_runs_head_sha")
    if requested_sha == base_tip and "base_check_runs_head_sha" in state:
        forced_sha = state["base_check_runs_head_sha"]
    runs = []
    for c in src:
        runs.append({
            "id": c["id"],
            "name": c["name"],
            "status": c["status"].lower(),
            "conclusion": c["conclusion"].lower() if c.get("conclusion") else None,
            "head_sha": forced_sha or c.get("head_sha") or requested_sha,
        })
    extra_pages = state.get("extra_check_runs", 0)
    if extra_pages and requested_sha != base_tip:
        total = len(runs) + extra_pages
        all_runs = runs + [
            {
                "id": 5000 + i,
                "name": f"extra-{i}",
                "status": "completed",
                "conclusion": "success",
                "head_sha": forced_sha or requested_sha,
            }
            for i in range(extra_pages)
        ]
        start = (page - 1) * 100
        page_runs = all_runs[start:start + 100]
        print(json.dumps({"total_count": total, "check_runs": page_runs}))
        sys.exit(0)
    print(json.dumps({"total_count": len(runs), "check_runs": runs}))
    sys.exit(0)

if args[:1] == ["api"] and any("/pulls/42/merge" in a for a in args):
    (forge / "merged").write_text(head)
    print(json.dumps({"merged": True, "sha": head, "message": "merged"}))
    sys.exit(0)

if args[:1] == ["api"] and any("actions/runs" in a and "/jobs" not in a for a in args):
    params = dict(x.split("=", 1) for x in args if "=" in x and not x.startswith("repos/"))
    req_sha = params.get("head_sha", "")
    if params.get("event") == "push" or (req_sha and req_sha != head):
        b = state.get("base_job", {"status": "completed", "conclusion": "success"})
        out = {
            "total_count": 1,
            "workflow_runs": [{
                "id": 201,
                "name": "CI",
                "workflow_id": 10,
                "repository": {"id": 500, "full_name": "orbit/test"},
                "status": b["status"],
                "conclusion": b["conclusion"],
                "run_started_at": "2026-12-12T00:00:00Z",
                "run_attempt": 1,
                "event": "push",
                "head_branch": base_branch,
                "head_sha": req_sha or base_tip,
                "pull_requests": [],
            }],
        }
    else:
        h = state.get("head_job", {"status": "completed", "conclusion": "failure"})
        out = {
            "total_count": 1,
            "workflow_runs": [{
                "id": 101,
                "name": "CI",
                "workflow_id": 10,
                "repository": {"id": 500, "full_name": "orbit/test"},
                "status": h["status"],
                "conclusion": h["conclusion"],
                "run_started_at": "2026-12-12T00:00:00Z",
                "run_attempt": 1,
                "event": "pull_request",
                "head_branch": branch,
                "head_sha": head,
                "pull_requests": [{"number": 42}],
            }],
        }
    print(json.dumps(out))
    sys.exit(0)

if args[:1] == ["api"] and any("/actions/runs/" in a and "/jobs" in a for a in args):
    if any("/actions/runs/201/jobs" in a for a in args):
        b = state.get("base_job", {"status": "completed", "conclusion": "success"})
        out = {
            "total_count": 1,
            "jobs": [{
                "id": 2001,
                "name": b.get("name", "Check / Clippy / Test"),
                "status": b["status"],
                "conclusion": b["conclusion"],
                "started_at": "2026-12-12T00:00:00Z",
                "completed_at": "2026-12-12T00:01:00Z" if b["status"] == "completed" else None,
                "steps": (
                    [{"name": "Run tests", "number": 1, "status": "completed", "conclusion": "failure"}]
                    if b["conclusion"] == "failure"
                    else []
                ),
            }],
        }
    else:
        h = state.get("head_job", {"status": "completed", "conclusion": "failure"})
        out = {
            "total_count": 1,
            "jobs": [{
                "id": 1001,
                "name": h.get("name", "Check / Clippy / Test"),
                "status": h["status"],
                "conclusion": h["conclusion"],
                "started_at": "2026-12-12T00:00:00Z",
                "completed_at": "2026-12-12T00:01:00Z",
                "steps": [{"name": "Run tests", "number": 1, "status": "completed", "conclusion": "failure"}],
            }],
        }
    print(json.dumps(out))
    sys.exit(0)

if args[:2] == ["run", "view"]:
    sys.stdout.write("Check / Clippy / Test\tRun tests\t2026-12-12T00:00:10.0000000Z error: source failure at src/feature.txt:1:1\n")
    sys.exit(0)

sys.stderr.write(f"pending_check_runs gh: unsupported call: {args}\n")
sys.exit(2)
"#
    .replace("__FORGE__", path_str(forge));
    fs::write(&gh, script).unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    let mut prime = Command::new(&gh);
    prime.arg("__prime__");
    test_env::prime_executable(&mut prime);
}

fn write_state(forge: &Path, state: &Value) {
    fs::write(forge.join("state.json"), state.to_string()).unwrap();
}

fn set_poll(forge: &Path, poll: usize) {
    fs::write(forge.join("poll"), poll.to_string()).unwrap();
}

fn logged_calls(forge: &Path) -> Vec<(usize, String)> {
    fs::read_to_string(forge.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let (poll, call) = line.split_once('\t')?;
            Some((poll.parse().ok()?, call.to_string()))
        })
        .collect()
}

fn calls_for_poll(all: &[(usize, String)], poll: usize) -> Vec<&str> {
    all.iter()
        .filter(|(p, _)| *p == poll)
        .map(|(_, call)| call.as_str())
        .collect()
}

/// A poll that stayed on the cheap path: the pull request's identity, then one
/// check-runs read, and nothing else.
fn assert_cheap_poll(calls: &[&str]) {
    assert_eq!(
        calls.len(),
        2,
        "identity, then one check-runs read: {calls:?}"
    );
    assert!(
        calls[0].starts_with("pr view") && !calls[0].contains("mergeStateStatus"),
        "the identity read comes first and is not a full status read: {calls:?}"
    );
    assert!(calls[1].contains("/check-runs?"), "{calls:?}");
}

fn check_row(id: u64, name: &str, status: &str, conclusion: Option<&str>) -> Value {
    json!({
        "id": id,
        "name": name,
        "status": status,
        "conclusion": conclusion,
        "required": true,
    })
}

fn job_row(name: &str, status: &str, conclusion: &str) -> Value {
    json!({"name": name, "status": status, "conclusion": conclusion})
}

#[test]
fn completion_observes_an_external_merge_while_the_cached_checks_stay_pending() {
    isolated(
        "landing_transport::pending_check_run::\
         completion_observes_an_external_merge_while_the_cached_checks_stay_pending",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host) = setup(row, NEW);
                install_pending_gh(row, &fx.forge);
                host.set_status(TASK_ID, TaskStatus::Review);
                write_state(
                    &fx.forge,
                    &json!({
                        "pr_checks": [check_row(1, "CI", "in_progress", None)],
                    }),
                );
                let forge = fx.forge.clone();
                let head = fx.candidate.clone();
                let waits = std::rc::Rc::new(std::cell::Cell::new(0));
                let seen = waits.clone();
                let mut input = fx.complete_ungated_input();
                input["max_wait_seconds"] = json!(90);
                let outcome = orbit_engine::test_support::with_vcs_retry_wait(
                    move |_| {
                        seen.set(seen.get() + 1);
                        if seen.get() == 1 {
                            fs::write(forge.join("merged"), &head).unwrap();
                            write_state(
                                &forge,
                                &json!({
                                    "pr_checks": [check_row(1, "CI", "completed", Some("success"))],
                                    "head_check_runs": [check_row(1, "CI", "in_progress", None)],
                                }),
                            );
                        }
                    },
                    || action(&host, "pr_complete", &input),
                )
                .expect("the owning completion verifies the merge on its next poll");
                assert_eq!(waits.get(), 1);
                assert_eq!(outcome["merge"]["merged"], true);
                assert_eq!(outcome["merge"]["managed_merge"], false);
                assert_eq!(host.status(TASK_ID), TaskStatus::Done);
                assert!(
                    !logged_calls(&fx.forge)
                        .iter()
                        .any(|(_, call)| call.contains("pulls/42/merge")),
                    "the observed merge needs no second merge request"
                );
            });
        },
    );
}

#[test]
fn pending_wait_poll_makes_one_check_run_read_and_no_runs_or_jobs() {
    isolated(
        "landing_transport::pending_check_run::\
         pending_wait_poll_makes_one_check_run_read_and_no_runs_or_jobs",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, delivery_host) = setup(row, NEW);
                git(&fx.repo, &["branch", "-f", BASE, &fx.base_sha]);
                git(&fx.repo, &["push", "--force", "origin", BASE]);
                let mut host = accepted_landing(&fx, delivery_host);
                host.context.owed_hosted_checks =
                    vec!["Check / Clippy / Test".into(), "Test shard 1/3".into()];
                install_pending_gh(row, &fx.forge);

                set_poll(&fx.forge, 1);
                write_state(
                    &fx.forge,
                    &json!({
                        "merge_state": "BLOCKED",
                        "pr_checks": [
                            check_row(1, "Check / Clippy / Test", "queued", None),
                            check_row(2, "Test shard 1/3", "in_progress", None),
                        ],
                    }),
                );

                let forge = fx.forge.clone();
                let poll_counter = AtomicUsize::new(1);
                let (outcome, waits) = land_with_wait(&host, 300, move |_| {
                    let next = poll_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    set_poll(&forge, next);
                    match next {
                        2 => write_state(
                            &forge,
                            &json!({
                                "merge_state": "BLOCKED",
                                "pr_checks": [
                                    check_row(1, "Check / Clippy / Test", "in_progress", None),
                                    check_row(2, "Test shard 1/3", "queued", None),
                                ],
                            }),
                        ),
                        // Exercise pagination only when total_count exceeds 100.
                        3 => write_state(
                            &forge,
                            &json!({
                                "merge_state": "BLOCKED",
                                "extra_check_runs": 100,
                                "pr_checks": [
                                    check_row(1, "Check / Clippy / Test", "in_progress", None),
                                    check_row(2, "Test shard 1/3", "completed", Some("success")),
                                ],
                            }),
                        ),
                        _ => write_state(
                            &forge,
                            &json!({
                                "merge_state": "CLEAN",
                                "pr_checks": [
                                    check_row(
                                        1,
                                        "Check / Clippy / Test",
                                        "completed",
                                        Some("success"),
                                    ),
                                    check_row(2, "Test shard 1/3", "completed", Some("success")),
                                ],
                            }),
                        ),
                    }
                });

                assert_eq!(
                    outcome.expect("landing succeeds once checks pass")["phase"],
                    "landed"
                );
                assert_eq!(waits, [30, 30, 30]);

                let all = logged_calls(&fx.forge);
                let expected_endpoint = format!(
                    "repos/{{owner}}/{{repo}}/commits/{}/check-runs?filter=latest&per_page=100",
                    fx.candidate
                );

                // Poll 2: every required check queued/in_progress -> identity and
                // 1 core check-runs read.
                let poll2 = calls_for_poll(&all, 2);
                assert_cheap_poll(&poll2);
                assert!(
                    poll2[1].starts_with(&format!("api {expected_endpoint} --jq ")),
                    "pending poll 2 must read commit check-runs: {poll2:?}"
                );

                // Poll 3: total_count = 102 -> paginates to page=2, still no runs/jobs or
                // full status.
                let poll3 = calls_for_poll(&all, 3);
                assert_eq!(
                    poll3.len(),
                    3,
                    "pending poll 3 must read identity and two check-runs pages, got: {poll3:?}"
                );
                assert!(poll3[0].starts_with("pr view"), "{poll3:?}");
                assert!(poll3[1].contains(&expected_endpoint), "{poll3:?}");
                assert!(
                    poll3[2].contains(&format!("{expected_endpoint}&page=2")),
                    "{poll3:?}"
                );

                // Poll 4: checks concluded -> re-verifies via full pr view + required + merge.
                let poll4 = calls_for_poll(&all, 4);
                assert!(poll4.iter().any(|c| c.contains("pr view")), "{poll4:?}");
                assert!(
                    poll4
                        .iter()
                        .any(|c| c.contains("isRequired(pullRequestNumber")),
                    "{poll4:?}"
                );
                assert!(
                    poll4.iter().any(|c| c.contains("pulls/42/merge")),
                    "{poll4:?}"
                );

                // No actions/runs or /jobs reads anywhere in the passing wait.
                assert!(
                    !all.iter()
                        .any(|(_, c)| c.contains("actions/runs") || c.contains("/jobs")),
                    "passing wait must make no actions/runs or /jobs reads: {all:?}"
                );
            });
        },
    );
}

#[test]
fn base_checks_pending_wake_uses_single_check_run_read() {
    isolated(
        "landing_transport::pending_check_run::\
         base_checks_pending_wake_uses_single_check_run_read",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, delivery_host) = setup(row, NEW);
                let host = accepted_landing(&fx, delivery_host);
                install_pending_gh(row, &fx.forge);

                let base_tip = git(
                    &fx.repo,
                    &["rev-parse", &format!("refs/remotes/origin/{BASE}")],
                );
                let base_endpoint = format!(
                    "repos/{{owner}}/{{repo}}/commits/{base_tip}/check-runs\
                     ?filter=latest&per_page=100"
                );
                let pr_checks = json!([check_row(
                    1,
                    "Check / Clippy / Test",
                    "completed",
                    Some("failure"),
                )]);

                // 1. Base check queued -> 1 check-runs read on base tip, no actions/runs or /jobs.
                set_poll(&fx.forge, 1);
                write_state(
                    &fx.forge,
                    &json!({
                        "merge_state": "BLOCKED",
                        "pr_checks": pr_checks,
                        "base_check_runs": [
                            check_row(20, "Check / Clippy / Test", "queued", None),
                        ],
                    }),
                );
                assert!(
                    !landing_wait_gate_cleared(
                        &host,
                        &host.context,
                        LandingWaitGate::BaseChecksPending
                    )
                    .unwrap(),
                    "queued base check keeps BaseChecksPending closed"
                );
                let all = logged_calls(&fx.forge);
                let wake1 = calls_for_poll(&all, 1);
                let base_reads: Vec<_> = wake1
                    .iter()
                    .filter(|c| c.contains(&base_endpoint))
                    .collect();
                assert_eq!(
                    base_reads.len(),
                    1,
                    "exactly one base check-runs read: {wake1:?}"
                );
                assert!(
                    !wake1
                        .iter()
                        .any(|c| c.contains("actions/runs") || c.contains("/jobs")),
                    "pending base wake must not call actions/runs or /jobs: {wake1:?}"
                );

                // 2. Stale-head check-runs answer claiming success -> rejected, gate stays closed.
                set_poll(&fx.forge, 2);
                write_state(
                    &fx.forge,
                    &json!({
                        "merge_state": "BLOCKED",
                        "pr_checks": pr_checks,
                        "base_check_runs_head_sha": STALE_SHA,
                        "base_check_runs": [
                            check_row(20, "Check / Clippy / Test", "completed", Some("success")),
                        ],
                    }),
                );
                assert!(
                    !landing_wait_gate_cleared(
                        &host,
                        &host.context,
                        LandingWaitGate::BaseChecksPending
                    )
                    .unwrap(),
                    "stale-head base check-runs answer must not clear BaseChecksPending"
                );
                let all = logged_calls(&fx.forge);
                let wake2 = calls_for_poll(&all, 2);
                assert!(
                    !wake2
                        .iter()
                        .any(|c| c.contains("actions/runs") || c.contains("/jobs")),
                    "stale-head base answer rejects before full jobs read: {wake2:?}"
                );

                // 3. Base check concluded failure -> falls back to ci.commit_jobs and stays closed.
                set_poll(&fx.forge, 3);
                write_state(
                    &fx.forge,
                    &json!({
                        "merge_state": "BLOCKED",
                        "pr_checks": pr_checks,
                        "base_check_runs": [
                            check_row(20, "Check / Clippy / Test", "completed", Some("failure")),
                        ],
                        "base_job": job_row("Check / Clippy / Test", "completed", "failure"),
                    }),
                );
                assert!(
                    !landing_wait_gate_cleared(
                        &host,
                        &host.context,
                        LandingWaitGate::BaseChecksPending
                    )
                    .unwrap(),
                    "failed base check keeps BaseChecksPending closed"
                );
                let all = logged_calls(&fx.forge);
                let wake3 = calls_for_poll(&all, 3);
                assert!(
                    wake3.iter().any(|c| c.contains("actions/runs"))
                        && wake3.iter().any(|c| c.contains("/actions/runs/201/jobs")),
                    "concluded failure falls back to ci.commit_jobs: {wake3:?}"
                );

                // 4. Base check concluded success -> re-verifies push job via ci.commit_jobs.
                set_poll(&fx.forge, 4);
                write_state(
                    &fx.forge,
                    &json!({
                        "merge_state": "BLOCKED",
                        "pr_checks": pr_checks,
                        "base_check_runs": [
                            check_row(20, "Check / Clippy / Test", "completed", Some("success")),
                        ],
                        "base_job": job_row("Check / Clippy / Test", "completed", "success"),
                    }),
                );
                assert!(
                    landing_wait_gate_cleared(
                        &host,
                        &host.context,
                        LandingWaitGate::BaseChecksPending
                    )
                    .unwrap(),
                    "green exact-tip push job clears BaseChecksPending"
                );
                let all = logged_calls(&fx.forge);
                let wake4 = calls_for_poll(&all, 4);
                assert!(
                    wake4.iter().any(|c| c.contains("actions/runs"))
                        && wake4.iter().any(|c| c.contains("/actions/runs/201/jobs")),
                    "final base gate re-verifies via ci.commit_jobs: {wake4:?}"
                );
            });
        },
    );
}

#[test]
fn unsuccessful_required_check_during_pending_wait_falls_back_to_jobs() {
    isolated(
        "landing_transport::pending_check_run::\
         unsuccessful_required_check_during_pending_wait_falls_back_to_jobs",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, delivery_host) = setup(row, NEW);
                // Keep base_tip equal to the accepted base so candidate failure classifies
                // directly without proposing a base-refresh update first.
                git(&fx.repo, &["branch", "-f", BASE, &fx.base_sha]);
                git(&fx.repo, &["push", "--force", "origin", BASE]);
                let mut host = accepted_landing(&fx, delivery_host);
                host.context.owed_hosted_checks = vec!["Check / Clippy / Test".into()];
                install_pending_gh(row, &fx.forge);

                set_poll(&fx.forge, 1);
                write_state(
                    &fx.forge,
                    &json!({
                        "merge_state": "BLOCKED",
                        "pr_checks": [
                            check_row(1, "Check / Clippy / Test", "in_progress", None),
                        ],
                    }),
                );

                let forge = fx.forge.clone();
                let poll_counter = AtomicUsize::new(1);
                let (outcome, waits) = land_with_wait(&host, 300, move |_| {
                    let next = poll_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    set_poll(&forge, next);
                    if next == 2 {
                        write_state(
                            &forge,
                            &json!({
                                "merge_state": "BLOCKED",
                                "pr_checks": [
                                    check_row(1, "Check / Clippy / Test", "in_progress", None),
                                ],
                            }),
                        );
                    } else {
                        write_state(
                            &forge,
                            &json!({
                                "merge_state": "BLOCKED",
                                "pr_checks": [
                                    check_row(
                                        1,
                                        "Check / Clippy / Test",
                                        "completed",
                                        Some("failure"),
                                    ),
                                ],
                                "head_job": job_row(
                                    "Check / Clippy / Test",
                                    "completed",
                                    "failure",
                                ),
                                "base_job": job_row(
                                    "Check / Clippy / Test",
                                    "completed",
                                    "success",
                                ),
                            }),
                        );
                    }
                });

                let all = logged_calls(&fx.forge);
                let error = outcome.expect_err("failed required check must classify and stop");
                assert!(
                    error.to_string().contains("classified `candidate`"),
                    "existing jobs read and candidate classification must run unchanged: {error}"
                );
                assert_eq!(waits, [30, 60]);
                let poll2 = calls_for_poll(&all, 2);
                assert_cheap_poll(&poll2);

                let poll3 = calls_for_poll(&all, 3);
                assert!(
                    poll3.iter().any(|c| c.contains("actions/runs"))
                        && poll3.iter().any(|c| c.contains("/actions/runs/101/jobs"))
                        && poll3.iter().any(|c| c.starts_with("run view")),
                    "poll 3 failure must fall back to runs, jobs, and log read: {poll3:?}"
                );
                assert!(
                    !all.iter().any(|(_, c)| c.contains("pulls/42/merge")),
                    "no merge on failed check: {all:?}"
                );
            });
        },
    );
}

/// A cheap check-runs answer that carries a failed check run absent from the
/// uncached pending-name snapshot ends the cheap poll on that iteration: the
/// next read is the full pull request status, not another cheap wait.
#[test]
fn unlisted_failed_check_run_during_pending_wait_falls_back_to_full_status() {
    const CHECK: &str = "Check / Clippy / Test";
    isolated(
        "landing_transport::pending_check_run::\
         unlisted_failed_check_run_during_pending_wait_falls_back_to_full_status",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, delivery_host) = setup(row, NEW);
                git(&fx.repo, &["branch", "-f", BASE, &fx.base_sha]);
                git(&fx.repo, &["push", "--force", "origin", BASE]);
                let host = accepted_landing(&fx, delivery_host);
                install_pending_gh(row, &fx.forge);

                let pending = json!([check_row(1, "Check / Clippy / Test", "in_progress", None)]);
                set_poll(&fx.forge, 1);
                write_state(
                    &fx.forge,
                    &json!({"merge_state": "PENDING", "pr_checks": pending}),
                );

                let forge = fx.forge.clone();
                let poll_counter = AtomicUsize::new(1);
                let (_outcome, waits) = land_with_wait(&host, 300, move |_| {
                    let next = poll_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    set_poll(&forge, next);
                    if next == 2 {
                        // The status rollup still lists only the pending check
                        // run; the check-runs answer adds a failed one the
                        // snapshot lacks.
                        write_state(
                            &forge,
                            &json!({
                                "merge_state": "PENDING",
                                "pr_checks": pending,
                                "head_check_runs": [
                                    check_row(1, "Check / Clippy / Test", "in_progress", None),
                                    check_row(2, "Docs", "completed", Some("failure")),
                                ],
                            }),
                        );
                    } else {
                        write_state(
                            &forge,
                            &json!({
                                "merge_state": "BLOCKED",
                                "pr_checks": [check_row(1, CHECK, "completed", Some("failure"))],
                                "head_job": job_row(CHECK, "completed", "failure"),
                                "base_job": job_row(CHECK, "completed", "success"),
                            }),
                        );
                    }
                });

                let all = logged_calls(&fx.forge);
                assert!(!waits.is_empty(), "the first status read starts a wait");
                let poll2 = calls_for_poll(&all, 2);
                assert!(
                    poll2.iter().any(|c| c.contains("/check-runs?")),
                    "poll 2 starts on the cheap check-runs read: {poll2:?}"
                );
                assert!(
                    poll2.iter().any(|c| c.starts_with("pr view")),
                    "an unlisted failed check run must end the cheap poll and read full status in the same iteration: {poll2:?}"
                );
                assert!(
                    !all.iter().any(|(_, c)| c.contains("pulls/42/merge")),
                    "no merge on a failed check: {all:?}"
                );
            });
        },
    );
}

#[test]
fn head_change_between_polls_is_not_merged_and_refuses_stale_head() {
    isolated(
        "landing_transport::pending_check_run::\
         head_change_between_polls_is_not_merged_and_refuses_stale_head",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, delivery_host) = setup(row, NEW);
                git(&fx.repo, &["branch", "-f", BASE, &fx.base_sha]);
                git(&fx.repo, &["push", "--force", "origin", BASE]);
                let mut host = accepted_landing(&fx, delivery_host);
                host.context.owed_hosted_checks = vec!["Check / Clippy / Test".into()];
                install_pending_gh(row, &fx.forge);

                set_poll(&fx.forge, 1);
                write_state(
                    &fx.forge,
                    &json!({
                        "merge_state": "BLOCKED",
                        "pr_checks": [
                            check_row(1, "Check / Clippy / Test", "in_progress", None),
                        ],
                    }),
                );

                let forge = fx.forge.clone();
                let new_head = "1111111111111111111111111111111111111111";
                let (outcome, waits) = land_with_wait(&host, 300, move |_| {
                    set_poll(&forge, 2);
                    // Between polls, PR moved to a foreign head while old head's check concluded.
                    write_state(
                        &forge,
                        &json!({
                            "override_head": new_head,
                            "merge_state": "CLEAN",
                            "pr_checks": [
                                check_row(1, "Check / Clippy / Test", "completed", Some("success")),
                            ],
                        }),
                    );
                });

                let error = outcome.expect_err("head change between polls must refuse merge");
                assert!(
                    error.to_string().contains("delivery_evidence_stale")
                        && error.to_string().contains("headRefOid"),
                    "moved head must be refused by pin check: {error}"
                );
                assert_eq!(waits, [30]);
                let all = logged_calls(&fx.forge);
                assert!(
                    !all.iter().any(|(_, c)| c.contains("pulls/42/merge")),
                    "moved head must never be merged: {all:?}"
                );
            });
        },
    );
}

/// A check on the old head that never finishes cannot hide that the pull
/// request merged, closed or changed base: the next poll reads full status
/// without reading the old head's check runs. An identity the provider refuses
/// to answer also goes to the full read, which keeps the landing waiting.
#[test]
fn landing_leaves_the_cheap_poll_when_the_pull_request_moves_under_pending_checks() {
    isolated(
        "landing_transport::pending_check_run::\
         landing_leaves_the_cheap_poll_when_the_pull_request_moves_under_pending_checks",
        |sandbox| {
            for (case, moved, expected) in [
                ("merged", json!({}), Ok("landed")),
                ("closed", json!({"pr_state": "CLOSED"}), Err("closed")),
                (
                    "retargeted",
                    json!({"override_base": "elsewhere"}),
                    Err("baseRefName"),
                ),
                (
                    "identity unread",
                    json!({"identity_error": "GraphQL: Could not resolve to a PullRequest"}),
                    Ok("landed"),
                ),
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, delivery_host) = setup(row, NEW);
                    git(&fx.repo, &["branch", "-f", BASE, &fx.base_sha]);
                    git(&fx.repo, &["push", "--force", "origin", BASE]);
                    let mut host = accepted_landing(&fx, delivery_host);
                    host.context.owed_hosted_checks = vec!["Check / Clippy / Test".into()];
                    install_pending_gh(row, &fx.forge);
                    let state = |merge_state: &str, status: &str, conclusion: Option<&str>| {
                        json!({
                            "merge_state": merge_state,
                            "pr_checks": [
                                check_row(1, "Check / Clippy / Test", status, conclusion),
                            ],
                        })
                    };
                    let pending = state("BLOCKED", "in_progress", None);
                    let passed = state("CLEAN", "completed", Some("success"));
                    set_poll(&fx.forge, 1);
                    write_state(&fx.forge, &pending);

                    let forge = fx.forge.clone();
                    let candidate = fx.candidate.clone();
                    let poll_counter = AtomicUsize::new(1);
                    let (outcome, waits) = land_with_wait(&host, 300, move |_| {
                        let next = poll_counter.fetch_add(1, Ordering::SeqCst) + 1;
                        set_poll(&forge, next);
                        if next > 2 {
                            write_state(&forge, &passed);
                            return;
                        }
                        // The old head's check never concludes.
                        let mut second = pending.clone();
                        for (key, value) in moved.as_object().unwrap() {
                            second[key] = value.clone();
                        }
                        write_state(&forge, &second);
                        if case == "merged" {
                            fs::write(forge.join("merged"), &candidate).unwrap();
                        }
                    });

                    match expected {
                        Ok(phase) => assert_eq!(
                            outcome.unwrap_or_else(|error| panic!("{case}: {error}"))["phase"],
                            phase,
                            "{case}"
                        ),
                        Err(reason) => {
                            let error = outcome.expect_err(case).to_string();
                            assert!(error.contains(reason), "{case}: {error}");
                        }
                    }
                    let polls_twice = case == "identity unread";
                    assert_eq!(waits.len(), if polls_twice { 2 } else { 1 }, "{case}");
                    let all = logged_calls(&fx.forge);
                    let poll2 = calls_for_poll(&all, 2);
                    assert!(
                        poll2
                            .iter()
                            .any(|c| c.starts_with("pr view") && c.contains("mergeStateStatus")),
                        "{case}: poll 2 reads full status: {poll2:?}"
                    );
                    assert!(
                        !poll2.iter().any(|c| c.contains("/check-runs?")),
                        "{case}: poll 2 never trusts the old head's check runs: {poll2:?}"
                    );
                    assert_eq!(
                        all.iter().any(|(_, c)| c.contains("pulls/42/merge")),
                        polls_twice,
                        "{case}: only the pull request that is still open is merged"
                    );
                });
            }
        },
    );
}

#[test]
fn stale_head_check_runs_answer_is_not_accepted_and_never_merges() {
    isolated(
        "landing_transport::pending_check_run::\
         stale_head_check_runs_answer_is_not_accepted_and_never_merges",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, delivery_host) = setup(row, NEW);
                git(&fx.repo, &["branch", "-f", BASE, &fx.base_sha]);
                git(&fx.repo, &["push", "--force", "origin", BASE]);
                let mut host = accepted_landing(&fx, delivery_host);
                host.context.owed_hosted_checks = vec!["Check / Clippy / Test".into()];
                install_pending_gh(row, &fx.forge);

                set_poll(&fx.forge, 1);
                write_state(
                    &fx.forge,
                    &json!({
                        "merge_state": "BLOCKED",
                        "pr_checks": [
                            check_row(1, "Check / Clippy / Test", "in_progress", None),
                        ],
                    }),
                );

                let forge = fx.forge.clone();
                let poll_counter = AtomicUsize::new(1);
                let (outcome, waits) = land_with_wait(&host, 300, move |_| {
                    let next = poll_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    set_poll(&forge, next);
                    if next == 2 {
                        // check-runs returns completed/success, but for a STALE head SHA while
                        // PR status on the real head is still BLOCKED / IN_PROGRESS.
                        write_state(
                            &forge,
                            &json!({
                                "merge_state": "BLOCKED",
                                "check_runs_head_sha": STALE_SHA,
                                "head_check_runs": [
                                    check_row(
                                        1,
                                        "Check / Clippy / Test",
                                        "completed",
                                        Some("success"),
                                    ),
                                ],
                                "pr_checks": [
                                    check_row(1, "Check / Clippy / Test", "in_progress", None),
                                ],
                            }),
                        );
                    } else {
                        // Now the real head concludes cleanly and passes final verification.
                        write_state(
                            &forge,
                            &json!({
                                "merge_state": "CLEAN",
                                "pr_checks": [
                                    check_row(
                                        1,
                                        "Check / Clippy / Test",
                                        "completed",
                                        Some("success"),
                                    ),
                                ],
                            }),
                        );
                    }
                });

                assert_eq!(
                    outcome.expect("lands only after real head concludes cleanly")["phase"],
                    "landed"
                );
                assert_eq!(waits, [30, 60]);

                let all = logged_calls(&fx.forge);
                let poll2 = calls_for_poll(&all, 2);
                assert!(
                    poll2.iter().any(|c| c.contains("/check-runs?"))
                        && poll2.iter().any(|c| c.contains("pr view"))
                        && !poll2.iter().any(|c| c.contains("pulls/42/merge")),
                    "stale-head poll 2 must fall through to pr view and never merge: {poll2:?}"
                );
                let poll3 = calls_for_poll(&all, 3);
                assert!(
                    poll3.iter().any(|c| c.contains("pulls/42/merge")),
                    "merge happens only on poll 3 after final gate verifies real head: {poll3:?}"
                );
            });
        },
    );
}

#[test]
fn lightweight_pending_poll_updates_owed_checks_reported_at_deadline() {
    isolated(
        "landing_transport::pending_check_run::\
         lightweight_pending_poll_updates_owed_checks_reported_at_deadline",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, delivery_host) = setup(row, NEW);
                git(&fx.repo, &["branch", "-f", BASE, &fx.base_sha]);
                git(&fx.repo, &["push", "--force", "origin", BASE]);
                let mut host = accepted_landing(&fx, delivery_host);
                host.context.owed_hosted_checks = vec!["test".into(), "optional".into()];
                install_pending_gh(row, &fx.forge);

                let initial_checks = json!([
                    check_row(1, "test", "completed", Some("success")),
                    check_row(2, "optional", "in_progress", None),
                ]);
                set_poll(&fx.forge, 1);
                write_state(
                    &fx.forge,
                    &json!({
                        "merge_state": "BLOCKED",
                        "pr_checks": initial_checks,
                    }),
                );

                let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_000_000));
                let read_clock = Arc::clone(&clock);
                let tick_clock = Arc::clone(&clock);
                let forge = fx.forge.clone();
                let poll_counter = AtomicUsize::new(1);
                let (outcome, waits) = orbit_engine::test_support::with_prerequisite_clock(
                    move || read_clock.load(Ordering::SeqCst),
                    |_, _| {},
                    || {
                        land_with_wait(&host, 45, move |wait| {
                            tick_clock.fetch_add(
                                u64::try_from(wait.as_millis()).unwrap(),
                                Ordering::SeqCst,
                            );
                            let next = poll_counter.fetch_add(1, Ordering::SeqCst) + 1;
                            set_poll(&forge, next);
                            if next == 2 {
                                // Keep pr_checks stale; only the same-head lightweight
                                // check-runs answer reports test queued and optional passed.
                                write_state(
                                    &forge,
                                    &json!({
                                        "merge_state": "BLOCKED",
                                        "pr_checks": initial_checks,
                                        "head_check_runs": [
                                            check_row(1, "test", "queued", None),
                                            check_row(2, "optional", "completed", Some("success")),
                                        ],
                                    }),
                                );
                            }
                        })
                    },
                );

                let error = outcome.expect_err("exhausted 45s budget stops the landing");
                let message = error.to_string();
                assert_eq!(waits, [30, 15], "default 30s poll then remaining 15s");
                assert!(
                    message.contains("did not reach a merged state within 45s"),
                    "{message}"
                );
                assert!(
                    message.contains("owed hosted checks not yet passed: test)"),
                    "timeout error must name only test: {message}"
                );
                assert!(
                    !message.contains("optional"),
                    "timeout error must not blame passed optional check: {message}"
                );

                let all = logged_calls(&fx.forge);
                let poll2 = calls_for_poll(&all, 2);
                assert_cheap_poll(&poll2);
                assert!(
                    !all.iter().any(|(_, c)| c.contains("pulls/42/merge")),
                    "deadline path must send no merge request: {all:?}"
                );

                let updates = host.updates.lock().unwrap();
                assert_eq!(updates.len(), 1, "single durable Stop update");
                assert_eq!(
                    updates[0].step,
                    HandoffLandingStep::Stop { repairable: false }
                );
                let stop: Value =
                    serde_json::from_str(&updates[0].evidence).expect("valid stop json");
                let reason = stop["reason"]["value"].as_str().unwrap_or_default();
                assert!(
                    reason.contains("did not reach a merged state within 45s"),
                    "{reason}"
                );
                assert!(
                    reason.contains("owed hosted checks not yet passed: test)"),
                    "durable Stop reason must name only test: {reason}"
                );
                assert!(
                    !reason.contains("optional"),
                    "durable Stop reason must not blame passed optional check: {reason}"
                );
                let owner_owed: Vec<&str> = stop["owner_owed"]["items"]
                    .as_array()
                    .expect("owner_owed items")
                    .iter()
                    .filter_map(|item| item["value"].as_str())
                    .collect();
                assert_eq!(
                    owner_owed,
                    vec!["test", "optional"],
                    "structured owner_owed inventory still includes both configured checks"
                );
            });
        },
    );
}

#[test]
fn lightweight_pending_poll_preserves_absent_and_ambiguous_owed_checks() {
    isolated(
        "landing_transport::pending_check_run::\
         lightweight_pending_poll_preserves_absent_and_ambiguous_owed_checks",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, delivery_host) = setup(row, NEW);
                git(&fx.repo, &["branch", "-f", BASE, &fx.base_sha]);
                git(&fx.repo, &["push", "--force", "origin", BASE]);
                let mut host = accepted_landing(&fx, delivery_host);
                host.context.owed_hosted_checks =
                    vec!["legacy".into(), "CI / dup".into(), "optional".into()];
                install_pending_gh(row, &fx.forge);

                let initial_checks = json!([
                    check_row(1, "legacy", "completed", Some("success")),
                    {
                        "id": 2,
                        "name": "dup",
                        "workflow": "CI",
                        "status": "in_progress",
                        "conclusion": null,
                        "required": true,
                    },
                    {
                        "id": 3,
                        "name": "dup",
                        "workflow": "Other",
                        "status": "completed",
                        "conclusion": "success",
                        "required": false,
                    },
                    check_row(4, "optional", "in_progress", None),
                ]);
                set_poll(&fx.forge, 1);
                write_state(
                    &fx.forge,
                    &json!({
                        "merge_state": "BLOCKED",
                        "pr_checks": initial_checks,
                    }),
                );

                let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_000_000));
                let read_clock = Arc::clone(&clock);
                let tick_clock = Arc::clone(&clock);
                let forge = fx.forge.clone();
                let poll_counter = AtomicUsize::new(1);
                let (outcome, waits) = orbit_engine::test_support::with_prerequisite_clock(
                    move || read_clock.load(Ordering::SeqCst),
                    |_, _| {},
                    || {
                        land_with_wait(&host, 45, move |wait| {
                            tick_clock.fetch_add(
                                u64::try_from(wait.as_millis()).unwrap(),
                                Ordering::SeqCst,
                            );
                            let next = poll_counter.fetch_add(1, Ordering::SeqCst) + 1;
                            set_poll(&forge, next);
                            if next == 2 {
                                // legacy is omitted (e.g. a commit status absent from check-runs),
                                // dup is ambiguous across workflows, and optional passed.
                                write_state(
                                    &forge,
                                    &json!({
                                        "merge_state": "BLOCKED",
                                        "pr_checks": initial_checks,
                                        "head_check_runs": [
                                            check_row(2, "dup", "queued", None),
                                            check_row(3, "dup", "completed", Some("success")),
                                            check_row(4, "optional", "completed", Some("success")),
                                        ],
                                    }),
                                );
                            }
                        })
                    },
                );

                let error = outcome.expect_err("exhausted 45s budget stops the landing");
                let message = error.to_string();
                assert_eq!(waits, [30, 15], "default 30s poll then remaining 15s");
                assert!(
                    message.contains("owed hosted checks not yet passed: CI / dup)"),
                    "timeout must keep ambiguous waiting check and clear passed optional: {message}"
                );
                assert!(
                    !message.contains("legacy") && !message.contains("optional"),
                    "timeout must not blame absent passed legacy or passed optional: {message}"
                );

                let all = logged_calls(&fx.forge);
                let poll2 = calls_for_poll(&all, 2);
                assert_cheap_poll(&poll2);
                assert!(
                    !all.iter().any(|(_, c)| c.contains("pulls/42/merge")),
                    "deadline path must send no merge request: {all:?}"
                );

                let updates = host.updates.lock().unwrap();
                let stop: Value =
                    serde_json::from_str(&updates[0].evidence).expect("valid stop json");
                let owner_owed: Vec<&str> = stop["owner_owed"]["items"]
                    .as_array()
                    .expect("owner_owed items")
                    .iter()
                    .filter_map(|item| item["value"].as_str())
                    .collect();
                assert_eq!(
                    owner_owed,
                    vec!["legacy", "CI / dup", "optional"],
                    "structured owner_owed inventory still includes every configured check"
                );
            });
        },
    );
}

#[test]
fn lightweight_pending_poll_updates_workflow_qualified_slash_owed_check() {
    isolated(
        "landing_transport::pending_check_run::\
         lightweight_pending_poll_updates_workflow_qualified_slash_owed_check",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, delivery_host) = setup(row, NEW);
                git(&fx.repo, &["branch", "-f", BASE, &fx.base_sha]);
                git(&fx.repo, &["push", "--force", "origin", BASE]);
                let mut host = accepted_landing(&fx, delivery_host);
                host.context.owed_hosted_checks =
                    vec!["CI / Check / Clippy / Test".into(), "optional".into()];
                install_pending_gh(row, &fx.forge);

                let initial_checks = json!([
                    {
                        "id": 1,
                        "name": "Check / Clippy / Test",
                        "workflow": "CI",
                        "status": "completed",
                        "conclusion": "success",
                        "required": true,
                    },
                    check_row(2, "optional", "in_progress", None),
                ]);
                set_poll(&fx.forge, 1);
                write_state(
                    &fx.forge,
                    &json!({
                        "merge_state": "BLOCKED",
                        "pr_checks": initial_checks,
                    }),
                );

                let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_000_000));
                let read_clock = Arc::clone(&clock);
                let tick_clock = Arc::clone(&clock);
                let forge = fx.forge.clone();
                let poll_counter = AtomicUsize::new(1);
                let (outcome, waits) = orbit_engine::test_support::with_prerequisite_clock(
                    move || read_clock.load(Ordering::SeqCst),
                    |_, _| {},
                    || {
                        land_with_wait(&host, 45, move |wait| {
                            tick_clock.fetch_add(
                                u64::try_from(wait.as_millis()).unwrap(),
                                Ordering::SeqCst,
                            );
                            let next = poll_counter.fetch_add(1, Ordering::SeqCst) + 1;
                            set_poll(&forge, next);
                            if next == 2 {
                                // Keep pr_checks stale; the same-head lightweight check-runs
                                // response carries bare job names without workflow prefixes.
                                write_state(
                                    &forge,
                                    &json!({
                                        "merge_state": "BLOCKED",
                                        "pr_checks": initial_checks,
                                        "head_check_runs": [
                                            check_row(1, "Check / Clippy / Test", "queued", None),
                                            check_row(2, "optional", "completed", Some("success")),
                                        ],
                                    }),
                                );
                            }
                        })
                    },
                );

                let error = outcome.expect_err("exhausted 45s budget stops the landing");
                let message = error.to_string();
                assert_eq!(waits, [30, 15], "default 30s poll then remaining 15s");
                assert!(
                    message.contains("did not reach a merged state within 45s"),
                    "{message}"
                );
                assert!(
                    message
                        .contains("owed hosted checks not yet passed: CI / Check / Clippy / Test)"),
                    "timeout error must name only CI / Check / Clippy / Test: {message}"
                );
                assert!(
                    !message.contains("optional"),
                    "timeout error must not blame passed optional check: {message}"
                );

                let all = logged_calls(&fx.forge);
                let poll2 = calls_for_poll(&all, 2);
                assert_cheap_poll(&poll2);
                assert!(
                    !all.iter().any(|(_, c)| c.contains("pulls/42/merge")),
                    "deadline path must send no merge request: {all:?}"
                );

                let updates = host.updates.lock().unwrap();
                assert_eq!(updates.len(), 1, "single durable Stop update");
                assert_eq!(
                    updates[0].step,
                    HandoffLandingStep::Stop { repairable: false }
                );
                let stop: Value =
                    serde_json::from_str(&updates[0].evidence).expect("valid stop json");
                let reason = stop["reason"]["value"].as_str().unwrap_or_default();
                assert!(
                    reason.contains("did not reach a merged state within 45s"),
                    "{reason}"
                );
                assert!(
                    reason
                        .contains("owed hosted checks not yet passed: CI / Check / Clippy / Test)"),
                    "durable Stop reason must name only CI / Check / Clippy / Test: {reason}"
                );
                assert!(
                    !reason.contains("optional"),
                    "durable Stop reason must not blame passed optional check: {reason}"
                );
                let owner_owed: Vec<&str> = stop["owner_owed"]["items"]
                    .as_array()
                    .expect("owner_owed items")
                    .iter()
                    .filter_map(|item| item["value"].as_str())
                    .collect();
                assert_eq!(
                    owner_owed,
                    vec!["CI / Check / Clippy / Test", "optional"],
                    "structured owner_owed inventory still includes every configured check"
                );
            });
        },
    );
}

#[test]
fn lightweight_pending_poll_preserves_absent_slash_owed_check_beside_trailing_match() {
    isolated(
        "landing_transport::pending_check_run::\
         lightweight_pending_poll_preserves_absent_slash_owed_check_beside_trailing_match",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, delivery_host) = setup(row, NEW);
                git(&fx.repo, &["branch", "-f", BASE, &fx.base_sha]);
                git(&fx.repo, &["push", "--force", "origin", BASE]);
                let mut host = accepted_landing(&fx, delivery_host);
                host.context.owed_hosted_checks =
                    vec!["Check / Clippy / Test".into(), "optional".into()];
                install_pending_gh(row, &fx.forge);

                let initial_checks = json!([
                    {
                        "id": 1,
                        "name": "Test",
                        "workflow": "Other",
                        "status": "completed",
                        "conclusion": "success",
                        "required": false,
                    },
                    check_row(2, "optional", "in_progress", None),
                ]);
                set_poll(&fx.forge, 1);
                write_state(
                    &fx.forge,
                    &json!({
                        "merge_state": "BLOCKED",
                        "pr_checks": initial_checks,
                    }),
                );

                let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_000_000));
                let read_clock = Arc::clone(&clock);
                let tick_clock = Arc::clone(&clock);
                let forge = fx.forge.clone();
                let poll_counter = AtomicUsize::new(1);
                let (outcome, waits) = orbit_engine::test_support::with_prerequisite_clock(
                    move || read_clock.load(Ordering::SeqCst),
                    |_, _| {},
                    || {
                        land_with_wait(&host, 45, move |wait| {
                            tick_clock.fetch_add(
                                u64::try_from(wait.as_millis()).unwrap(),
                                Ordering::SeqCst,
                            );
                            let next = poll_counter.fetch_add(1, Ordering::SeqCst) + 1;
                            set_poll(&forge, next);
                            if next == 2 {
                                // Same runs on lightweight poll: unrelated "Test" succeeded,
                                // bare owed "Check / Clippy / Test" is still absent, and
                                // "optional" stays in progress.
                                write_state(
                                    &forge,
                                    &json!({
                                        "merge_state": "BLOCKED",
                                        "pr_checks": initial_checks,
                                        "head_check_runs": [
                                            {
                                                "id": 1,
                                                "name": "Test",
                                                "status": "completed",
                                                "conclusion": "success",
                                                "required": false,
                                            },
                                            check_row(2, "optional", "in_progress", None),
                                        ],
                                    }),
                                );
                            }
                        })
                    },
                );

                let error = outcome.expect_err("exhausted 45s budget stops the landing");
                let message = error.to_string();
                assert_eq!(waits, [30, 15], "default 30s poll then remaining 15s");
                assert!(
                    message.contains("did not reach a merged state within 45s"),
                    "{message}"
                );
                assert!(
                    message.contains(
                        "owed hosted checks not yet passed: Check / Clippy / Test, optional)"
                    ),
                    "timeout error must keep absent Check / Clippy / Test and pending optional: {message}"
                );

                let all = logged_calls(&fx.forge);
                let poll2 = calls_for_poll(&all, 2);
                assert_cheap_poll(&poll2);
                assert!(
                    !all.iter().any(|(_, c)| c.contains("pulls/42/merge")),
                    "deadline path must send no merge request: {all:?}"
                );

                let updates = host.updates.lock().unwrap();
                assert_eq!(updates.len(), 1, "single durable Stop update");
                assert_eq!(
                    updates[0].step,
                    HandoffLandingStep::Stop { repairable: false }
                );
                let stop: Value =
                    serde_json::from_str(&updates[0].evidence).expect("valid stop json");
                let reason = stop["reason"]["value"].as_str().unwrap_or_default();
                assert!(
                    reason.contains("did not reach a merged state within 45s"),
                    "{reason}"
                );
                assert!(
                    reason.contains(
                        "owed hosted checks not yet passed: Check / Clippy / Test, optional)"
                    ),
                    "durable Stop reason must keep absent Check / Clippy / Test and pending optional: {reason}"
                );
                let owner_owed: Vec<&str> = stop["owner_owed"]["items"]
                    .as_array()
                    .expect("owner_owed items")
                    .iter()
                    .filter_map(|item| item["value"].as_str())
                    .collect();
                assert_eq!(
                    owner_owed,
                    vec!["Check / Clippy / Test", "optional"],
                    "structured owner_owed inventory still includes every configured check"
                );
            });
        },
    );
}
