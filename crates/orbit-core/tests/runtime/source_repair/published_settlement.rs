//! Final recovery preserves a timed-out owner publication for external settlement.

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
use orbit_core::runtime::task_pr_forge::{ForgePullRequest, MergedPullRequest, TaskPrForge};
use orbit_engine::RunLifecycle;
use orbit_types::task::{
    CANDIDATE_DISCARDED_EVENT, ExternalRef, GITHUB_PR_EXTERNAL_REF_SYSTEM, TaskHistoryEntry,
};
use orbit_types::workflow::POST_DEPLOY_OWED_EVENT;
use std::path::Path;
use std::sync::{Arc, Mutex};

use super::*;
use crate::external_merge_fixture;
use close_skip_evidence::{
    an_empty_policy_holds_settlement_on_every_reported_check,
    an_empty_policy_refuses_to_settle_past_an_unnamed_or_blank_check,
    close_skip_recovery_fails_closed_on_invalid_timelines_identities_and_reruns,
    existing_review_candidate_decision_hold_and_owed_check_gates_stay_enforced,
    scribe_1337_settles_once_across_authenticated_close_only_skips,
    scribe_1343_stays_held_without_macos_proof_and_deduplicates_sweeps,
    scribe_1359_settles_across_close_skips_stamped_completed_before_started,
    unreported_checks_from_apply_configured_gates_are_not_overwritten,
};
use completion_wait::{
    a_base_moved_before_the_operator_merge_leaves_it_retryable,
    a_lost_operator_merge_reply_reconciles_without_a_second_request,
    a_quota_refused_operator_merge_is_unsent_and_retryable,
    an_unsent_operator_merge_can_be_retried,
    operator_landing_fails_closed_on_unproven_mutation_history,
    the_operator_can_merge_after_a_local_base_refresh,
    the_operator_can_merge_during_the_exact_owners_check_wait,
    the_owner_recovers_a_dead_completion_only_from_verified_landing_evidence,
};

struct MergeObserver {
    merge: Option<MergedPullRequest>,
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
            before_read: Mutex::new(before_read),
        }),
    )
}

fn requeued_publisher() -> Fixture {
    let (mut f, checkout) = completion::fixture_with_auto_fix(false);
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
    published_owner::save_run(&f, &f.source);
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
    f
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
        assert_refused(&runtime_with_merge(&f, Some(merge), None), &f.task, case);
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

fn preserved_backlog_with_a_shortfall_stays_queued_with_a_usable_remedy() {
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
    let error = task::settle_externally_merged_task(&runtime, &f.task)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("criterion 2 partial") && error.contains("stays backlog"),
        "{error}"
    );
    assert!(
        error.contains(&format!(
            "orbit task update {} --status in-progress",
            f.task
        )),
        "{error}"
    );
    assert!(
        !error.contains("approve the task") && !error.contains("held for review"),
        "{error}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Backlog
    );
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
        assert_refused(&runtime_with_merge(&f, Some(merge), None), &f.task, case);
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

fn reviewer_binding_is_required_for_external_settlement() {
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
            result.expect("matching reviewed publication settles");
            assert_eq!(
                task::get_task(runtime.stored(), &f.task).unwrap().status,
                TaskStatus::Done
            );
        } else {
            let error = result.expect_err(case).to_string();
            if matches!(case, "missing" | "unreadable" | "different") {
                assert!(error.contains(&f.head), "{case}: {error}");
                assert!(
                    error.contains("orbit task settle-merged <task-id>"),
                    "{case}: {error}"
                );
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
    reviewer_binding_is_required_for_external_settlement,
    settlement_refuses_a_task_in_another_workspace,
    final_recovery_publication_settles_through_both_entry_points,
    footprint_held_publication_settles_through_both_entry_points,
    footprint_held_publication_keeps_all_refusals,
    local_base_refresh_without_publication_checkpoint_stays_unsettled,
    the_operator_can_merge_during_the_exact_owners_check_wait,
    the_operator_can_merge_after_a_local_base_refresh,
    operator_landing_fails_closed_on_unproven_mutation_history,
    a_lost_operator_merge_reply_reconciles_without_a_second_request,
    an_unsent_operator_merge_can_be_retried,
    a_quota_refused_operator_merge_is_unsent_and_retryable,
    a_base_moved_before_the_operator_merge_leaves_it_retryable,
    the_owner_recovers_a_dead_completion_only_from_verified_landing_evidence,
    scribe_1337_settles_once_across_authenticated_close_only_skips,
    scribe_1343_stays_held_without_macos_proof_and_deduplicates_sweeps,
    scribe_1359_settles_across_close_skips_stamped_completed_before_started,
    close_skip_recovery_fails_closed_on_invalid_timelines_identities_and_reruns,
    existing_review_candidate_decision_hold_and_owed_check_gates_stay_enforced,
    preserved_backlog_with_a_shortfall_stays_queued_with_a_usable_remedy,
    requeued_publication_requires_the_exact_forge_identity,
    requeued_publication_keeps_its_lifecycle_and_completion_guards,
    changes_during_forge_lookup_refuse_the_settlement_write,
    an_empty_policy_holds_settlement_on_every_reported_check,
    an_empty_policy_refuses_to_settle_past_an_unnamed_or_blank_check,
    unreported_checks_from_apply_configured_gates_are_not_overwritten
);
