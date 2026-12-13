//! The final-recovery applier: every non-`resume` decision, and the checks
//! that keep an agent's proposal from overriding the base branch, the requeue
//! bound, or a human.

mod wait;

use orbit_core::app::task;
use orbit_core::app::task::{
    FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest, FinalRecoveryRequeueBound,
};
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::OrbitRuntime;
use orbit_types::task::{Task, TaskStatus};
use serde_json::{Value, json};
use std::path::Path;

use self::wait::{
    base_wait_uses_only_cached_checks_for_admission,
    dependency_wait_releases_when_the_blocking_task_is_done,
    expired_wait_raises_one_reversible_request_with_its_history,
    provider_wait_holds_on_a_live_host_usage_limit_until_it_clears,
    provider_wait_releases_once_the_usage_limit_reset_has_passed,
    provider_wait_reuses_the_named_provider_hold,
    requested_act_and_code_refusals_record_the_required_authority,
};
use super::task_support::test_runtime;
use crate::git_test_support::run as run_git;

const RUN_ID: &str = "jrun-20261004-1200-t1";

/// A repository whose `main` holds one commit and whose `side` branch holds
/// one more that never reached `main`. Returns `(on_main, off_main)`.
fn repository(path: &Path) -> (String, String) {
    let git = |args: &[&str]| {
        let output = run_git(path, args).expect("run git");
        assert!(output.success, "git {args:?}: {}", output.stderr);
        output.stdout.trim().to_string()
    };
    let commit = |message: &str| {
        git(&[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@orbit.invalid",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            message,
        ]);
        git(&["rev-parse", "HEAD"])
    };
    git(&["init", "-q", "-b", "main"]);
    let on_main = commit("delivered on main");
    git(&["checkout", "-q", "-b", "side"]);
    let off_main = commit("never merged");
    git(&["checkout", "-q", "main"]);
    (on_main, off_main)
}

/// A local checkout with a bare origin whose tracking ref can be left stale
/// while the remote advances.
fn bare_remote_repository(path: &Path) -> (std::path::PathBuf, String, String) {
    let remote = path.join("origin.git");
    let repo = path.join("checkout");
    std::fs::create_dir_all(path).expect("create fixture root");
    std::fs::create_dir_all(&repo).expect("create checkout");
    let git = |cwd: &Path, args: &[&str]| {
        let output = crate::git_test_support::command()
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("run fixture git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(path, &["init", "-q", "--bare", "origin.git"]);
    git(&repo, &["init", "-q", "-b", "agent-main"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@orbit.invalid",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "initial remote commit",
        ],
    );
    let remote_path = remote.to_string_lossy().into_owned();
    git(&repo, &["remote", "add", "origin", &remote_path]);
    git(&repo, &["push", "--quiet", "origin", "agent-main"]);
    git(
        &repo,
        &[
            "fetch",
            "--quiet",
            "origin",
            "+refs/heads/agent-main:refs/remotes/origin/agent-main",
        ],
    );
    let fetched = git(&repo, &["rev-parse", "refs/remotes/origin/agent-main"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@orbit.invalid",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "landed after the last fetch",
        ],
    );
    let evidence = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["push", "--quiet", "origin", "agent-main"]);
    git(
        &repo,
        &["update-ref", "refs/remotes/origin/agent-main", &fetched],
    );
    (repo, fetched, evidence)
}

fn fixture_git(path: &Path, args: &[&str]) -> String {
    let output = crate::git_test_support::command()
        .args(args)
        .current_dir(path)
        .output()
        .expect("run fixture git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// An in-progress task, as a failed run leaves it.
fn failed_task(runtime: &OrbitRuntime, title: &str) -> Task {
    let task = task::add_task(
        runtime.run(),
        TaskAddParams {
            title: title.to_string(),
            description: "Exercise the final-recovery applier.".to_string(),
            acceptance_criteria: vec!["The decision is applied exactly once.".to_string()],
            plan: "1) implement 2) validate".to_string(),
            ..Default::default()
        },
    )
    .expect("add task");
    task::force_update_task_with_identity(
        runtime.run(),
        &task.id,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("start task")
}

fn request(
    runtime: &OrbitRuntime,
    task: &Task,
    repo: &Path,
    completion: FinalRecoveryCompletion,
) -> FinalRecoveryRequest {
    FinalRecoveryRequest {
        task_id: task.id.clone(),
        run_id: RUN_ID.to_string(),
        observed: task::final_recovery_revision(runtime.stored(), task).expect("observe task"),
        repo_root: repo.to_path_buf(),
        base_ref: "main".to_string(),
        completion,
        requeue_bound: FinalRecoveryRequeueBound::default(),
    }
}

fn apply(
    runtime: &OrbitRuntime,
    request: &FinalRecoveryRequest,
    output: Value,
) -> FinalRecoveryOutcome {
    task::apply_final_recovery(runtime.run(), request, Some(&output)).expect("apply decision")
}

/// The one comment the applier wrote for this run's decision.
fn decision_comment(runtime: &OrbitRuntime, task_id: &str) -> String {
    let comments = task::get_task_comments(runtime.stored(), task_id)
        .expect("read comments")
        .into_iter()
        .filter(|comment| comment.message.contains(&format!("run_id={RUN_ID}")))
        .collect::<Vec<_>>();
    assert_eq!(comments.len(), 1, "exactly one decision comment per apply");
    comments[0].message.clone()
}

/// The persisted task row with its comments and history, read straight from
/// the store. Two snapshots compare equal only when none of the three changed.
fn persisted_snapshot(runtime: &OrbitRuntime, task_id: &str) -> Value {
    json!({
        "task": task::get_task(runtime.stored(), task_id).expect("read task"),
        "comments": task::get_task_comments(runtime.stored(), task_id).expect("read comments"),
        "history": task::get_task_history(runtime.stored(), task_id).expect("read history"),
    })
}

fn status(runtime: &OrbitRuntime, task_id: &str) -> TaskStatus {
    task::get_task(runtime.stored(), task_id)
        .expect("read task")
        .status
}

fn complete_no_diff_completes_only_on_a_commit_reachable_from_base() {
    let (root, runtime) = test_runtime();
    let repo = root.path().join("repo");
    let (on_main, off_main) = repository(&repo);

    let done = failed_task(&runtime, "Already landed, done authority");
    let outcome = apply(
        &runtime,
        &request(&runtime, &done, &repo, FinalRecoveryCompletion::Done),
        json!({"decision": "complete_no_diff", "evidence_commit": &on_main[..12], "rationale": "landed in main"}),
    );
    assert_eq!(
        outcome,
        FinalRecoveryOutcome::Completed {
            status: TaskStatus::Done,
            evidence_commit: on_main.clone(),
        }
    );
    let completed = task::get_task(runtime.stored(), &done.id).expect("read task");
    assert_eq!(completed.status, TaskStatus::Done);
    assert!(
        !completed.execution_summary.trim().is_empty(),
        "done needs a summary, so the applier supplies one naming the covering commit"
    );
    assert!(decision_comment(&runtime, &done.id).contains("decision=complete_no_diff"));

    let review = failed_task(&runtime, "Already landed, review authority");
    let outcome = apply(
        &runtime,
        &request(&runtime, &review, &repo, FinalRecoveryCompletion::Review),
        json!({"decision": "complete_no_diff", "evidence_commit": on_main, "rationale": "landed"}),
    );
    assert!(matches!(
        outcome,
        FinalRecoveryOutcome::Completed {
            status: TaskStatus::Review,
            ..
        }
    ));
    assert_eq!(status(&runtime, &review.id), TaskStatus::Review);

    for (title, commit) in [
        ("Unmerged covering commit", off_main),
        ("Unknown covering commit", "abcdef0123456789".to_string()),
    ] {
        let task = failed_task(&runtime, title);
        let outcome = apply(
            &runtime,
            &request(&runtime, &task, &repo, FinalRecoveryCompletion::Done),
            json!({"decision": "complete_no_diff", "evidence_commit": commit, "rationale": "trust me"}),
        );
        let FinalRecoveryOutcome::Escalated {
            reason: Some(reason),
        } = outcome
        else {
            panic!("an unverified covering commit must escalate, got {outcome:?}");
        };
        assert!(reason.contains("complete_no_diff refused"), "{reason}");
        assert_eq!(
            status(&runtime, &task.id),
            TaskStatus::Blocked,
            "{title}: never completed on an unverified commit"
        );
    }
}

fn complete_no_diff_refreshes_a_stale_remote_tracking_ref_once_before_refusing() {
    let (root, runtime) = test_runtime();
    let (repo, fetched, evidence) = bare_remote_repository(&root.path().join("remote-case"));
    assert_eq!(
        fixture_git(&repo, &["rev-parse", "refs/remotes/origin/agent-main"]),
        fetched,
        "the local tracking ref must retain the pre-push snapshot"
    );

    let task = failed_task(&runtime, "Refresh the stale remote tracking ref");
    let mut decision_request = request(&runtime, &task, &repo, FinalRecoveryCompletion::Done);
    decision_request.base_ref = "origin/agent-main".to_string();
    let outcome = apply(
        &runtime,
        &decision_request,
        json!({"decision": "complete_no_diff", "evidence_commit": &evidence[..12], "rationale": "landed remotely"}),
    );
    assert_eq!(
        outcome,
        FinalRecoveryOutcome::Completed {
            status: TaskStatus::Done,
            evidence_commit: evidence.clone(),
        }
    );
    assert_eq!(
        fixture_git(&repo, &["rev-parse", "refs/remotes/origin/agent-main"]),
        evidence,
        "the refresh fetch updates the exact remote-tracking ref"
    );

    fixture_git(
        &repo,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@orbit.invalid",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "not pushed to the remote",
        ],
    );
    let off_remote = fixture_git(&repo, &["rev-parse", "HEAD"]);
    let task = failed_task(&runtime, "Refuse a commit absent from the remote");
    let mut decision_request = request(&runtime, &task, &repo, FinalRecoveryCompletion::Done);
    decision_request.base_ref = "origin/agent-main".to_string();
    let outcome = apply(
        &runtime,
        &decision_request,
        json!({"decision": "complete_no_diff", "evidence_commit": off_remote, "rationale": "not on the remote"}),
    );
    let FinalRecoveryOutcome::Escalated {
        reason: Some(reason),
    } = outcome
    else {
        panic!("an unpushed commit must still escalate, got {outcome:?}");
    };
    assert!(reason.contains("was refreshed by one fetch"), "{reason}");
    assert_eq!(status(&runtime, &task.id), TaskStatus::Blocked);
}

fn reject_archive_and_escalate_record_the_decision_with_the_run_id() {
    let (root, runtime) = test_runtime();
    let repo = root.path();
    for (output, expected_outcome, expected_status) in [
        (
            json!({"decision": "reject", "reason": "contradicts AGENTS.md", "evidence": "rule 3"}),
            FinalRecoveryOutcome::Rejected,
            TaskStatus::Rejected,
        ),
        (
            json!({"decision": "archive", "reason": "superseded by a landed task"}),
            FinalRecoveryOutcome::Archived,
            TaskStatus::Archived,
        ),
        (
            json!({"decision": "escalate", "diagnosis": "provider 403", "human_action": "grant repo access"}),
            FinalRecoveryOutcome::Escalated { reason: None },
            TaskStatus::Blocked,
        ),
    ] {
        let kind = output["decision"].as_str().expect("decision").to_string();
        let task = failed_task(&runtime, &kind);
        let outcome = apply(
            &runtime,
            &request(&runtime, &task, repo, FinalRecoveryCompletion::Done),
            output,
        );
        assert_eq!(outcome, expected_outcome, "{kind}");
        assert_eq!(status(&runtime, &task.id), expected_status, "{kind}");
        assert!(
            decision_comment(&runtime, &task.id).contains(&format!("decision={kind}")),
            "{kind}"
        );
    }
}

fn requeue_returns_to_backlog_until_the_window_bound_then_escalates() {
    let (root, runtime) = test_runtime();
    let task = failed_task(&runtime, "Flaky environment");
    let requeue = json!({"decision": "requeue", "reason": "bwrap now resolves"});

    // Each failure is its own run; the applier applies a run's decision once.
    let run = |attempt: usize, current: &Task| FinalRecoveryRequest {
        run_id: format!("{RUN_ID}-{attempt}"),
        ..request(
            &runtime,
            current,
            root.path(),
            FinalRecoveryCompletion::Done,
        )
    };
    let bound = FinalRecoveryRequeueBound::default().max_requeues;
    for attempt in 1..=bound {
        let current = task::get_task(runtime.stored(), &task.id).expect("read task");
        let output = if attempt == 1 {
            json!({"decision": "requeue", "reason": "Base is red.", "after": "base_green"})
        } else {
            requeue.clone()
        };
        let outcome = apply(&runtime, &run(attempt, &current), output);
        assert_eq!(outcome, FinalRecoveryOutcome::Requeued, "requeue {attempt}");
        assert_eq!(status(&runtime, &task.id), TaskStatus::Backlog);
        // The next run takes the task again and fails again.
        task::force_update_task_with_identity(
            runtime.run(),
            &task.id,
            TaskUpdateParams {
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
            None,
            None,
        )
        .expect("restart task");
    }

    let current = task::get_task(runtime.stored(), &task.id).expect("read task");
    let outcome = apply(&runtime, &run(bound + 1, &current), requeue);
    let FinalRecoveryOutcome::Escalated {
        reason: Some(reason),
    } = outcome
    else {
        panic!("a requeue past the bound must escalate, got {outcome:?}");
    };
    assert!(reason.contains("requeue refused"), "{reason}");
    assert_eq!(status(&runtime, &task.id), TaskStatus::Blocked);
    let requests = task::get_task_decision_requests(runtime.run(), &task.id).unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].act,
        Some(orbit_types::workflow::FinalRecoveryAct::Reversible)
    );
    assert!(
        requests[0]
            .wait_history
            .iter()
            .any(|entry| entry.contains("Base is red."))
    );
}

fn a_task_changed_after_the_failure_or_already_settled_is_refused() {
    let (root, runtime) = test_runtime();
    let task = failed_task(&runtime, "Operator stepped in");
    let observed = request(&runtime, &task, root.path(), FinalRecoveryCompletion::Done);
    task::update_task_with_identity(
        runtime.run(),
        &task.id,
        TaskUpdateParams {
            comment: Some("Withdrawn: do not retry this.".to_string()),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("operator comments after the failure");

    let outcome = apply(
        &runtime,
        &observed,
        json!({"decision": "requeue", "reason": "looks environmental"}),
    );
    let FinalRecoveryOutcome::Refused { reason } = outcome else {
        panic!("a human change must win, got {outcome:?}");
    };
    assert!(reason.contains("changed after the failure"), "{reason}");
    assert_eq!(status(&runtime, &task.id), TaskStatus::InProgress);
    assert!(decision_comment(&runtime, &task.id).contains("outcome=refused"));

    let settled = failed_task(&runtime, "Already archived");
    task::force_update_task_with_identity(
        runtime.run(),
        &settled.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Archived),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("archive task");
    let archived = task::get_task(runtime.stored(), &settled.id).expect("read task");
    let outcome = apply(
        &runtime,
        &request(
            &runtime,
            &archived,
            root.path(),
            FinalRecoveryCompletion::Done,
        ),
        json!({"decision": "requeue", "reason": "retry"}),
    );
    assert!(
        matches!(outcome, FinalRecoveryOutcome::Refused { .. }),
        "settled work is never reopened, got {outcome:?}"
    );
    assert_eq!(status(&runtime, &settled.id), TaskStatus::Archived);
}

fn malformed_output_escalates_and_resume_writes_nothing() {
    let (root, runtime) = test_runtime();
    for (label, output) in [
        ("missing field", Some(json!({"decision": "archive"}))),
        (
            "empty field",
            Some(json!({"decision": "archive", "reason": "  "})),
        ),
        (
            "unknown decision",
            Some(json!({"decision": "retry", "reason": "x"})),
        ),
        (
            "unknown field",
            Some(json!({"decision": "archive", "reason": "x", "force": true})),
        ),
        (
            "non-hex commit",
            Some(
                json!({"decision": "complete_no_diff", "evidence_commit": "--all", "rationale": "x"}),
            ),
        ),
        ("no result", None),
    ] {
        let task = failed_task(&runtime, label);
        let outcome = task::apply_final_recovery(
            runtime.run(),
            &request(&runtime, &task, root.path(), FinalRecoveryCompletion::Done),
            output.as_ref(),
        )
        .expect("apply malformed output");
        assert_eq!(
            outcome,
            FinalRecoveryOutcome::Escalated { reason: None },
            "{label}"
        );
        assert_eq!(status(&runtime, &task.id), TaskStatus::Blocked, "{label}");
        assert!(
            decision_comment(&runtime, &task.id).contains("malformed decision"),
            "{label}"
        );
    }

    let task = failed_task(&runtime, "Repaired worktree");
    let before = persisted_snapshot(&runtime, &task.id);
    let outcome = apply(
        &runtime,
        &request(&runtime, &task, root.path(), FinalRecoveryCompletion::Done),
        json!({"decision": "resume", "step_id": "commit", "rationale": "conflict resolved"}),
    );
    assert_eq!(
        outcome,
        FinalRecoveryOutcome::Resume {
            step_id: "commit".to_string()
        }
    );
    // The snapshot is taken before the action, so a write the digest filters
    // out (a comment, a history row) still shows as a difference.
    assert_eq!(
        persisted_snapshot(&runtime, &task.id),
        before,
        "resume is the engine's to apply; the applier writes no task, comment or history"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    complete_no_diff_completes_only_on_a_commit_reachable_from_base_scenarios,
    complete_no_diff_completes_only_on_a_commit_reachable_from_base,
    complete_no_diff_refreshes_a_stale_remote_tracking_ref_once_before_refusing,
    reject_archive_and_escalate_record_the_decision_with_the_run_id,
    requeue_returns_to_backlog_until_the_window_bound_then_escalates,
    a_task_changed_after_the_failure_or_already_settled_is_refused,
    malformed_output_escalates_and_resume_writes_nothing
);

crate::scenario_table!(
    final_recovery_wait_scenarios,
    dependency_wait_releases_when_the_blocking_task_is_done,
    provider_wait_holds_on_a_live_host_usage_limit_until_it_clears,
    provider_wait_releases_once_the_usage_limit_reset_has_passed,
    provider_wait_reuses_the_named_provider_hold,
    base_wait_uses_only_cached_checks_for_admission,
    expired_wait_raises_one_reversible_request_with_its_history,
    requested_act_and_code_refusals_record_the_required_authority,
);
