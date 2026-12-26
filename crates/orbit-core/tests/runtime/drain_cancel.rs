//! Local drain cancellation: forced cancellation preserves the operator's task
//! disposition, and landing evidence on cancellation moves the task to review.
//!
//! Forced cancel and admissions-stop keep the task policy (backlog vs blocked);
//! a merged delivery PR or a recorded local landing moves the task to review
//! with merge evidence, while an open, missing, or unreadable PR, a merge off
//! the target branch or for another task, or a merge by a non-delivery author
//! returns the task to backlog. A stop that cancels a queued drain records the
//! operator's reason in the cancelled run's provenance and audit.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_core::app::run::DrainAdmissionsStopRequest;
use orbit_core::app::run::{DrainAdmissionsStopOutcome, JobRunCancelOutcome};
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::Run;
use orbit_core::runtime::task_pr_forge::{ForgePullRequest, MergedPullRequest, TaskPrForge};
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::contract::JobRunStepParams;
use orbit_types::task::{ExternalRef, TaskComplexity, TaskStatus};
use orbit_types::workflow::{ChildDispatch, JobRunState, JobTargetType, PipelineState};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct CancelPrForge {
    merged: Mutex<BTreeMap<u64, MergedPullRequest>>,
    open: Mutex<BTreeMap<u64, ForgePullRequest>>,
    fail_lookup: Mutex<bool>,
}

impl TaskPrForge for CancelPrForge {
    fn open_pull_requests(&self, _repo_root: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        if *self.fail_lookup.lock().unwrap() {
            return Err(OrbitError::Execution("forge unavailable".into()));
        }
        Ok(self.open.lock().unwrap().values().cloned().collect())
    }

    fn merged_pull_request(
        &self,
        _repo_root: &Path,
        number: u64,
    ) -> Result<Option<MergedPullRequest>, OrbitError> {
        if *self.fail_lookup.lock().unwrap() {
            return Err(OrbitError::Execution("forge unavailable".into()));
        }
        Ok(self.merged.lock().unwrap().get(&number).cloned())
    }

    fn authenticated_login(&self, _repo_root: &Path) -> Result<String, OrbitError> {
        Ok("orbit-bot".to_string())
    }

    fn close_pull_request(
        &self,
        _repo_root: &Path,
        _number: u64,
        _comment: &str,
    ) -> Result<(), OrbitError> {
        Ok(())
    }
}

fn setup_runtime(init_global: bool) -> (tempfile::TempDir, Run) {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    if init_global {
        orbit_core::bootstrap::init::init_workspace_at_root(
            &orbit_common::Env::capture(),
            &global,
            orbit_core::bootstrap::init::InitOptions {
                global_only: true,
                ..Default::default()
            },
        )
        .unwrap();
    }
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    (root, runtime)
}

fn couple_pending_run(
    runtime: &Run,
    job_id: &str,
    pr: Option<u64>,
    input: Option<serde_json::Value>,
) -> (String, String) {
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
    );
    let task = task::add_task(
        runtime,
        TaskAddParams {
            title: "Cancelled run delivery candidate".into(),
            plan: "Resume or settle after cancellation".into(),
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Backlog),
            external_refs: pr
                .map(|number| vec![ExternalRef::github_pr(number.to_string()).unwrap()])
                .unwrap_or_default(),
            ..Default::default()
        },
    )
    .unwrap();
    let run_input = input.or_else(|| Some(json!({"task_ids": [task.id]})));
    let run = jobs
        .insert_job_run(job_id, 1, Utc::now(), run_input, None)
        .unwrap();
    orbit_core::test_support::EngineHost::new(runtime)
        .apply_task_automation_update(
            &task.id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                job_run_id: Some(run.run_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    (task.id.to_string(), run.run_id)
}

#[test]
fn forced_local_cancel_and_admissions_stop_preserve_task_disposition() {
    if !super::dispatch_admission::isolated(
        "drain_cancel::forced_local_cancel_and_admissions_stop_preserve_task_disposition",
    ) {
        return;
    }
    // The direct operator path accepts an explicit block policy. The
    // admissions-stop control defaults to backlog for every cancelled task.
    for (stop_admissions, block, expected) in [
        (false, false, TaskStatus::Backlog),
        (false, true, TaskStatus::Blocked),
        (true, false, TaskStatus::Backlog),
    ] {
        let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("global");
        let workspace = root.path().join("repo/.orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
        let jobs = orbit_core::runtime::JobRuns::shared(
            runtime.stored().sqlite_store().unwrap(),
            runtime.base().workspace_id().unwrap(),
        );
        let parent = jobs
            .insert_job_run(
                "workspace_auto_pipeline",
                1,
                Utc::now(),
                Some(json!({})),
                None,
            )
            .unwrap();
        let child = jobs
            .insert_job_run("task_auto_pipeline", 1, Utc::now(), None, None)
            .unwrap();
        let task = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Cancelled local drain candidate".into(),
                plan: "Resume the existing candidate".into(),
                complexity: TaskComplexity::Low,
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap();
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(
                &task.id,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::InProgress),
                    job_run_id: Some(child.run_id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        let mut state = PipelineState::new(parent.run_id.clone(), parent.job_id.clone(), json!({}));
        state.record_child_dispatch(ChildDispatch::submitted(
            child.run_id.clone(),
            child.job_id.clone(),
            "invoke_detached".into(),
            false,
            false,
            Utc::now(),
        ));
        // A persisted state distinguishes an admitted coordinator from a
        // never-started queued run, without starting a real worker.
        jobs.write_run_state(&parent.run_id, &state).unwrap();

        let reason = "host maintenance";
        let forced_runs = if stop_admissions {
            let stopped = orbit_core::app::run::stop_workspace_auto_admissions(
                &runtime,
                DrainAdmissionsStopRequest {
                    actor: "operator",
                    source: "fixture",
                    reason: Some(reason),
                    claim_token: None,
                    force: true,
                },
            )
            .unwrap();
            assert_eq!(stopped.outcome, DrainAdmissionsStopOutcome::ForceCancelled);
            assert_eq!(stopped.coordinators.len(), 1);
            let change = &stopped.coordinators[0];
            assert!(change.remaining_children.is_empty());
            assert!(change.unstopped_children.is_empty());
            change.forced_runs.clone()
        } else {
            let cancelled = orbit_core::app::run::cancel_job_run_with_options_and_policy(
                &runtime,
                &parent.run_id,
                "operator",
                "fixture",
                Some(reason),
                true,
                block,
            )
            .unwrap();
            assert_eq!(cancelled.outcome, JobRunCancelOutcome::Cancelled);
            assert!(cancelled.unstopped_children.is_empty());
            cancelled.forced_runs
        };

        assert_eq!(forced_runs.as_slice(), std::slice::from_ref(&child.run_id));
        for run in [&parent.run_id, &child.run_id] {
            assert_eq!(
                jobs.get_job_run(run).unwrap().unwrap().state,
                JobRunState::Cancelled
            );
        }
        let task = task::get_task(runtime.stored(), &task.id).unwrap();
        assert_eq!(
            task.status, expected,
            "forced cancellation must honor the task policy"
        );
        assert_eq!(task.plan, "Resume the existing candidate");
        assert_eq!(task.job_run_id.as_deref(), Some(child.run_id.as_str()));
        let policy = jobs
            .read_run_state(&child.run_id)
            .unwrap()
            .unwrap()
            .task_cancellation_policy
            .unwrap();
        assert_eq!(policy.block, block);
        assert!(policy.note.contains(reason));
    }
}

#[test]
fn a_queued_drain_stop_records_the_operators_reason() {
    if !super::dispatch_admission::isolated(
        "drain_cancel::a_queued_drain_stop_records_the_operators_reason",
    ) {
        return;
    }
    for reason in [Some("close admissions"), None] {
        let (_root, runtime) = setup_runtime(false);
        let jobs = orbit_core::runtime::JobRuns::shared(
            runtime.stored().sqlite_store().unwrap(),
            runtime.base().workspace_id().unwrap(),
        );
        // A pending coordinator with no persisted state was never admitted: it is queued.
        let run = jobs
            .insert_job_run(
                "workspace_auto_pipeline",
                1,
                Utc::now(),
                Some(json!({})),
                None,
            )
            .unwrap();

        let stopped = orbit_core::app::run::stop_workspace_auto_admissions(
            &runtime,
            DrainAdmissionsStopRequest {
                actor: "operator",
                source: "fixture",
                reason,
                claim_token: None,
                force: false,
            },
        )
        .unwrap();
        assert_eq!(stopped.outcome, DrainAdmissionsStopOutcome::CancelledQueued);
        assert_eq!(stopped.coordinators.len(), 1);
        assert_eq!(
            stopped.coordinators[0].outcome,
            DrainAdmissionsStopOutcome::CancelledQueued
        );
        assert_eq!(
            jobs.get_job_run(&run.run_id).unwrap().unwrap().state,
            JobRunState::Cancelled
        );

        let provenance = jobs
            .read_run_state(&run.run_id)
            .unwrap()
            .unwrap()
            .task_cancellation_policy
            .unwrap()
            .provenance
            .unwrap();
        assert_eq!(provenance.actor, "operator");
        assert_eq!(provenance.reason.as_deref(), reason);

        let requests = orbit_core::app::audit::list_audit_events(
            runtime.stored(),
            None,
            Some("pipeline.run.cancel.requested".into()),
            None,
            None,
            100,
        )
        .unwrap()
        .into_iter()
        .filter_map(|row| {
            serde_json::from_str::<serde_json::Value>(row.arguments_json.as_deref()?).ok()
        })
        .filter(|arguments| arguments["run_id"].as_str() == Some(run.run_id.as_str()))
        .collect::<Vec<_>>();
        assert_eq!(requests.len(), 1, "one request cancels the queued run");
        assert_eq!(requests[0]["reason"].as_str(), reason);
    }
}

#[test]
fn cancelling_run_moves_task_with_merged_pr_to_review_and_returns_unlanded_to_backlog() {
    if !super::dispatch_admission::isolated(
        "drain_cancel::cancelling_run_moves_task_with_merged_pr_to_review_and_returns_unlanded_to_backlog",
    ) {
        return;
    }
    let (_root, runtime) = setup_runtime(false);
    let forge = Arc::new(CancelPrForge::default());
    let runtime = orbit_core::runtime::with_task_pr_forge(runtime, forge.clone());

    // Case 1: task links PR #1034, which was merged outside Orbit while the run still owned it.
    let (merged_task, merged_run) =
        couple_pending_run(&runtime, "task_pr_pipeline", Some(1034), None);
    let merge_commit = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
    forge.merged.lock().unwrap().insert(
        1034,
        MergedPullRequest {
            pull: ForgePullRequest {
                number: 1034,
                head_branch: format!("orbit/{merged_task}-0123abcd"),
                body: format!("Delivers {merged_task}."),
                author: "orbit-bot".into(),
            },
            url: "https://github.com/owner/repo/pull/1034".into(),
            base_branch: "main".into(),
            head_sha: "0123456789abcdef0123456789abcdef01234567".into(),
            merge_commit: merge_commit.into(),
            merged_at: Utc::now(),
        },
    );

    let cancelled = orbit_core::app::run::cancel_job_run_with_options_and_policy(
        &runtime,
        &merged_run,
        "resident",
        "orbit.pipeline.cancel",
        None,
        false,
        false,
    )
    .expect("cancel run with merged PR");
    assert_eq!(cancelled.outcome, JobRunCancelOutcome::Cancelled);

    let after_merged = task::get_task(runtime.stored(), &merged_task).expect("merged task");
    assert_eq!(after_merged.status, TaskStatus::Review);
    assert_eq!(after_merged.github_pr_number(), Some("1034"));
    assert_eq!(
        after_merged.external_refs[0].url.as_deref(),
        Some("https://github.com/owner/repo/pull/1034")
    );
    assert!(
        after_merged.execution_summary.contains("#1034")
            && after_merged.execution_summary.contains(merge_commit),
        "execution summary records landing evidence: {}",
        after_merged.execution_summary
    );
    let history = task::get_task_history(runtime.stored(), &merged_task).expect("task history");
    let entry = history.last().expect("cancel history");
    assert_eq!(entry.event, "workflow_run_cancelled");
    assert_eq!(entry.from_status, Some(TaskStatus::InProgress));
    assert_eq!(entry.to_status, Some(TaskStatus::Review));
    assert_eq!(entry.transition_run_id(), Some(merged_run.as_str()));
    let note = entry.note.as_deref().expect("status note");
    assert!(
        note.contains("#1034") && note.contains(merge_commit) && note.contains("main"),
        "status note records merge evidence: {note}"
    );

    // Normal evidence-bound completion now reaches Done from Review.
    let settled = task::settle_externally_merged_task(&runtime, &merged_task)
        .expect("review task with merged PR settles to done");
    assert_eq!(settled.pr_number, 1034);
    assert_eq!(
        task::get_task(runtime.stored(), &merged_task)
            .unwrap()
            .status,
        TaskStatus::Done
    );

    // Case 2: task links an open (unmerged) PR -> still returns to Backlog.
    let (open_task, open_run) = couple_pending_run(&runtime, "task_pr_pipeline", Some(1035), None);
    forge.open.lock().unwrap().insert(
        1035,
        ForgePullRequest {
            number: 1035,
            head_branch: format!("orbit/{open_task}-0123abcd"),
            body: format!("Delivers {open_task}."),
            author: "orbit-bot".into(),
        },
    );
    orbit_core::app::run::cancel_job_run_with_options_and_policy(
        &runtime,
        &open_run,
        "resident",
        "orbit.pipeline.cancel",
        None,
        false,
        false,
    )
    .expect("cancel run with open PR");
    assert_eq!(
        task::get_task(runtime.stored(), &open_task).unwrap().status,
        TaskStatus::Backlog
    );

    // Case 3: task has no PR at all -> still returns to Backlog.
    let (plain_task, plain_run) = couple_pending_run(&runtime, "task_pr_pipeline", None, None);
    orbit_core::app::run::cancel_job_run_with_options_and_policy(
        &runtime,
        &plain_run,
        "resident",
        "orbit.pipeline.cancel",
        None,
        false,
        false,
    )
    .expect("cancel run without PR");
    assert_eq!(
        task::get_task(runtime.stored(), &plain_task)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );

    // Case 4: forge read failure during cancellation falls back to Backlog rather than failing.
    let (error_task, error_run) =
        couple_pending_run(&runtime, "task_pr_pipeline", Some(1036), None);
    *forge.fail_lookup.lock().unwrap() = true;
    orbit_core::app::run::cancel_job_run_with_options_and_policy(
        &runtime,
        &error_run,
        "resident",
        "orbit.pipeline.cancel",
        None,
        false,
        false,
    )
    .expect("cancel run when forge errors");
    assert_eq!(
        task::get_task(runtime.stored(), &error_task)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );
}

#[test]
fn cancelling_run_ignores_linked_merged_pr_off_target_branch_or_unrelated_to_task() {
    if !super::dispatch_admission::isolated(
        "drain_cancel::cancelling_run_ignores_linked_merged_pr_off_target_branch_or_unrelated_to_task",
    ) {
        return;
    }
    let (_root, runtime) = setup_runtime(false);
    let forge = Arc::new(CancelPrForge::default());
    let runtime = orbit_core::runtime::with_task_pr_forge(runtime, forge.clone());
    let merged_pr =
        |number: u64, head_branch: String, body: String, base_branch: &str| MergedPullRequest {
            pull: ForgePullRequest {
                number,
                head_branch,
                body,
                author: "orbit-bot".into(),
            },
            url: format!("https://github.com/owner/repo/pull/{number}"),
            base_branch: base_branch.into(),
            head_sha: "0123456789abcdef0123456789abcdef01234567".into(),
            merge_commit: "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678".into(),
            merged_at: Utc::now(),
        };

    // The task's own delivery PR merged into a side branch, not the target.
    let (side_task, side_run) = couple_pending_run(&runtime, "task_pr_pipeline", Some(1040), None);
    forge.merged.lock().unwrap().insert(
        1040,
        merged_pr(
            1040,
            format!("orbit/{side_task}-0123abcd"),
            format!("Delivers {side_task}."),
            "feature/side-branch",
        ),
    );

    // A merged PR on the target branch that does not deliver the task.
    let (other_task, other_run) =
        couple_pending_run(&runtime, "task_pr_pipeline", Some(1041), None);
    forge.merged.lock().unwrap().insert(
        1041,
        merged_pr(
            1041,
            "orbit/ORB-1-0123abcd".into(),
            "Delivers ORB-1.".into(),
            "main",
        ),
    );

    for (task_id, run_id) in [(&side_task, &side_run), (&other_task, &other_run)] {
        orbit_core::app::run::cancel_job_run_with_options_and_policy(
            &runtime,
            run_id,
            "resident",
            "orbit.pipeline.cancel",
            None,
            false,
            false,
        )
        .expect("cancel run with non-delivery merged PR");
        assert_eq!(
            task::get_task(runtime.stored(), task_id).unwrap().status,
            TaskStatus::Backlog,
            "{task_id} returns to backlog"
        );
    }
}

#[test]
fn cancelling_run_ignores_linked_merged_pr_from_non_delivery_author() {
    if !super::dispatch_admission::isolated(
        "drain_cancel::cancelling_run_ignores_linked_merged_pr_from_non_delivery_author",
    ) {
        return;
    }
    let (_root, runtime) = setup_runtime(false);
    let forge = Arc::new(CancelPrForge::default());
    let runtime = orbit_core::runtime::with_task_pr_forge(runtime, forge.clone());
    let merge_commit = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
    let merged_pr = |number: u64, task_id: &str, author: &str| MergedPullRequest {
        pull: ForgePullRequest {
            number,
            head_branch: format!("orbit/{task_id}-0123abcd"),
            body: format!("Delivers {task_id}."),
            author: author.into(),
        },
        url: format!("https://github.com/owner/repo/pull/{number}"),
        base_branch: "main".into(),
        head_sha: "0123456789abcdef0123456789abcdef01234567".into(),
        merge_commit: merge_commit.into(),
        merged_at: Utc::now(),
    };

    // Right base, head and body, but authored by someone other than the
    // authenticated login (`orbit-bot`): settlement refuses it, so cancellation
    // leaves the task in Backlog with its candidate available.
    let (stranger_task, stranger_run) =
        couple_pending_run(&runtime, "task_pr_pipeline", Some(1050), None);
    forge
        .merged
        .lock()
        .unwrap()
        .insert(1050, merged_pr(1050, &stranger_task, "someone-else"));
    orbit_core::app::run::cancel_job_run_with_options_and_policy(
        &runtime,
        &stranger_run,
        "resident",
        "orbit.pipeline.cancel",
        None,
        false,
        false,
    )
    .expect("cancel run with non-delivery author merge");
    let stranger = task::get_task(runtime.stored(), &stranger_task).unwrap();
    assert_eq!(stranger.status, TaskStatus::Backlog);
    assert!(
        stranger.execution_summary.trim().is_empty(),
        "no delivery summary: {}",
        stranger.execution_summary
    );

    // The same merge by a delivery identity (case-insensitively) still lands.
    let (bot_task, bot_run) = couple_pending_run(&runtime, "task_pr_pipeline", Some(1051), None);
    forge
        .merged
        .lock()
        .unwrap()
        .insert(1051, merged_pr(1051, &bot_task, "Orbit-Bot"));
    orbit_core::app::run::cancel_job_run_with_options_and_policy(
        &runtime,
        &bot_run,
        "resident",
        "orbit.pipeline.cancel",
        None,
        false,
        false,
    )
    .expect("cancel run with delivery author merge");
    assert_eq!(
        task::get_task(runtime.stored(), &bot_task).unwrap().status,
        TaskStatus::Review
    );
    task::settle_externally_merged_task(&runtime, &bot_task)
        .expect("review task with delivery-author merge settles");
}

#[test]
fn cancelling_run_with_recorded_local_landing_moves_task_to_review() {
    if !super::dispatch_admission::isolated(
        "drain_cancel::cancelling_run_with_recorded_local_landing_moves_task_to_review",
    ) {
        return;
    }
    let (_root, runtime) = setup_runtime(true);
    let (task_id, run_id) = couple_pending_run(&runtime, "task_local_pipeline", None, None);
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
    );
    let run = jobs.get_job_run(&run_id).unwrap().unwrap();

    let commit_sha = "1111111111111111111111111111111111111111";
    let landed_sha = "2222222222222222222222222222222222222222";
    let mut state = PipelineState::new(
        run_id.clone(),
        "task_local_pipeline".into(),
        json!({"task_ids": [task_id]}),
    );
    let commit_out = json!({
        "phase": "commit",
        "task_id": task_id,
        "job_run_id": run_id,
        "decision": "performed",
        "committed": true,
        "base_sha": "0000000000000000000000000000000000000000",
        "commit_sha": commit_sha,
    });
    let merge_out = json!({
        "base": "main",
        "merged": true,
        "landed_commit": landed_sha,
    });
    state.record_step(3, JobRunState::Success, Some(commit_out.clone()), None);
    state.record_pipeline_output("commit", commit_out);
    state.record_step(5, JobRunState::Success, Some(merge_out.clone()), None);
    state.record_pipeline_output("merge", merge_out);
    jobs.write_run_state(&run_id, &state).unwrap();
    for (step_index, target_id) in [(3, "commit"), (5, "merge")] {
        orbit_core::test_support::EngineHost::new(&runtime)
            .complete_job_run_step(
                &run_id,
                &JobRunStepParams {
                    lock_wait_ms: None,
                    step_index,
                    target_type: JobTargetType::Activity,
                    target_id: target_id.into(),
                    started_at: run.created_at,
                    finished_at: run.created_at + chrono::Duration::seconds(1),
                    duration_ms: Some(1000),
                    exit_code: Some(0),
                    agent_response_json: None,
                    state: JobRunState::Success,
                    error_code: None,
                    error_message: None,
                },
            )
            .expect("record step completion");
    }

    orbit_core::app::run::cancel_job_run_with_options_and_policy(
        &runtime,
        &run_id,
        "resident",
        "orbit.pipeline.cancel",
        None,
        false,
        false,
    )
    .expect("cancel run with recorded local landing");

    let after = task::get_task(runtime.stored(), &task_id).unwrap();
    assert_eq!(after.status, TaskStatus::Review);
    assert!(
        after.execution_summary.contains(landed_sha),
        "execution summary records local landed commit: {}",
        after.execution_summary
    );
    let history = task::get_task_history(runtime.stored(), &task_id).unwrap();
    let entry = history.last().unwrap();
    assert_eq!(entry.event, "workflow_run_cancelled");
    assert_eq!(entry.to_status, Some(TaskStatus::Review));
    assert!(
        entry
            .note
            .as_deref()
            .is_some_and(|note| note.contains(landed_sha)),
        "note should record landed commit: {:?}",
        entry.note
    );
}

#[test]
fn a_cancel_request_refuses_queued_only_with_force() {
    use orbit_core::app::run::{JobRunCancelOptions, JobRunCancelRequest};

    let refused = JobRunCancelRequest::new(JobRunCancelOptions {
        queued_only: true,
        force: true,
        ..Default::default()
    })
    .expect_err("a queued run has nothing in flight to stop");
    assert!(
        matches!(&refused, OrbitError::InvalidInput(message)
            if message == "queued_only cannot be combined with force"),
        "{refused:?}"
    );
    for (queued_only, force) in [(true, false), (false, true), (false, false)] {
        JobRunCancelRequest::new(JobRunCancelOptions {
            queued_only,
            force,
            ..Default::default()
        })
        .expect("either option alone is a valid request");
    }
}
