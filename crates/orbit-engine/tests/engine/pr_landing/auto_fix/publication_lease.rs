//! [ORB-33115] The push lease of a check repair published over a source-repair
//! binding: this run's own published head leases it, nothing else does.

use orbit_types::workflow::{
    JobRunState, PipelineState, SourceRepairBinding, TASK_PR_PIPELINE_JOB,
};

use super::*;

/// The run's own successful `push` checkpoint, as the shipped pipeline records it.
fn record_push(host: &DeliveryHost, run: &str, branch: &str, local_sha: &str) {
    let published = json!({"phase": "push", "branch": branch, "local_sha": local_sha});
    let mut state = PipelineState::new(run.into(), TASK_PR_PIPELINE_JOB.into(), json!({}));
    state.pipeline = json!({"push": published});
    state.step_outputs.insert(0, published);
    state.step_states.insert(0, JobRunState::Success);
    host.run_states.lock().unwrap().insert(RUN_ID.into(), state);
}

/// A run that adopted `adopted` as its published head, bound to the open PR.
fn bind_adopted_head(fx: &Fixture, host: &DeliveryHost, adopted: &str) {
    let text = |value: &str| value.to_string();
    *host.publication_binding.lock().unwrap() = Some(SourceRepairBinding {
        schema_version: 1,
        workspace_id: text("workspace"),
        task_id: text(TASK_ID),
        source_run_id: text("jrun-source"),
        machine_id: text("machine"),
        source_digest: text("source"),
        task_digest: text("task"),
        repository: text("orbit/test"),
        remote_url: fx.git(&["config", "--get", "remote.origin.url"]),
        branch: text(BRANCH),
        pull_request: text(PR_NUMBER),
        pull_request_url: text("https://github.com/orbit/test/pull/42"),
        head_sha: text(adopted),
        base_sha: fx.base_sha.clone(),
        base_branch: text(BASE),
        superseded: None,
        checkpoint_owner: None,
        candidate_head_sha: None,
        candidate_ref: None,
        retained_patch: None,
        base_only_merge: None,
    });
}

/// The run adopted `base_sha` (head D), published `candidate` (head P) itself,
/// and then committed a validated check repair on P.
fn repair_on_published_head(row: &std::path::Path) -> (Fixture, DeliveryHost, String) {
    let (fx, host) = auto_fix_resume_fixture(row);
    bind_adopted_head(&fx, &host, &fx.base_sha);
    record_push(&host, RUN_ID, BRANCH, &fx.candidate);
    fs::write(fx.repo.join("repair.txt"), "repair\n").unwrap();
    git(&fx.repo, &["add", "repair.txt"]);
    git(&fx.repo, &["commit", "-m", "check repair"]);
    let repair = fx.head();
    host.require_commands(&["test -f repair.txt"]);
    fx.script_checks(&["success"]);
    (fx, host, repair)
}

fn assert_lease_refused(error: &OrbitError, case: &str) {
    assert!(
        error.to_string().contains("push_lease_lost"),
        "{case}: {error}"
    );
}

#[test]
fn check_repair_publishes_over_the_runs_own_published_head() {
    auto_fix_table(
        "auto_fix::publication_lease::check_repair_publishes_over_the_runs_own_published_head",
        "published adopted_head",
        |case, row| {
            let (fx, host, repair) = repair_on_published_head(row);
            if case == "adopted_head" {
                // No publication in this run: the adopted head is the lease,
                // exactly as before.
                host.run_states.lock().unwrap().clear();
                bind_adopted_head(&fx, &host, &fx.candidate);
            }
            action(&host, "pr_complete", &auto_fix_input(&fx)).expect(case);
            assert_eq!(fx.remote_tip(BRANCH), repair, "{case}");
            let pushes = repair_pushes(&host);
            assert_eq!(pushes.len(), 1, "{case}");
            assert_eq!(pushes[0].from_head_sha, fx.candidate, "{case}");
            assert_eq!(pushes[0].to_head_sha, repair, "{case}");
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

#[test]
fn check_repair_publication_keeps_its_preserved_refusals() {
    auto_fix_table(
        "auto_fix::publication_lease::check_repair_publication_keeps_its_preserved_refusals",
        "no_publication stale_branch stale_sha foreign_run wrong_pr wrong_branch",
        |case, row| {
            let (fx, host, _) = repair_on_published_head(row);
            match case {
                "no_publication" => host.run_states.lock().unwrap().clear(),
                "stale_branch" => record_push(&host, RUN_ID, "other-branch", &fx.candidate),
                "stale_sha" => record_push(&host, RUN_ID, BRANCH, &fx.base_sha),
                "foreign_run" => record_push(&host, "jrun-other", BRANCH, &fx.candidate),
                "wrong_pr" => {
                    let mut binding = host.publication_binding.lock().unwrap();
                    binding.as_mut().unwrap().pull_request = "99".into();
                }
                _ => {
                    let mut binding = host.publication_binding.lock().unwrap();
                    binding.as_mut().unwrap().branch = "other-branch".into();
                }
            }
            if case == "foreign_run" {
                // The state is another run's, filed under this run's key.
                let mut states = host.run_states.lock().unwrap();
                let state = states.get_mut(RUN_ID).unwrap();
                state.run_id = "jrun-other".into();
            }
            let remote_before = fx.remote_tip(BRANCH);
            let error = action(&host, "pr_complete", &auto_fix_input(&fx)).expect_err(case);
            assert_lease_refused(&error, case);
            assert_eq!(fx.remote_tip(BRANCH), remote_before, "{case}");
            assert!(repair_pushes(&host).is_empty(), "{case}");
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// An explicit lease still has to name this run's recorded publication, and
/// a branch that moved past it loses the lease.
#[test]
fn explicit_publication_lease_requires_the_runs_own_push_and_an_unmoved_remote() {
    auto_fix_table(
        "auto_fix::publication_lease::explicit_publication_lease_requires_the_runs_own_push_and_an_unmoved_remote",
        "other_head concurrent_move",
        |case, row| {
            let (fx, host, repair) = repair_on_published_head(row);
            let lease = if case == "other_head" {
                fx.base_sha.clone()
            } else {
                // A foreign writer moves the published branch past the lease.
                git(&fx.repo, &["push", "origin", BRANCH]);
                fx.commit("foreign.txt", "foreign\n");
                git(&fx.repo, &["reset", "--hard", &repair]);
                fx.candidate.clone()
            };
            let remote_before = fx.remote_tip(BRANCH);
            let error = action(
                &host,
                "git_push",
                &json!({
                    "workspace_path": fx.repo,
                    "job_run_id": RUN_ID,
                    "completed_task_ids": [TASK_ID],
                    "branch": BRANCH,
                    "expected_remote_sha": fx.candidate,
                    "lease_remote_sha": lease,
                }),
            )
            .expect_err(case);
            assert_lease_refused(&error, case);
            assert_eq!(fx.remote_tip(BRANCH), remote_before, "{case}");
        },
    );
}
