//! Completion conflict recovery: stopped rebases, certified recoveries and same-job retries.

use super::*;

/// Copy the certified source checkpoint and authenticate the same-job retry
/// ancestry, as the owner's checkpoint resume does.
pub(super) fn completion_retry_input(
    host: &DeliveryHost,
    input: &Value,
    source: &str,
    retry: &str,
) -> Value {
    for (run, parent, state) in [(source, None, "held"), (retry, Some(source), "running")] {
        locked(&host.runs).entry(run.into()).or_insert_with(|| {
            serde_json::from_value(json!({
                "run_id": run, "job_id": "task_pr_pipeline", "attempt": 1, "state": state,
                "scheduled_at": Utc::now(), "created_at": Utc::now(), "retry_source_run_id": parent,
            }))
            .unwrap()
        });
    }
    let mut state = host.read_run_state(source).unwrap().unwrap();
    state.run_id = retry.into();
    locked(&host.run_states).insert(retry.into(), state);
    let mut resumed = input.clone();
    resumed["run_id"] = json!(retry);
    resumed
}

/// [`Fixture::complete_ungated_input`] as the dispatcher hands it to the completion step.
pub(super) fn completion_with_step(fx: &Fixture) -> Value {
    let mut input = fx.complete_ungated_input();
    input["step_id"] = json!(COMPLETE_STEP);
    input
}

pub(super) fn completion_conflict(outcome: Res<Value>) -> RecoverableVcsConflict {
    match outcome {
        Err(OrbitError::RecoverableVcsConflict(conflict)) => *conflict,
        other => panic!("expected a recoverable completion conflict, got {other:?}"),
    }
}

/// Resolve completion's stopped rebase with `resolution` and certify it the way conflict recovery's
/// host continuation does, returning the recovered HEAD.
pub(super) fn recover_completion(
    fx: &Fixture,
    host: &DeliveryHost,
    conflict: &RecoverableVcsConflict,
    res: &str,
) -> String {
    recover_completion_in_run(fx, host, conflict, res, RUN_ID)
}

pub(super) fn recover_completion_in_run(
    fx: &Fixture,
    host: &DeliveryHost,
    conflict: &RecoverableVcsConflict,
    resolution: &str,
    run_id: &str,
) -> String {
    fs::write(fx.repo.join(FEATURE), resolution).unwrap();
    fx.git(&["add", FEATURE]);
    fx.git(&["-c", "core.editor=true", "rebase", "--continue"]);
    let head = fx.head();
    let attempt = host
        .begin_rebase_recovery_attempt(
            run_id,
            COMPLETE_STEP,
            &RebaseRecoveryAttemptScope {
                workspace_path: path_str(&fx.repo).into(),
                head_sha_before: fx.candidate.clone(),
                target_base_sha: conflict.target_base_sha.clone(),
            },
        )
        .unwrap();
    host.checkpoint_rebase_recovery(
        run_id,
        COMPLETE_STEP,
        &json!({
            "run_id": run_id, "step_id": COMPLETE_STEP, "task_ids": [TASK_ID],
            "workspace_path": fx.repo, "head": BRANCH, "head_sha_before": fx.candidate,
            "original_base_sha": conflict.original_base_sha,
            "base_ref": format!("refs/heads/{BASE}"),
            "target_base_sha": conflict.target_base_sha, "base_sha": conflict.target_base_sha,
            "remote_sha_before": fx.candidate, "head_sha": head,
            "companion_paths": [], "rewritten": true, "recovery_attempt": attempt,
        }),
    )
    .unwrap();
    head
}

/// A file of the checkout's stopped rebase.
pub(super) fn rebase_state(checkout: &Path, name: &str) -> String {
    let path = git(
        checkout,
        &["rev-parse", "--git-path", &format!("rebase-merge/{name}")],
    );
    fs::read_to_string(checkout.join(path))
        .unwrap()
        .trim()
        .to_string()
}

pub(super) fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> bool {
    crate::git_test_support::command()
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .current_dir(repo)
        .status()
        .unwrap()
        .success()
}
