//! The shared requeue count fails closed: an unreadable count refuses a final-recovery requeue.

use orbit_types::task::TaskStatus;
use serde_json::json;

use crate::app::task;
use crate::app::task::final_recovery::apply::{apply_final_recovery, final_recovery_revision};
use crate::app::task::final_recovery::requeue_count::FAIL_REQUEUE_COUNT_READ;
use crate::app::task::tests::task::{enter_isolated_child, test_runtime};
use crate::app::task::{
    FINAL_RECOVERY_REQUEUED_EVENT, FinalRecoveryCompletion, FinalRecoveryRequest,
    FinalRecoveryRequeueBound,
};
use crate::app::task::{TaskAddParams, TaskUpdateParams};

/// Fault injection is necessary: no public input makes the shared requeue
/// count unreadable while the rest of the task stays readable.
#[test]
fn an_unreadable_requeue_count_refuses_the_requeue_and_records_nothing() {
    if !enter_isolated_child(
        module_path!(),
        "an_unreadable_requeue_count_refuses_the_requeue_and_records_nothing",
    ) {
        return;
    }
    let (root, runtime) = test_runtime();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Requeue under an unreadable count".to_string(),
            description: "Exercise the requeue bound.".to_string(),
            acceptance_criteria: vec!["The requeue fails closed.".to_string()],
            plan: "1) implement".to_string(),
            ..Default::default()
        },
    )
    .expect("add task");
    let task = task::update_task(
        &runtime,
        &task.id,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .expect("start task");
    let request = FinalRecoveryRequest {
        task_id: task.id.clone(),
        run_id: "jrun-20261021-0100-t1".to_string(),
        observed: final_recovery_revision(runtime.stored(), &task).expect("observe"),
        repo_root: root.path().join("repo"),
        base_ref: "main".to_string(),
        completion: FinalRecoveryCompletion::Review,
        requeue_bound: FinalRecoveryRequeueBound::default(),
    };
    let comments_before = task::get_task_comments(runtime.stored(), &task.id)
        .expect("comments")
        .len();

    FAIL_REQUEUE_COUNT_READ.with(|fail| fail.set(true));
    let error = apply_final_recovery(
        &runtime,
        &request,
        Some(&json!({"decision": "requeue", "reason": "the host is back"})),
    )
    .expect_err("an unreadable count must refuse the requeue")
    .to_string();
    assert!(
        error.contains("injected requeue count read failure"),
        "{error}"
    );
    let after = task::get_task(runtime.stored(), &task.id).expect("read task");
    assert_eq!(after.status, TaskStatus::InProgress, "nothing was requeued");
    assert_eq!(
        task::get_task_comments(runtime.stored(), &task.id)
            .expect("comments")
            .len(),
        comments_before,
        "nothing was recorded"
    );
    assert!(
        !task::get_task_history(runtime.stored(), &task.id)
            .expect("history")
            .iter()
            .any(|entry| entry.event == FINAL_RECOVERY_REQUEUED_EVENT),
        "no requeue was recorded"
    );
}
