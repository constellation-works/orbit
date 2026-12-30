//! Final recovery preserves a timed-out owner publication for external settlement.

#[path = "published_settlement/certified_requeue.rs"]
mod certified_requeue;
#[path = "published_settlement/close_skip_evidence.rs"]
mod close_skip_evidence;
#[path = "published_settlement/close_skip_fixture.rs"]
mod close_skip_fixture;
#[path = "published_settlement/completion_wait.rs"]
mod completion_wait;

use orbit_common::OrbitError;
use orbit_core::app::run::JobRunListParams;
use orbit_core::app::task;
use orbit_core::app::task::{FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest};
use orbit_core::runtime::Run;
use orbit_core::runtime::task_pr_forge::{
    ForgePullRequest, MergedPullRequest, PullRequestBlockers, TaskPrForge,
};
use orbit_engine::RunLifecycle;
use orbit_store::contract::JobRunQuery;
use orbit_types::task::{
    CANDIDATE_DISCARDED_EVENT, DECISION_REQUESTED_EVENT, DecisionAnswer, DecisionBinding,
    DecisionGate, DecisionRequest, ExternalRef, GITHUB_PR_EXTERNAL_REF_SYSTEM, TaskHistoryEntry,
};
use orbit_types::workflow::{
    POST_DEPLOY_OWED_EVENT, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, UNMET_CRITERIA_REPORTED_EVENT,
};
use std::path::Path;
use std::sync::{Arc, Mutex};

use super::*;
use crate::external_merge_fixture;
use close_skip_evidence::{
    an_empty_policy_does_not_authenticate_unnamed_or_blank_checks,
    an_empty_policy_still_checks_every_reported_context,
    an_unfinished_source_read_records_no_refusal_and_settles_later,
    close_skip_recovery_fails_closed_on_invalid_timelines_identities_and_reruns,
    scribe_1337_settles_once_across_authenticated_close_only_skips,
    scribe_1343_closes_with_a_follow_up_without_macos_proof,
    scribe_1359_settles_across_close_skips_stamped_completed_before_started,
    unreported_checks_from_apply_configured_gates_are_not_overwritten,
    verified_delivery_respects_decisions_and_candidate_identity,
};
use completion_wait::{
    a_base_moved_before_the_operator_merge_leaves_it_retryable,
    a_held_operator_merge_is_unsent_and_retryable_after_the_release,
    a_lost_operator_merge_reply_reconciles_without_a_second_request,
    a_quota_refused_operator_merge_is_unsent_and_retryable,
    an_unsent_operator_merge_can_be_retried,
    operator_landing_fails_closed_on_unproven_mutation_history,
    the_operator_can_merge_after_a_local_base_refresh,
    the_operator_can_merge_during_the_exact_owners_check_wait,
    the_owner_recovers_a_dead_completion_only_from_verified_landing_evidence,
};

/// Turns a merge whose required checks passed into another case.
type CheckChange = fn(&mut PullRequestBlockers);

struct MergeObserver {
    merge: Option<MergedPullRequest>,
    checks: CheckChange,
    before_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl TaskPrForge for MergeObserver {
    fn merged_pull_requests(&self, _: &Path) -> Result<Vec<MergedPullRequest>, OrbitError> {
        let before_read = self.before_read.lock().unwrap().take();
        if let Some(update) = before_read {
            update();
        }
        Ok(self.merge.iter().cloned().collect())
    }

    fn merged_pull_request_checks(
        &self,
        _: &Path,
        merge: &MergedPullRequest,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        let mut checks = PullRequestBlockers {
            pull: merge.pull.clone(),
            head_sha: merge.head_sha.clone(),
            passed_required_checks: vec!["CI".into()],
            requires_status_checks: Some(true),
            ..Default::default()
        };
        (self.checks)(&mut checks);
        Ok(Some(checks))
    }

    fn open_pull_requests(&self, _: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok(Vec::new())
    }

    fn authenticated_login(&self, _: &Path) -> Result<String, OrbitError> {
        panic!("an authenticated publication does not need the forge login")
    }

    fn close_pull_request(&self, _: &Path, _: u64, _: &str) -> Result<(), OrbitError> {
        panic!("there are no other open pull requests")
    }
}

fn runtime_with_merge(
    f: &Fixture,
    merge: Option<MergedPullRequest>,
    before_read: Option<Box<dyn FnOnce() + Send>>,
) -> Run {
    orbit_core::runtime::with_task_pr_forge(
        f.runtime.clone(),
        Arc::new(MergeObserver {
            merge,
            checks: |_| {},
            before_read: Mutex::new(before_read),
        }),
    )
}

/// The merge is there, but its required checks are as `checks` leaves them.
fn runtime_with_checks(f: &Fixture, merge: MergedPullRequest, checks: CheckChange) -> Run {
    orbit_core::runtime::with_task_pr_forge(
        f.runtime.clone(),
        Arc::new(MergeObserver {
            merge: Some(merge),
            checks,
            before_read: Mutex::new(None),
        }),
    )
}

fn requeued_publisher() -> Fixture {
    requeued_publisher_after(|_| {})
}

/// [`requeued_publisher`], running `before_requeue` while the publisher still
/// holds the task, so the preserved record covers what it changes.
fn requeued_publisher_after(before_requeue: impl FnOnce(&Fixture)) -> Fixture {
    let (mut f, checkout) = completion::fixture_with_auto_fix(false);
    before_requeue(&f);
    requeue_after_expired_wait(&mut f, &checkout);
    f
}

/// End the publisher's completion wait past its deadline and let final
/// recovery put the task back in the backlog.
fn requeue_after_expired_wait(f: &mut Fixture, checkout: &Path) {
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    // The absolute deadline is already elapsed. No sleeping or live CI is needed.
    state.completion_deadlines.insert("17".into(), 1);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    let failure = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&f.runtime).with_run_id(&f.source.run_id),
        "pr_complete",
        &json!({}),
        &json!({"job_run_id":f.source.run_id,"completed_task_ids":[f.task],
            "workspace_path":checkout,"pr_number":"17","completion":"done",
            "head":f.branch,"published_head_sha":f.head,"base":"main","max_wait_seconds":60}),
        false,
        &HashMap::new(),
        None,
    )
    .unwrap_err();
    assert!(
        failure.to_string().contains("deadline expired"),
        "{failure}"
    );
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let recovery = FinalRecoveryRequest {
        task_id: f.task.clone(),
        run_id: f.source.run_id.clone(),
        observed: task::final_recovery_revision(f.runtime.stored(), &task).unwrap(),
        repo_root: f.repo.clone(),
        base_ref: "origin/main".into(),
        completion: FinalRecoveryCompletion::Done,
        requeue_bound: Default::default(),
    };
    assert_eq!(
        task::apply_final_recovery(
            &f.runtime,
            &recovery,
            Some(&json!({
                "decision": "requeue", "reason": "Completion wait expired with checks pending"
            }))
        )
        .unwrap(),
        FinalRecoveryOutcome::Requeued
    );
    f.source.state = JobRunState::Failed;
    f.source.finished_at = Some(Utc::now());
    f.source.pid = None;
    published_owner::save_run(f, &f.source);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Backlog
    );
    assert!(
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .iter()
            .any(|entry| { entry.event == "published_owner_requeued" })
    );
}

/// Resume the requeued delivery, change its candidate and publish the new
/// head on the same pull request, as a run with a review repair does.
fn republish_with_a_changed_head(f: &mut Fixture) -> PathBuf {
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
    let (run, setup) = published_owner::next_with(
        f,
        json!({"task_ids":[f.task],"completion":"done","auto_fix":false}),
    );
    let id = run.run_id.clone();
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    // Runs one host action of this run, with the fields all of them take.
    let act = |action: &str, fields: Value| {
        let mut input = json!({"job_run_id": id, "workspace_path": checkout});
        for (key, value) in fields.as_object().unwrap() {
            input[key] = value.clone();
        }
        f.action(action, input)
    };
    let step = |index, name, output: Value| {
        published_owner::checkpoint(f, &id, index, name, output.clone());
        output
    };
    let (tasks, base_sha) = (json!([f.task]), &setup["base_sha"]);
    let base_ref = &setup["base_ref"];
    let resumed = act(
        "candidate_resume",
        json!({
            "task_ids": tasks,
            "base_sha": base_sha,
            "prior_job_run_id": setup["prior_job_run_id"],
        }),
    );
    let resumed = step(8, "resume_candidate", resumed);
    assert_eq!(resumed["outcome"], "resumed_carried", "{resumed}");
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    std::fs::write(checkout.join("source.txt"), "repaired after review\n").unwrap();
    let commit = act(
        "git_commit",
        json!({"scope": "all", "base_sha": base_sha, "base_ref": base_ref}),
    );
    step(1, "commit", commit);
    let prepared = act(
        "pr_prepare",
        json!({
            "completed_task_ids": tasks,
            "base": "main",
            "base_sync": "remote",
            "authenticate_preparation": true,
        }),
    );
    let prepared = step(2, "prepare_branch", prepared);
    let mut sync = prepared.clone();
    sync["step_id"] = json!("sync_base");
    sync["completed_task_ids"] = tasks.clone();
    sync["preparation"] = prepared;
    step(3, "sync_base", act("git_rebase", sync));
    let validated = act(
        "candidate_validate",
        json!({"completed_task_ids": tasks, "base_sha": f.base}),
    );
    let validated = step(4, "validate", validated);
    assert_eq!(validated["decision"], "passed");
    let settled = f.action("review_gate_settle", json!({"admission":{"applies":false}}));
    step(5, "review_gate_settle", settled);
    let pushed = act(
        "git_push",
        json!({"branch": f.branch, "base": "main", "base_ref": base_ref}),
    );
    let pushed = step(6, "push", pushed);
    assert_eq!(pushed["remote_sha_before"], f.head);
    let head = git(&checkout, &["rev-parse", "HEAD"]);
    assert_ne!(head, f.head);
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(head);
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    let mut publication = json!({
        "completed_task_ids": tasks,
        "head": f.branch,
        "base": "main",
        "base_ref": base_ref,
        "base_sha": f.base,
    });
    let opened = step(7, "pr_open", act("pr_open", publication.clone()));
    assert_eq!(opened["pr_reused"], true, "{opened}");
    publication["pr_number"] = json!("17");
    publication["pr_url"] = opened["pr_url"].clone();
    step(9, "promote", act("pr_promote", publication));
    f.head = head;
    f.source = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &id).unwrap();
    checkout
}

fn footprint_held_requeued_publisher() -> (Fixture, String) {
    use orbit_engine::Dispatch;
    let f = requeued_publisher();
    let holder = task::add_task(
        &f.runtime,
        orbit_core::app::task::TaskAddParams {
            title: "Overlapping work in review".into(),
            description: "Changes the same file".into(),
            acceptance_criteria: vec!["Observable".into()],
            plan: "Fixture".into(),
            context_files: vec!["file:source.txt".into()],
            complexity: orbit_types::task::TaskComplexity::Medium,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let set_status = |id: &str, status| {
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                id,
                TaskAutomationUpdate {
                    status: Some(status),
                    ..Default::default()
                },
            )
            .unwrap();
    };
    set_status(&holder, TaskStatus::Review);
    set_status(&f.task, TaskStatus::InProgress);

    let (held, setup) = published_owner::next_with(
        &f,
        json!({"task_ids":[f.task],"footprint_deferred":true,"footprint_wait_seconds":0}),
    );
    let resumed = f.action(
        "candidate_resume",
        json!({
            "job_run_id": held.run_id,
            "task_ids": [f.task],
            "workspace_path": setup["workspace_path"],
            "base_sha": setup["base_sha"],
            "prior_job_run_id": setup["prior_job_run_id"],
        }),
    );
    assert_eq!(resumed["outcome"], "resumed_carried");
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    // `completion::fixture_with_auto_fix` inserts `validate` and `review_gate_settle`
    // before `resume_candidate`, placing it at index 8.
    published_owner::checkpoint(&f, &held.run_id, 8, "resume_candidate", resumed);
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    let commit = f.action(
        "git_commit",
        json!({
            "job_run_id": held.run_id,
            "scope": "all",
            "workspace_path": checkout,
            "base_sha": setup["base_sha"],
            "base_ref": setup["base_ref"],
        }),
    );
    assert_eq!(commit["committed"], true);
    published_owner::checkpoint(&f, &held.run_id, 1, "commit", commit);

    let refused = orbit_core::test_support::EngineHost::new(&f.runtime)
        .acquire_deferred_footprint(&held.run_id, "agent_review_repair")
        .unwrap_err();
    assert!(refused.to_string().contains(&holder), "{refused}");
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .complete_job_run_step(
            &held.run_id,
            &orbit_store::contract::JobRunStepParams {
                step_index: 10,
                target_type: orbit_types::workflow::JobTargetType::Activity,
                target_id: "complete_pr".into(),
                state: JobRunState::Held,
                started_at: Utc::now(),
                finished_at: Utc::now(),
                duration_ms: Some(1),
                exit_code: None,
                lock_wait_ms: None,
                agent_response_json: None,
                error_code: Some(orbit_types::workflow::FOOTPRINT_UNAVAILABLE_ERROR_CODE.into()),
                error_message: Some(refused.to_string()),
            },
        )
        .unwrap();
    RunLifecycle::finalize_job_run(
        &orbit_core::test_support::EngineHost::new(&f.runtime),
        &held.run_id,
        JobRunState::Held,
        Utc::now(),
        Some(1),
    )
    .unwrap();
    let mut stopped =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &held.run_id).unwrap();
    assert_eq!(stopped.state, JobRunState::Held);
    stopped.pid = None;
    published_owner::save_run(&f, &stopped);
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Backlog);
    assert_eq!(
        task.job_run_id.as_deref(),
        Some(held.run_id.as_str()),
        "the footprint requeue leaves the task bound to the held run"
    );
    assert!(
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .iter()
            .any(|entry| entry.event == "footprint_unavailable_requeued")
    );
    (f, held.run_id)
}

fn footprint_held_publication_settles_through_both_entry_points() {
    for automatic in [false, true] {
        let (f, held_run_id) = footprint_held_requeued_publisher();
        let unmerged = runtime_with_merge(&f, None, None);
        assert!(task::settle_externally_merged_task(&unmerged, &f.task).is_err());
        assert!(
            task::settle_externally_merged_tasks(&unmerged)
                .unwrap()
                .is_empty()
        );

        let merge = external_merge(&f);
        let runtime = runtime_with_merge(&f, Some(merge.clone()), None);
        let count = || {
            orbit_core::app::run::list_job_runs(&runtime, JobRunListParams::default())
                .unwrap()
                .len()
        };
        let before = count();
        let settled = if automatic {
            let mut settled = task::settle_externally_merged_tasks(&runtime).unwrap();
            assert_eq!(settled.len(), 1);
            settled.pop().unwrap()
        } else {
            task::settle_externally_merged_task(&runtime, &f.task).unwrap()
        };
        assert_eq!(settled.task_id, f.task);
        assert_eq!(settled.previous_status, TaskStatus::Backlog);
        assert_eq!(settled.pr_number, merge.pull.number);
        assert_eq!(settled.base_branch, merge.base_branch);
        assert_eq!(settled.merge_commit, merge.merge_commit);
        assert_eq!(count(), before, "settlement starts no new execution");
        let task = task::get_task(runtime.stored(), &f.task).unwrap();
        assert_eq!(task.status, TaskStatus::Done);
        assert_eq!(task.github_pr_number(), Some("17"));
        assert_eq!(task.job_run_id.as_deref(), Some(held_run_id.as_str()));
        let history = task::get_task_history(runtime.stored(), &f.task).unwrap();
        let entry = history
            .iter()
            .find(|entry| entry.event == orbit_core::app::task::EXTERNAL_MERGE_SETTLED_EVENT)
            .unwrap();
        assert!(entry.note.as_ref().unwrap().contains(&merge.merge_commit));
    }
}

fn a_claim_observation_arriving_after_preflight_prevents_settlement() {
    let (f, _) = footprint_held_requeued_publisher();
    let merged = external_merge(&f);
    let runtime = runtime_with_merge(&f, Some(merged), None);
    let run_id = "jrun-observed-claim";
    external_merge_fixture::Fixture::insert_claim(&runtime, &f.task, run_id, "expired_running");
    let writer = runtime.clone();
    orbit_core::test_support::on_merge_close_preflight(move || {
        writer
            .stored()
            .stores()
            .tasks()
            .record_leaf_observation(
                &format!("claim-{run_id}"),
                &orbit_store::contract::LeafObservation {
                    machine_id: "machine-1".into(),
                    run_id: run_id.into(),
                    received_at: Utc::now(),
                    memory_stalled_since: None,
                },
            )
            .unwrap();
    });
    let error = task::settle_externally_merged_task(&runtime, &f.task).unwrap_err();
    assert!(error.to_string().contains("claim"), "{error}");
    assert_eq!(
        task::get_task(runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Backlog
    );
    let after = task::inspect_task_execution_claims(runtime.stored(), &f.task).unwrap();
    assert!(after[0].fresh_leaf_observation(Utc::now()).is_some());
}

fn footprint_held_publication_keeps_all_refusals() {
    for case in [
        "other_branch",
        "wrong_head",
        "discard",
        "successor",
        "live_run",
        "claim_claimed",
        "claim_running",
        "claim_repair_pending",
        "owed_post_deploy",
        "other_host_held",
        "other_host_source",
        "multi_task_held",
        "multi_task_source",
    ] {
        let (f, held_run_id) = footprint_held_requeued_publisher();
        let mut merge = external_merge(&f);
        match case {
            "other_branch" => merge.base_branch = "release".into(),
            "wrong_head" => merge.head_sha = f.base.clone(),
            "discard" => append_history(&f, CANDIDATE_DISCARDED_EVENT, None),
            "successor" | "live_run" => {
                let mut successor = orbit_core::test_support::EngineHost::new(&f.runtime)
                    .insert_job_run(
                        "task_pr_pipeline",
                        1,
                        Utc::now(),
                        Some(json!({"task_ids": [f.task]})),
                        None,
                    )
                    .unwrap();
                if case == "successor" {
                    successor.state = JobRunState::Success;
                    successor.finished_at = Some(Utc::now());
                    published_owner::save_run(&f, &successor);
                }
            }
            "claim_claimed" => external_merge_fixture::Fixture::insert_claim(
                &f.runtime,
                &f.task,
                "jrun-late-claim",
                "claimed",
            ),
            "claim_running" => external_merge_fixture::Fixture::insert_claim(
                &f.runtime,
                &f.task,
                "jrun-late-claim",
                "running",
            ),
            "claim_repair_pending" => external_merge_fixture::Fixture::insert_claim(
                &f.runtime,
                &f.task,
                "jrun-late-claim",
                "repair_pending",
            ),
            "owed_post_deploy" => append_history(
                &f,
                POST_DEPLOY_OWED_EVENT,
                Some(
                    json!({
                        "run_id": f.source.run_id,
                        "criteria": [{
                            "criterion": 1,
                            "host": "deployment",
                            "command": "measure",
                            "target": "pass",
                        }],
                    })
                    .to_string(),
                ),
            ),
            "other_host_held" | "other_host_source" => {
                let target_id = if case == "other_host_held" {
                    held_run_id.as_str()
                } else {
                    f.source.run_id.as_str()
                };
                // `job_run().put` preserves `executed_on_json` on conflict as immutable
                // provenance, so update the column directly to simulate another host's run.
                let other_host = serde_json::to_string(&orbit_types::task::ExecutionLocation {
                    machine_id: "hm_other_host".into(),
                    machine_name: None,
                })
                .unwrap();
                rusqlite::Connection::open(f.runtime.base().global_root().join("orbit.db"))
                    .unwrap()
                    .execute(
                        "UPDATE job_runs SET executed_on_json = ?1 WHERE run_id = ?2",
                        rusqlite::params![other_host, target_id],
                    )
                    .unwrap();
            }
            "multi_task_held" | "multi_task_source" => {
                let target_id = if case == "multi_task_held" {
                    held_run_id.as_str()
                } else {
                    f.source.run_id.as_str()
                };
                let mut run =
                    orbit_core::app::run::show_job_run_observed(f.runtime.stored(), target_id)
                        .unwrap();
                run.input = Some(json!({"task_ids": [f.task, "ORB-99999"]}));
                published_owner::save_run(&f, &run);
            }
            _ => unreachable!(),
        }
        let runtime = runtime_with_merge(&f, Some(merge), None);
        match case {
            "owed_post_deploy" => {
                task::settle_externally_merged_task(&runtime, &f.task).unwrap();
                assert_follow_up(&runtime, &f.task);
            }
            "claim_repair_pending" => {
                task::settle_externally_merged_task(&runtime, &f.task).unwrap();
                assert_eq!(
                    task::get_task(runtime.stored(), &f.task).unwrap().status,
                    TaskStatus::Done
                );
                assert!(
                    task::inspect_task_execution_claims(runtime.stored(), &f.task)
                        .unwrap()
                        .iter()
                        .all(|record| !record.claim.phase.is_unsettled())
                );
            }
            _ => assert_refused(&runtime, &f.task, case),
        }
    }
}

fn external_merge(f: &Fixture) -> MergedPullRequest {
    // Produce the recorded commit on the original landing branch.
    git(&f.repo, &["checkout", "-q", "main"]);
    git(
        &f.repo,
        &["merge", "--no-ff", "-m", "Merge delivery", &f.head],
    );
    let commit = git(&f.repo, &["rev-parse", "HEAD"]);
    git(&f.repo, &["push", "-q", "origin", "main"]);
    MergedPullRequest {
        pull: ForgePullRequest {
            number: 17,
            head_branch: f.branch.clone(),
            body: format!("Delivers {}.", f.task),
            author: "orbit-bot".into(),
        },
        url: "https://github.com/owner/repository/pull/17".into(),
        base_branch: "main".into(),
        merged_at: Utc::now(),
        merge_commit: commit,
        head_sha: f.head.clone(),
    }
}

fn preserved_backlog_with_a_shortfall_closes_with_one_follow_up() {
    let f = requeued_publisher();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(
                        Utc::now(),
                        "system",
                        orbit_types::workflow::UNMET_CRITERIA_REPORTED_EVENT,
                    )
                    .with_note(Some(
                        crate::external_merge_fixture::partial_criterion_report().to_string(),
                    )),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    let merge = external_merge(&f);
    let runtime = runtime_with_merge(&f, Some(merge), None);
    task::settle_externally_merged_task(&runtime, &f.task).unwrap();
    assert_follow_up(&runtime, &f.task);
}

fn assert_follow_up(runtime: &Run, task_id: &str) {
    let history = task::get_task_history(runtime.stored(), task_id).unwrap();
    assert_eq!(
        task::get_task(runtime.stored(), task_id).unwrap().status,
        TaskStatus::Done
    );
    assert_eq!(
        history
            .iter()
            .filter(|entry| entry.event == "merged_delivery_follow_up")
            .count(),
        1
    );
}

fn report_partials(f: &Fixture, criteria: Value) {
    let report = json!({"run_id": f.source.run_id, "criteria": criteria});
    append_history(f, UNMET_CRITERIA_REPORTED_EVENT, Some(report.to_string()));
}

fn checks_partial() -> Value {
    json!({"criterion": 1, "status": "partial", "reason": "the PR checks prove it",
           "owed_to": "required_checks"})
}

fn a_requeued_publication_meets_a_partial_owed_to_its_merged_checks() {
    for automatic in [false, true] {
        let f = requeued_publisher();
        report_partials(&f, json!([checks_partial()]));
        let runtime = runtime_with_merge(&f, Some(external_merge(&f)), None);
        if automatic {
            let settled = task::settle_externally_merged_tasks(&runtime).unwrap();
            assert_eq!(settled.len(), 1);
        } else {
            task::settle_externally_merged_task(&runtime, &f.task).unwrap();
        }
        assert_eq!(
            task::get_task(runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Done,
            "automatic={automatic}"
        );
        let history = task::get_task_history(runtime.stored(), &f.task).unwrap();
        assert!(
            history
                .iter()
                .any(|entry| entry.event == UNMET_CRITERIA_MET_BY_PIPELINE_EVENT),
            "automatic={automatic}"
        );
    }
}

fn a_requeued_publication_without_exact_check_proof_files_a_follow_up() {
    let cases: [(&str, CheckChange); 7] = [
        ("failed", |checks| {
            checks.failed_required_checks = std::mem::take(&mut checks.passed_required_checks);
        }),
        ("unreported", |checks| {
            checks.unreported_required_checks = std::mem::take(&mut checks.passed_required_checks);
        }),
        ("inconclusive", |checks| {
            checks.inconclusive_required_checks =
                std::mem::take(&mut checks.passed_required_checks);
        }),
        ("unknown policy", |checks| {
            checks.requires_status_checks = None
        }),
        ("another head", |checks| checks.head_sha = "0".repeat(40)),
        ("another pull request", |checks| checks.pull.number += 1),
        ("none reported", |checks| {
            checks.requires_status_checks = Some(false);
            checks.passed_required_checks.clear();
        }),
    ];
    for (case, checks) in cases {
        let f = requeued_publisher();
        report_partials(&f, json!([checks_partial()]));
        let runtime = runtime_with_checks(&f, external_merge(&f), checks);
        let rows = task::settle_externally_merged_tasks(&runtime).unwrap();
        assert_eq!(rows.len(), 1, "{case}");
        assert_follow_up(&runtime, &f.task);
        let history = task::get_task_history(runtime.stored(), &f.task).unwrap();
        assert!(
            !history
                .iter()
                .any(|entry| entry.event == UNMET_CRITERIA_MET_BY_PIPELINE_EVENT)
        );
    }
}

fn passing_checks_leave_only_the_remaining_criteria_for_follow_up() {
    for case in ["ordinary partial", "beside an owed one", "post deploy"] {
        let f = requeued_publisher();
        let ordinary = json!({"criterion": 2, "status": "partial", "reason": "docs missing"});
        match case {
            "ordinary partial" => report_partials(&f, json!([ordinary])),
            "beside an owed one" => report_partials(&f, json!([checks_partial(), ordinary])),
            _ => {
                report_partials(&f, json!([checks_partial()]));
                let owed = json!({"run_id": f.source.run_id, "criteria": [
                    {"criterion": 2, "host": "deployment", "command": "measure", "target": "pass"}
                ]});
                append_history(&f, POST_DEPLOY_OWED_EVENT, Some(owed.to_string()));
            }
        }
        let runtime = runtime_with_merge(&f, Some(external_merge(&f)), None);
        task::settle_externally_merged_task(&runtime, &f.task).unwrap();
        assert_follow_up(&runtime, &f.task);
    }
}

fn final_recovery_publication_settles_through_both_entry_points() {
    for automatic in [false, true] {
        let f = requeued_publisher();
        let unmerged = runtime_with_merge(&f, None, None);
        assert!(task::settle_externally_merged_task(&unmerged, &f.task).is_err());
        assert!(
            task::settle_externally_merged_tasks(&unmerged)
                .unwrap()
                .is_empty()
        );

        let merge = external_merge(&f);
        let runtime = runtime_with_merge(&f, Some(merge.clone()), None);
        let count = || {
            orbit_core::app::run::list_job_runs(&runtime, JobRunListParams::default())
                .unwrap()
                .len()
        };
        let before = count();
        let settled = if automatic {
            let mut settled = task::settle_externally_merged_tasks(&runtime).unwrap();
            assert_eq!(settled.len(), 1);
            settled.pop().unwrap()
        } else {
            task::settle_externally_merged_task(&runtime, &f.task).unwrap()
        };
        assert_eq!(settled.task_id, f.task);
        assert_eq!(settled.previous_status, TaskStatus::Backlog);
        assert_eq!(settled.pr_number, merge.pull.number);
        assert_eq!(settled.base_branch, merge.base_branch);
        assert_eq!(settled.merge_commit, merge.merge_commit);
        assert_eq!(count(), before, "settlement starts no new execution");
        let task = task::get_task(runtime.stored(), &f.task).unwrap();
        assert_eq!(task.status, TaskStatus::Done);
        assert_eq!(task.github_pr_number(), Some("17"));
        assert_eq!(task.job_run_id.as_deref(), Some(f.source.run_id.as_str()));
        let history = task::get_task_history(runtime.stored(), &f.task).unwrap();
        let entry = history
            .iter()
            .find(|entry| entry.event == orbit_core::app::task::EXTERNAL_MERGE_SETTLED_EVENT)
            .unwrap();
        assert!(entry.note.as_ref().unwrap().contains(&merge.merge_commit));
    }
}

/// What Orbit does to a requeued task on its own, or a hold that only delays
/// its next start, leaves the delivery it published as it was. The merge of
/// that pull request must still settle the task from the backlog.
fn a_requeued_publication_settles_after_its_context_is_released_or_held() {
    for (released, held) in [(true, false), (false, true), (true, true)] {
        let case = format!("released={released} held={held}");
        let f = requeued_publisher_after(|f| {
            if released {
                record_one_pushed_branch(f);
                std::fs::write(f.repo.join("stale.txt"), "not in the candidate\n").unwrap();
                orbit_core::test_support::EngineHost::new(&f.runtime)
                    .widen_task_context_files(
                        &f.task,
                        &f.source.run_id,
                        orbit_types::task::ContextWideningStep::Recovery,
                        "step_failure_recovery",
                        &["stale.txt".into()],
                    )
                    .unwrap();
            }
        });
        if released {
            release_recovery_context(&f);
        }
        if held {
            hold_from_drains(&f);
        }
        let merge = external_merge(&f);
        let runtime = runtime_with_merge(&f, Some(merge.clone()), None);
        let settled = task::settle_externally_merged_task(&runtime, &f.task)
            .unwrap_or_else(|error| panic!("{case}: {error}"));
        assert_eq!(settled.previous_status, TaskStatus::Backlog, "{case}");
        assert_eq!(settled.merge_commit, merge.merge_commit, "{case}");
        assert_eq!(
            task::get_task(runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Done,
            "{case}"
        );
    }
}

fn a_requeued_publication_still_needs_its_operator_decision() {
    needs_no_open_decision(requeued_publisher);
}

/// The same holds when a busy footprint requeued the run that took the
/// publication over.
fn a_footprint_held_publication_still_needs_its_operator_decision() {
    needs_no_open_decision(|| footprint_held_requeued_publisher().0);
}

fn needs_no_open_decision(requeued: impl Fn() -> Fixture) {
    let f = requeued();
    let runtime = runtime_with_merge(&f, Some(external_merge(&f)), None);
    let open = DecisionRequest::new(
        f.task.clone(),
        DecisionGate::AgentRequest,
        vec![
            DecisionAnswer::plain("accept", "Accept", "Proceed"),
            DecisionAnswer::plain("hold", "Hold", "Keep held"),
        ],
        DecisionBinding::TaskRevision {
            revision: task::get_task(runtime.stored(), &f.task)
                .unwrap()
                .spec_digest(),
            status: TaskStatus::Backlog,
            candidate: None,
        },
        "system".to_string(),
        Utc::now(),
    );
    append_history(
        &f,
        DECISION_REQUESTED_EVENT,
        Some(serde_json::to_string(&open).unwrap()),
    );
    let error = task::settle_externally_merged_task(&runtime, &f.task)
        .unwrap_err()
        .to_string();
    assert!(error.contains("operator decision is still open"), "{error}");
    assert_refused(&runtime, &f.task, "open decision");
}

/// Final recovery requeues a delivery, the next run publishes a changed head
/// on the same pull request, and final recovery requeues that one too. The
/// second record is the delivery: only the merge of its head settles it.
fn a_twice_requeued_publication_settles_only_at_its_last_published_head() {
    let mut f = requeued_publisher();
    record_one_pushed_branch(&f);
    let (first_run, first_head) = (f.source.run_id.clone(), f.head.clone());
    let checkout = republish_with_a_changed_head(&mut f);
    requeue_after_expired_wait(&mut f, &checkout);
    assert_ne!(f.source.run_id, first_run);
    hold_from_drains(&f);
    let merge = external_merge(&f);
    let mut superseded = merge.clone();
    superseded.head_sha = first_head;
    assert_refused(
        &runtime_with_merge(&f, Some(superseded), None),
        &f.task,
        "the head of the first delivery",
    );
    let runtime = runtime_with_merge(&f, Some(merge.clone()), None);
    let settled = task::settle_externally_merged_task(&runtime, &f.task).unwrap();
    assert_eq!(settled.previous_status, TaskStatus::Backlog);
    assert_eq!(settled.merge_commit, merge.merge_commit);
    assert_eq!(
        task::get_task(runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
}

/// The same undo must not carry a change of what the task delivers past the
/// record: another tag written with the hold, or a new description.
fn a_requeued_publication_changed_in_meaning_stays_unsettled_through_a_hold() {
    for changed in ["tag", "description"] {
        let f = requeued_publisher();
        hold_from_drains_with(&f, (changed == "tag").then_some("security"));
        if changed == "description" {
            orbit_core::adapter::tool_execution::run_tool(
                &f.runtime,
                "orbit.task.update",
                json!({"id": f.task, "description": "Deliver something else."}),
            )
            .unwrap();
        }
        let runtime = runtime_with_merge(&f, Some(external_merge(&f)), None);
        let error = task::settle_externally_merged_task(&runtime, &f.task)
            .expect_err(changed)
            .to_string();
        assert!(
            error.contains("no delivery pull request recorded"),
            "{changed}: {error}"
        );
        assert_eq!(
            task::get_task(runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Backlog,
            "{changed}"
        );
    }
}

/// A certificate recorded on the published meaning still settles after a
/// no-drain hold or an unused recovery-selector release, and still refuses a
/// substantive change or a missing, rejected or mismatched review.
fn a_certified_requeue_keeps_review_through_hold_or_release() {
    certified_requeue::a_certified_requeue_keeps_review_through_hold_or_release();
}

/// Only selectors a recorded recovery had added can be put back. An entry
/// that claims to release one the task always had hides no change of scope.
fn a_release_of_a_selector_no_recovery_added_hides_no_change() {
    let f = requeued_publisher();
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let removed = task.context_files.first().expect("a selector").clone();
    let kept: Vec<_> = task.context_files.into_iter().skip(1).collect();
    orbit_core::adapter::tool_execution::run_tool(
        &f.runtime,
        "orbit.task.update",
        json!({"id": f.task, "context_files": kept}),
    )
    .unwrap();
    append_history(
        &f,
        orbit_types::task::RECOVERY_CONTEXT_RECONCILED_EVENT,
        Some(json!({"selectors": [removed]}).to_string()),
    );
    let runtime = runtime_with_merge(&f, Some(external_merge(&f)), None);
    assert_refused(&runtime, &f.task, "a release without its widening");
}

/// A resumed delivery pushes the branch its first run opened. The shared
/// fixture names another branch in the first run, which no pull request shows.
fn record_one_pushed_branch(f: &Fixture) {
    let runs = f
        .runtime
        .stored()
        .stores()
        .jobs()
        .list_job_runs_filtered(&JobRunQuery {
            task_id: Some(f.task.clone()),
            ..Default::default()
        })
        .unwrap();
    for run in runs.iter().filter(|run| run.run_id != f.source.run_id) {
        let Some(mut state) =
            orbit_core::app::run::read_run_state(f.runtime.stored(), &run.run_id).unwrap()
        else {
            continue;
        };
        if state.pipeline["push"]["branch"].is_string() {
            state.pipeline["push"]["branch"] = json!(f.branch);
            orbit_core::app::run::write_run_state(f.runtime.stored(), &run.run_id, &state).unwrap();
        }
    }
}

/// The admission pass that takes a recovery-added selector off the task once
/// the published candidate does not need it.
fn release_recovery_context(f: &Fixture) {
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefName"] = json!(f.branch);
    answer["headRefOid"] = json!(f.head);
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    let runtime = runtime_with_merge(f, None, None);
    orbit_core::test_support::EngineHost::new(&runtime)
        .run_deterministic(
            "list_backlog_tasks",
            &json!({}),
            &json!({}),
            orbit_tools::ToolContext::default(),
        )
        .unwrap();
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert!(
        !task.context_files.contains(&"file:stale.txt".to_string()),
        "{:?}",
        task.context_files
    );
}

fn hold_from_drains(f: &Fixture) {
    hold_from_drains_with(f, None);
}

fn hold_from_drains_with(f: &Fixture, extra_tag: Option<&str>) {
    let mut tags = task::get_task(f.runtime.stored(), &f.task).unwrap().tags;
    tags.extend(extra_tag.map(str::to_string));
    tags.push(orbit_types::task::NO_DRAIN_TAG.into());
    orbit_core::adapter::tool_execution::run_tool(
        &f.runtime,
        "orbit.task.update",
        json!({
            "id": f.task,
            "tags": tags,
            "hold": {"reason": "Landed by hand", "until": "The merge settles the task"},
        }),
    )
    .unwrap();
}

fn local_base_refresh_without_publication_checkpoint_stays_unsettled() {
    let f = requeued_publisher();
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    state.pipeline["pr_open"] = Value::Null;
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            orbit_engine::TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                external_refs: vec![
                    ExternalRef::try_new(
                        GITHUB_PR_EXTERNAL_REF_SYSTEM.to_string(),
                        "17".to_string(),
                        None,
                    )
                    .unwrap(),
                ],
                append_history: vec![
                    TaskHistoryEntry::new(
                        Utc::now(),
                        "system",
                        orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT,
                    )
                    .with_note(Some(
                        json!({
                            "run_id": f.source.run_id,
                            "operation": "base_refresh_merge",
                            "pr_number": "17",
                        })
                        .to_string(),
                    )),
                ],
                ..Default::default()
            },
        )
        .unwrap();

    let observed_task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(
        observed_task.github_pr_number(),
        Some("17"),
        "the checkpoint test needs the recorded delivery PR: {:?}",
        observed_task.external_refs
    );
    let runtime = runtime_with_merge(&f, Some(external_merge(&f)), None);
    let reason = task::settle_externally_merged_task(&runtime, &f.task)
        .unwrap_err()
        .to_string();
    assert!(
        reason.contains("completion mutation has no authenticated publication checkpoint"),
        "{reason}"
    );
    assert!(
        task::settle_externally_merged_tasks(&runtime)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        task::get_task(runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );
}

fn assert_refused(runtime: &Run, id: &str, case: &str) {
    assert!(
        task::settle_externally_merged_task(runtime, id).is_err(),
        "{case}"
    );
    assert!(
        task::settle_externally_merged_tasks(runtime)
            .unwrap()
            .is_empty(),
        "{case}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), id).unwrap().status,
        TaskStatus::Backlog,
        "{case}"
    );
}

fn requeued_publication_requires_the_exact_forge_identity() {
    let f = requeued_publisher();
    let merge = external_merge(&f);
    for case in ["number", "url", "head branch", "head", "base"] {
        let mut wrong = merge.clone();
        match case {
            "number" => wrong.pull.number += 1,
            "url" => wrong.url = "https://github.com/another/repository/pull/17".into(),
            "head branch" => wrong.pull.head_branch.push_str("-other"),
            "head" => wrong.head_sha.clone_from(&f.base),
            "base" => wrong.base_branch = "release".into(),
            _ => unreachable!(),
        }
        assert_refused(&runtime_with_merge(&f, Some(wrong), None), &f.task, case);
    }
}

fn requeued_publication_keeps_its_lifecycle_and_completion_guards() {
    for case in [
        "spec",
        "discard",
        "successor",
        "live run",
        "live claim",
        "owed evidence",
    ] {
        let f = requeued_publisher();
        let merge = external_merge(&f);
        match case {
            "spec" => {
                let input = json!({"id":f.task,"description":"Changed after requeue"});
                orbit_core::adapter::tool_execution::run_tool(
                    &f.runtime,
                    "orbit.task.update",
                    input,
                )
                .unwrap();
            }
            "discard" => append_history(&f, CANDIDATE_DISCARDED_EVENT, None),
            "successor" | "live run" => {
                let mut successor = orbit_core::test_support::EngineHost::new(&f.runtime)
                    .insert_job_run(
                    "task_pr_pipeline", 1, Utc::now(), Some(json!({"task_ids":[f.task]})), None,
                ).unwrap();
                if case == "successor" {
                    successor.state = JobRunState::Success;
                    successor.finished_at = Some(Utc::now());
                    published_owner::save_run(&f, &successor);
                }
            }
            "live claim" => external_merge_fixture::Fixture::insert_claim(
                &f.runtime, &f.task, "jrun-late-claim", "running",
            ),
            "owed evidence" => append_history(&f, POST_DEPLOY_OWED_EVENT, Some(json!({
                "run_id": f.source.run_id,
                "criteria": [{"criterion":1,"host":"deployment","command":"measure","target":"pass"}],
            }).to_string())),
            _ => unreachable!(),
        }
        let runtime = runtime_with_merge(&f, Some(merge), None);
        if case == "owed evidence" {
            task::settle_externally_merged_task(&runtime, &f.task).unwrap();
            assert_follow_up(&runtime, &f.task);
        } else {
            assert_refused(&runtime, &f.task, case);
        }
    }
}

fn append_history(f: &Fixture, event: &str, note: Option<String>) {
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", event).with_note(note),
                ],
                ..Default::default()
            },
        )
        .unwrap();
}

fn changes_during_forge_lookup_refuse_the_settlement_write() {
    for change_status in [false, true] {
        let f = requeued_publisher();
        let merge = external_merge(&f);
        let task = f.task.clone();
        let writer = f.runtime.clone();
        let (status, refusal) = if change_status {
            (TaskStatus::Someday, "its status changed")
        } else {
            (TaskStatus::Backlog, "live `run auto` leaf")
        };
        let runtime = runtime_with_merge(
            &f,
            Some(merge),
            Some(Box::new(move || {
                if change_status {
                    orbit_core::test_support::EngineHost::new(&writer)
                        .apply_task_automation_update(
                            &task,
                            TaskAutomationUpdate {
                                status: Some(status),
                                ..Default::default()
                            },
                        )
                        .unwrap();
                } else {
                    orbit_core::test_support::EngineHost::new(&writer)
                        .insert_job_run(
                            "task_auto_pipeline",
                            1,
                            Utc::now(),
                            Some(json!({"task_ids":[task]})),
                            None,
                        )
                        .unwrap();
                }
            })),
        );
        let failure = task::settle_externally_merged_task(&runtime, &f.task).unwrap_err();
        assert!(failure.to_string().contains(refusal), "{failure}");
        assert_eq!(
            task::get_task(runtime.stored(), &f.task).unwrap().status,
            status
        );
    }
}

fn reviewer_binding_authenticates_the_publication() {
    for case in [
        "valid",
        "missing",
        "unreadable",
        "different",
        "missing_review",
        "merged_head",
    ] {
        let mut f = Fixture::with_policy("before-pr");
        f.publish_review(false);
        let merge = external_merge(&f);
        let mut state = f.state.clone();
        let validation_index = 5;
        match case {
            "missing" => {
                state.pipeline["review_validate"]["tested_head"] = Value::Null;
            }
            "unreadable" => {
                state
                    .pipeline
                    .as_object_mut()
                    .unwrap()
                    .remove("review_validate");
            }
            "different" => {
                state.pipeline["review_validate"]["tested_head"] = json!(f.base);
            }
            "missing_review" => {
                state
                    .pipeline
                    .as_object_mut()
                    .unwrap()
                    .remove("review_gate_settle");
            }
            _ => {}
        }
        if matches!(case, "missing" | "different") {
            state.record_step(
                validation_index,
                JobRunState::Success,
                Some(state.pipeline["review_validate"].clone()),
                None,
            );
        }
        orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state)
            .unwrap();
        let mut merge = merge;
        if case == "merged_head" {
            merge.head_sha = f.base.clone();
        }
        let runtime = runtime_with_merge(&f, Some(merge), None);
        let result = task::settle_externally_merged_task(&runtime, &f.task);
        if case == "valid" {
            result.unwrap_or_else(|error| panic!("{case}: {error}"));
            assert_eq!(
                task::get_task(runtime.stored(), &f.task).unwrap().status,
                TaskStatus::Done
            );
        } else {
            let error = result.expect_err(case).to_string();
            if matches!(case, "missing" | "unreadable" | "different") {
                assert!(error.contains(&f.head), "{case}: {error}");
                let expected = match case {
                    "missing" => "missing or invalid tested_head",
                    "unreadable" => "review_validate evidence",
                    _ => &f.base,
                };
                assert!(error.contains(expected), "{case}: {error}");
            }
            assert_eq!(
                task::get_task(runtime.stored(), &f.task).unwrap().status,
                TaskStatus::Review
            );
        }
    }
}

fn settlement_refuses_a_task_in_another_workspace() {
    use orbit_core::app::run::ShipMode;
    use orbit_core::runtime::WorkspaceRuntimeBinding;

    let mut f = Fixture::with_policy("before-pr");
    f.publish_review(false);
    let merge = external_merge(&f);
    orbit_core::app::workspace::HubCoordinationExecutor::register_workspace(
        &f._root.path().join("global"),
        "ws_other",
        "other",
    )
    .unwrap();
    let other = orbit_core::runtime::with_task_pr_forge(
        orbit_core::composition::from_roots_with_binding(
            &f._root.path().join("global"),
            &f.repo.join(".orbit"),
            WorkspaceRuntimeBinding {
                logical_workspace_id: "ws_other".into(),
                task_partition_id: f.runtime.base().workspace_id().unwrap(),
                owner_machine_id: None,
                checkout_role: None,
                repo_root: f.repo.clone(),
                ship_mode: ShipMode::Pr,
                base_branch: Some("main".into()),
            },
        )
        .unwrap(),
        Arc::new(MergeObserver {
            merge: Some(merge),
            checks: |_| {},
            before_read: Mutex::new(None),
        }),
    );
    assert!(task::settle_externally_merged_task(&other, &f.task).is_err());
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );
}

crate::scenario_table!(
    published_settlement_scenarios,
    reviewer_binding_authenticates_the_publication,
    settlement_refuses_a_task_in_another_workspace,
    final_recovery_publication_settles_through_both_entry_points,
    footprint_held_publication_settles_through_both_entry_points,
    a_claim_observation_arriving_after_preflight_prevents_settlement,
    footprint_held_publication_keeps_all_refusals,
    local_base_refresh_without_publication_checkpoint_stays_unsettled,
    the_operator_can_merge_during_the_exact_owners_check_wait,
    the_operator_can_merge_after_a_local_base_refresh,
    operator_landing_fails_closed_on_unproven_mutation_history,
    a_lost_operator_merge_reply_reconciles_without_a_second_request,
    an_unsent_operator_merge_can_be_retried,
    a_held_operator_merge_is_unsent_and_retryable_after_the_release,
    a_quota_refused_operator_merge_is_unsent_and_retryable,
    a_base_moved_before_the_operator_merge_leaves_it_retryable,
    the_owner_recovers_a_dead_completion_only_from_verified_landing_evidence,
    scribe_1337_settles_once_across_authenticated_close_only_skips,
    an_unfinished_source_read_records_no_refusal_and_settles_later,
    scribe_1343_closes_with_a_follow_up_without_macos_proof,
    scribe_1359_settles_across_close_skips_stamped_completed_before_started,
    close_skip_recovery_fails_closed_on_invalid_timelines_identities_and_reruns,
    verified_delivery_respects_decisions_and_candidate_identity,
    preserved_backlog_with_a_shortfall_closes_with_one_follow_up,
    requeued_publication_requires_the_exact_forge_identity,
    requeued_publication_keeps_its_lifecycle_and_completion_guards,
    changes_during_forge_lookup_refuse_the_settlement_write,
    an_empty_policy_still_checks_every_reported_context,
    an_empty_policy_does_not_authenticate_unnamed_or_blank_checks,
    unreported_checks_from_apply_configured_gates_are_not_overwritten
);

crate::scenario_table!(
    published_settlement_after_system_changes,
    a_requeued_publication_settles_after_its_context_is_released_or_held,
    a_requeued_publication_still_needs_its_operator_decision,
    a_requeued_publication_meets_a_partial_owed_to_its_merged_checks,
    a_requeued_publication_without_exact_check_proof_files_a_follow_up,
    passing_checks_leave_only_the_remaining_criteria_for_follow_up,
    a_footprint_held_publication_still_needs_its_operator_decision,
    a_twice_requeued_publication_settles_only_at_its_last_published_head,
    a_requeued_publication_changed_in_meaning_stays_unsettled_through_a_hold,
    a_release_of_a_selector_no_recovery_added_hides_no_change,
    a_certified_requeue_keeps_review_through_hold_or_release,
);
