//! Requeueing a blocked task whose stopped run held a candidate reports
//! that candidate as the one the next run resumes.

use chrono::Utc;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::TaskReservationReleaseReason;
use orbit_store::contract::{
    AdmissionRunContext, ClaimCandidateRef, ClaimInspection, ClaimRun, ExecutionClaim,
    ExecutionClaimPhase, ExecutionLocation, PreservedClaimCandidate,
};
use orbit_types::task::{
    ExternalRef, GITHUB_PR_EXTERNAL_REF_SYSTEM, TaskDecision, TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::{
    CANDIDATE_HELD_EVENT, FailureHandoffDecision, HeldCandidate, JobRunState, PipelineState,
    TASK_PR_PIPELINE_JOB,
};
use serde_json::json;

use crate::app::run::{finalize_job_run_with_reservation_cleanup, write_run_state};
use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::app::task::TaskAddParams;
use crate::app::task::TaskRecordUpdateParams;
use crate::app::task::TaskRecords;
use crate::app::task::requeue::BacklogReturnOverride;
use crate::app::task::requeue::authentication::{
    authenticate_published_backlog_return, backlog_return_refused_locally,
};
use crate::app::task::requeue::candidate::{
    kept_claim_requeue, preserved_candidate_bound_with, rewrite_strands_candidate,
    task_has_discardable_candidate,
};
use crate::app::task::requeue::operator::{OperatorRequeueDisposition, requeue_task_as_operator};
use crate::app::task::tests::task::{enter_isolated_child, test_runtime};

#[test]
fn requeue_reports_the_candidate_its_stopped_run_held() {
    if !enter_isolated_child(
        module_path!(),
        "requeue_reports_the_candidate_its_stopped_run_held",
    ) {
        return;
    }
    let (_root, runtime) = test_runtime();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Held candidate".into(),
            description: "A run held its candidate before stopping.".into(),
            acceptance_criteria: vec!["The requeue reports the held candidate.".into()],
            ..Default::default()
        },
    )
    .expect("add task");
    let run = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), None, None)
        .expect("insert run");
    finalize_job_run_with_reservation_cleanup(
        &runtime,
        &run.run_id,
        JobRunState::Interrupted,
        Utc::now(),
        Some(1),
        TaskReservationReleaseReason::RunTerminal,
    )
    .expect("stop the run");
    RunLifecycle::apply_task_automation_update(
        &runtime.engine_host(),
        &task.id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Blocked),
            job_run_id: Some(run.run_id.clone()),
            ..Default::default()
        },
    )
    .expect("block the task on the stopped run");

    let head = "a".repeat(40);
    let held = HeldCandidate {
        run_id: run.run_id.clone(),
        machine_id: None,
        branch: "orbit/held-candidate".into(),
        head_sha: head.clone(),
        failed_step_id: "validate".into(),
        durable_ref: Some(format!("refs/orbit/candidates/{}/{}", task.id, run.run_id)),
        carry_failure: None,
        task_spec_digest: task::get_task(runtime.stored(), &task.id)
            .expect("task")
            .spec_digest(),
    };
    runtime
        .stored()
        .stores()
        .task_records()
        .update(
            &task.id,
            TaskRecordUpdateParams {
                actor: "system".into(),
                append_history: vec![TaskHistoryEntry {
                    actor: None,
                    at: Utc::now(),
                    by: "system".into(),
                    event: CANDIDATE_HELD_EVENT.into(),
                    note: Some(held.text()),
                    from_status: None,
                    to_status: None,
                    operation_id: None,
                    decision: Some(TaskDecision::CandidateHeld(held)),
                    surface: None,
                    caller: None,
                }],
                ..Default::default()
            },
        )
        .expect("record the held candidate");

    let requeued = requeue_task_as_operator(
        &runtime,
        &task.id,
        "resume the held candidate",
        OperatorRequeueDisposition::Resume,
        None,
    )
    .expect("requeue the blocked task");
    assert_eq!(requeued["resumes"]["source"], "held", "{requeued:#}");
    assert_eq!(
        requeued["resumes"]["head_sha"],
        head.as_str(),
        "{requeued:#}"
    );
    assert!(
        requeued["next_step"]
            .as_str()
            .expect("next step")
            .contains("candidate its stopped run held"),
        "{requeued:#}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .expect("task")
            .status,
        TaskStatus::Backlog
    );
}

fn setup_blocked_pr_refused(
    runtime: &crate::runtime::Run,
    missing_worktree: &std::path::Path,
) -> (orbit_types::task::Task, String, String, String) {
    let task = task::add_task(
        runtime,
        TaskAddParams {
            title: "Refused blocked PR candidate".into(),
            description: "Original task description.".into(),
            acceptance_criteria: vec!["Original criterion.".into()],
            ..Default::default()
        },
    )
    .expect("add task");
    let run = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run(
            TASK_PR_PIPELINE_JOB,
            1,
            Utc::now(),
            Some(json!({ "task_ids": [task.id] })),
            None,
        )
        .expect("insert run");
    let branch = "orbit/refused-pr-candidate".to_string();
    let head_sha = "b".repeat(40);
    let mut state = PipelineState::new(
        run.run_id.clone(),
        TASK_PR_PIPELINE_JOB.into(),
        json!({ "task_ids": [task.id] }),
    );
    state.pipeline = json!({
        "worktree": {
            "workspace_path": missing_worktree,
        }
    });
    state.record_failure_activity(
        "pr_failure_handoff".into(),
        "validate".into(),
        json!({
            "phase": "failure_handoff",
            "decision": FailureHandoffDecision::BlockedPrRefused.as_str(),
            "task_id": task.id,
            "handoff_run_id": run.run_id,
            "failed_step_id": "validate",
            "branch": branch,
            "head_sha": head_sha,
            "pr_created": false,
            "pr_refused_reason": "pr_required_section_missing",
            "candidate_preserved": true,
            "task_status": "blocked",
            "task_spec_digest": task.spec_digest(),
        }),
    );
    write_run_state(runtime.stored(), &run.run_id, &state).expect("write run state");
    finalize_job_run_with_reservation_cleanup(
        runtime,
        &run.run_id,
        JobRunState::Interrupted,
        Utc::now(),
        Some(1),
        TaskReservationReleaseReason::RunTerminal,
    )
    .expect("stop the run");
    RunLifecycle::apply_task_automation_update(
        &runtime.engine_host(),
        &task.id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Blocked),
            job_run_id: Some(run.run_id.clone()),
            ..Default::default()
        },
    )
    .expect("block the task on the stopped run");
    let task = task::get_task(runtime.stored(), &task.id).expect("reload task");
    (task, run.run_id, branch, head_sha)
}

#[test]
fn requeue_resumes_blocked_pr_refused_with_missing_worktree() {
    if !enter_isolated_child(
        module_path!(),
        "requeue_resumes_blocked_pr_refused_with_missing_worktree",
    ) {
        return;
    }
    let (root, runtime) = test_runtime();
    let missing_worktree = root.path().join("gc-removed-worktree");
    assert!(!missing_worktree.exists());
    let (task, run_id, branch, head_sha) = setup_blocked_pr_refused(&runtime, &missing_worktree);

    let requeued = requeue_task_as_operator(
        &runtime,
        &task.id,
        "resume refused blocked PR candidate",
        OperatorRequeueDisposition::Resume,
        None,
    )
    .expect("requeue blocked_pr_refused task without worktree");
    assert_eq!(requeued["source_run_id"], run_id, "{requeued:#}");
    assert_eq!(
        requeued["resumes"]["source"], "failure_handoff",
        "{requeued:#}"
    );
    assert!(
        requeued["resumes"]["pull_request"].is_null(),
        "{requeued:#}"
    );
    assert_eq!(requeued["resumes"]["branch"], branch, "{requeued:#}");
    assert_eq!(requeued["resumes"]["head_sha"], head_sha, "{requeued:#}");
    let next_step = requeued["next_step"].as_str().expect("next step");
    assert!(
        next_step.contains(&branch) && next_step.contains(&head_sha),
        "{requeued:#}"
    );
    assert!(
        !next_step.contains("no published or kept candidate was recorded"),
        "{requeued:#}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .expect("task")
            .status,
        TaskStatus::Backlog
    );
}

#[test]
fn blocked_pr_refused_backlog_discard_admission_and_post_discard_state() {
    if !enter_isolated_child(
        module_path!(),
        "blocked_pr_refused_backlog_discard_admission_and_post_discard_state",
    ) {
        return;
    }
    let (root, runtime) = test_runtime();
    let missing_worktree = root.path().join("gc-removed-worktree");
    let (task, _run_id, _branch, _head_sha) = setup_blocked_pr_refused(&runtime, &missing_worktree);

    requeue_task_as_operator(
        &runtime,
        &task.id,
        "return to backlog before discarding",
        OperatorRequeueDisposition::Resume,
        None,
    )
    .expect("return blocked_pr_refused task to backlog");
    let task = task::get_task(runtime.stored(), &task.id).expect("backlog task");
    assert_eq!(task.status, TaskStatus::Backlog);
    assert!(task_has_discardable_candidate(&runtime, &task).expect("discardable check"));

    let discarded = requeue_task_as_operator(
        &runtime,
        &task.id,
        "discard refused blocked PR candidate",
        OperatorRequeueDisposition::DiscardCandidate,
        None,
    )
    .expect("discard blocked_pr_refused candidate from backlog");
    assert_eq!(discarded["candidate_discarded"], true, "{discarded:#}");

    let task = task::get_task(runtime.stored(), &task.id).expect("post-discard task");
    assert!(!task_has_discardable_candidate(&runtime, &task).expect("post-discard check"));
    assert!(
        !preserved_candidate_bound_with(&runtime, &task, None, false)
            .expect("post-discard bound check")
    );
    assert!(
        !rewrite_strands_candidate(&runtime, &task, Some("New description."), None)
            .expect("post-discard rewrite check")
    );
}

#[test]
fn blocked_pr_refused_spec_rewrite_strands_and_refuses_stale_resume() {
    if !enter_isolated_child(
        module_path!(),
        "blocked_pr_refused_spec_rewrite_strands_and_refuses_stale_resume",
    ) {
        return;
    }
    let (root, runtime) = test_runtime();
    let missing_worktree = root.path().join("gc-removed-worktree");
    let (task, _run_id, _branch, _head_sha) = setup_blocked_pr_refused(&runtime, &missing_worktree);

    assert!(preserved_candidate_bound_with(&runtime, &task, None, false).expect("bound check"));
    assert!(
        !rewrite_strands_candidate(&runtime, &task, None, None).expect("unchanged rewrite check")
    );
    assert!(
        rewrite_strands_candidate(&runtime, &task, Some("Updated description."), None)
            .expect("description rewrite check")
    );
    assert!(
        rewrite_strands_candidate(&runtime, &task, None, Some(&["Updated criterion.".into()]))
            .expect("criteria rewrite check")
    );

    let updated = runtime
        .stored()
        .stores()
        .task_records()
        .update(
            &task.id,
            TaskRecordUpdateParams {
                actor: "human:test".into(),
                description: Some("Updated description.".into()),
                ..Default::default()
            },
        )
        .expect("update description");
    assert_eq!(
        backlog_return_refused_locally(&runtime, &updated),
        Some(BacklogReturnOverride::DiscardCandidate)
    );
    let err = requeue_task_as_operator(
        &runtime,
        &updated.id,
        "attempt stale resume",
        OperatorRequeueDisposition::Resume,
        None,
    )
    .expect_err("stale resume must be refused");
    let message = err.to_string();
    assert!(
        message.contains("specification changed") && message.contains("--discard-candidate"),
        "{message}"
    );
    let discarded = requeue_task_as_operator(
        &runtime,
        &updated.id,
        "discard stale candidate",
        OperatorRequeueDisposition::DiscardCandidate,
        None,
    )
    .expect("discard stale blocked_pr_refused candidate");
    assert_eq!(discarded["candidate_discarded"], true, "{discarded:#}");
}

fn seed_kept_claim_candidate(
    runtime: &crate::runtime::Run,
    task_id: &str,
    task_spec_digest: String,
) {
    let now = Utc::now().to_rfc3339();
    let claim_id = format!("claim-stale-{task_id}");
    let claim = ExecutionClaim {
        claim_id: claim_id.clone(),
        task_id: task_id.into(),
        request_id: format!("req-stale-{task_id}"),
        executed_on: ExecutionLocation {
            machine_id: "hm_other".into(),
            machine_name: None,
        },
        run_context: AdmissionRunContext {
            run_id: "parent-stale".into(),
            job_name: "workspace_auto_pipeline".into(),
            machine_name: None,
        },
        footprint: Vec::new(),
        reservation_id: format!("res-stale-{task_id}"),
        reservation_expires_at: now.clone(),
        phase: ExecutionClaimPhase::Failed,
        repair: None,
    };
    let inspection = ClaimInspection {
        claim: claim.clone(),
        bound_run: Some(ClaimRun {
            machine_id: "hm_other".into(),
            run_id: "jrun-stale".into(),
        }),
        created_at: now.clone(),
        updated_at: now.clone(),
        last_event: "claim_failed".into(),
        age_seconds: Some(1),
        unresolved_merge_intent: None,
        landing_invalidated: false,
        release: None,
        preserved_candidate: Some(PreservedClaimCandidate {
            candidate: ClaimCandidateRef {
                branch: "orbit/stale-kept-claim".into(),
                head_sha: "c".repeat(40),
                pull_request: None,
                pull_request_head: None,
                source_run_id: Some("jrun-stale".into()),
                failed_step_id: Some("validate".into()),
                published: false,
                durable_ref: Some(format!("refs/orbit/candidates/{task_id}/jrun-stale")),
                carry_failure: None,
                interrupted_review: None,
                landing_stop: None,
                source_claim_id: Some(claim_id.clone()),
                source_machine_id: Some("hm_other".into()),
                landing_handoff_id: None,
            },
            task_spec_digest,
            recorded_at: now.clone(),
        }),
        settlement: None,
        steering: None,
        leaf_run_evidence: None,
        late_leaf_effort: None,
        late_leaf_model: None,
    };
    let conn =
        rusqlite::Connection::open(runtime.base().global_root().join("orbit.db")).expect("open db");
    let ws_id = runtime.base().workspace_id().expect("workspace id");
    for (kind, payload) in [
        (
            "distributed-execution-claim-v1",
            serde_json::to_string(&claim).expect("claim json"),
        ),
        (
            "distributed-claim-lifecycle-v1",
            serde_json::to_string(&inspection).expect("inspection json"),
        ),
    ] {
        conn.execute(
            "INSERT INTO task_coordination_rows \
             (workspace_id, kind, row_id, payload_json, journal_id, created_at) \
             VALUES (?1, ?2, ?3, ?4, 'fixture', ?5)",
            rusqlite::params![ws_id, kind, claim_id, payload, now],
        )
        .expect("insert coordination row");
    }
}

#[test]
fn blocked_pr_refused_with_prior_stale_kept_claim_allows_local_backlog_return() {
    if !enter_isolated_child(
        module_path!(),
        "blocked_pr_refused_with_prior_stale_kept_claim_allows_local_backlog_return",
    ) {
        return;
    }
    let (root, runtime) = test_runtime();
    let missing_worktree = root.path().join("gc-removed-worktree");

    // 1. Create task on spec v1 and settle a prior claim keeping a v1 candidate.
    let task_v1 = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Refused blocked PR after stale kept claim".into(),
            description: "Spec v1 description.".into(),
            acceptance_criteria: vec!["Spec v1 criterion.".into()],
            ..Default::default()
        },
    )
    .expect("add task");
    seed_kept_claim_candidate(&runtime, &task_v1.id, task_v1.spec_digest());

    // 2. Edit the task to spec v2 in backlog without discarding the kept claim.
    let task_v2 = runtime
        .stored()
        .stores()
        .task_records()
        .update(
            &task_v1.id,
            TaskRecordUpdateParams {
                actor: "human:test".into(),
                description: Some("Spec v2 description.".into()),
                ..Default::default()
            },
        )
        .expect("update description to v2");
    assert!(
        kept_claim_requeue(runtime.stored(), &task_v2).is_err(),
        "prior kept claim must be stale on spec v2"
    );

    // 3. Record an owner-local stopped run with a valid blocked_pr_refused checkpoint on v2.
    let run = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run(
            TASK_PR_PIPELINE_JOB,
            1,
            Utc::now(),
            Some(json!({ "task_ids": [task_v2.id] })),
            None,
        )
        .expect("insert run");
    let mut state = PipelineState::new(
        run.run_id.clone(),
        TASK_PR_PIPELINE_JOB.into(),
        json!({ "task_ids": [task_v2.id] }),
    );
    state.pipeline = json!({
        "worktree": {
            "workspace_path": missing_worktree,
        }
    });
    state.record_failure_activity(
        "pr_failure_handoff".into(),
        "validate".into(),
        json!({
            "phase": "failure_handoff",
            "decision": FailureHandoffDecision::BlockedPrRefused.as_str(),
            "task_id": task_v2.id,
            "handoff_run_id": run.run_id,
            "failed_step_id": "validate",
            "branch": "orbit/refused-pr-v2",
            "head_sha": "d".repeat(40),
            "pr_created": false,
            "pr_refused_reason": "pr_required_section_missing",
            "candidate_preserved": true,
            "task_status": "blocked",
            "task_spec_digest": task_v2.spec_digest(),
        }),
    );
    write_run_state(runtime.stored(), &run.run_id, &state).expect("write run state");
    finalize_job_run_with_reservation_cleanup(
        &runtime,
        &run.run_id,
        JobRunState::Interrupted,
        Utc::now(),
        Some(1),
        TaskReservationReleaseReason::RunTerminal,
    )
    .expect("stop the run");
    RunLifecycle::apply_task_automation_update(
        &runtime.engine_host(),
        &task_v2.id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Blocked),
            job_run_id: Some(run.run_id.clone()),
            ..Default::default()
        },
    )
    .expect("block the task on the stopped run");

    let blocked = task::get_task(runtime.stored(), &task_v2.id).expect("reload blocked task");
    assert_eq!(
        backlog_return_refused_locally(&runtime, &blocked),
        None,
        "valid blocked_pr_refused candidate must override prior stale kept claim"
    );
    assert!(
        authenticate_published_backlog_return(&runtime, &blocked).is_ok(),
        "authenticate_published_backlog_return must match backlog_return_refused_locally"
    );

    // Unbound publication still forces DiscardCandidate even alongside blocked_pr_refused.
    let mut with_unbound_pr = blocked.clone();
    with_unbound_pr.external_refs.push(ExternalRef {
        system: GITHUB_PR_EXTERNAL_REF_SYSTEM.into(),
        id: "42".into(),
        url: None,
    });
    assert_eq!(
        backlog_return_refused_locally(&runtime, &with_unbound_pr),
        Some(BacklogReturnOverride::DiscardCandidate),
    );
    assert!(authenticate_published_backlog_return(&runtime, &with_unbound_pr).is_err());

    // Spec mismatch on the blocked_pr_refused candidate still forces DiscardCandidate.
    let mut spec_v3 = blocked.clone();
    spec_v3.description = "Spec v3 description.".into();
    assert_eq!(
        backlog_return_refused_locally(&runtime, &spec_v3),
        Some(BacklogReturnOverride::DiscardCandidate),
    );
    assert!(authenticate_published_backlog_return(&runtime, &spec_v3).is_err());
}
