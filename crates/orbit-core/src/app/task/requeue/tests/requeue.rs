//! Requeueing a blocked task whose stopped run held a candidate reports
//! that candidate as the one the next run resumes.

use chrono::Utc;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::TaskReservationReleaseReason;
use orbit_types::task::{TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{CANDIDATE_HELD_EVENT, HeldCandidate, JobRunState};

use crate::app::run::finalize_job_run_with_reservation_cleanup;
use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::app::task::TaskAddParams;
use crate::app::task::TaskRecordUpdateParams;
use crate::app::task::TaskRecords;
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
