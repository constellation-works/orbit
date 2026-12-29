//! Taking back a close the operator made on the dashboard. The task returns to
//! `review` with its pull request merged, which is what the settlement pass
//! closes, so these run the owner's real passes over it.

use orbit_core::app::task;
use orbit_core::runtime::Run;
use orbit_types::task::{
    CLAIM_REVOKED_EVENT, OPERATOR_TASK_CLOSED_EVENT, OPERATOR_TASK_REOPENED_EVENT, TaskRelation,
    TaskRelationType, reopening_holds,
};

use super::*;

crate::scenario_table!(
    reopening,
    a_reopened_task_stays_open_until_the_operator_moves_it,
    a_reopened_task_is_not_landed,
    only_a_standing_close_from_the_dashboard_is_taken_back,
    a_close_something_was_built_on_is_final,
    a_close_that_ended_a_claim_says_so,
    only_the_operator_reopens
);

/// One dashboard write of `task` in a session that is the operator's or not.
pub(crate) fn press(
    runtime: &Run,
    operator: bool,
    verb: &'static str,
    task: &str,
    action: task::DashboardAction,
) -> Result<(), String> {
    task::exec(
        &orbit_core::composition::core_for_session(
            runtime.clone(),
            orbit_core::app::Session::new(operator),
        ),
        task::Command::dashboard(task::DashboardWrite {
            verb,
            target_id: Some(task.to_string()),
            caller: None,
            role: Some("dashboard".into()),
            model: None,
            detail: json!({}),
            origin: orbit_core::app::DashboardOrigin::default(),
            action,
        }),
    )
    .map(drop)
    .map_err(|error| error.to_string())
}

/// The operator's close of a reviewed task as done, whatever landed for it.
fn close(fx: &Fixture, id: &str) {
    let attempt = |landing: Option<&str>| {
        let request = serde_json::from_value(json!({
            "expected_status": "review",
            "status": "done",
            "review_approval": true,
            "confirmed_runs": [],
            "confirmed_landing": landing,
        }))
        .unwrap();
        let id = id.to_string();
        press(
            &fx.runtime,
            true,
            "close",
            &id.clone(),
            task::DashboardAction::Close { id, request },
        )
    };
    [None, Some("nothing"), Some("unknown")]
        .into_iter()
        .find(|landing| attempt(*landing).is_ok())
        .expect("the operator closes a reviewed task");
    assert_eq!(fx.status(id), Done);
}

pub(super) fn reopen(fx: &Fixture, id: &str) -> Result<(), String> {
    let id = id.to_string();
    press(
        &fx.runtime,
        true,
        "reopen",
        &id.clone(),
        task::DashboardAction::Reopen { id },
    )
}

/// An agent's status change through the tool, with or without documents.
fn agent_moves(fx: &Fixture, id: &str, status: &str, documents: bool) -> Result<(), String> {
    let mut input = json!({"id": id, "status": status});
    if documents {
        input["execution_summary"] = json!("An agent's summary.");
        input["plan"] = json!("An agent's plan.");
    }
    dispatch_tool(
        &fx.runtime,
        "orbit.task.update",
        input,
        None,
        None,
        ToolEntryPoint::Mcp,
        ToolSessionContext {
            effective_capabilities: [McpCapability::Agent].into_iter().collect(),
            ..Default::default()
        },
    )
    .map(drop)
    .map_err(|error| error.to_string())
}

pub(super) fn merged_in_review(fx: &Fixture, number: u64) -> String {
    let id = fx.add_task("Merged and in review", Review, &[number]);
    fx.merge(number, &id, BOT, &fx.base);
    id
}

fn a_reopened_task_stays_open_until_the_operator_moves_it() {
    let fx = Fixture::new();
    let id = merged_in_review(&fx, 71);
    close(&fx, &id);
    reopen(&fx, &id).unwrap();
    assert_eq!(fx.status(&id), Review);

    let recorded = || {
        let rt = fx.runtime.stored();
        (
            task::get_task(rt, &id).unwrap(),
            task::get_task_history(rt, &id).unwrap(),
        )
    };
    let before = recorded();
    // The same pass closes a task nobody reopened.
    let other = merged_in_review(&fx, 72);
    let settled = fx.settle_all();
    let ids: Vec<_> = settled.iter().map(|entry| entry.task_id.as_str()).collect();
    assert_eq!(ids, [other.as_str()]);
    let error = task::settle_externally_merged_task(&fx.runtime, &id)
        .unwrap_err()
        .to_string();
    assert!(error.contains("the operator reopened"), "{error}");
    assert!(error.contains("next close on the dashboard"), "{error}");

    assert_eq!(recorded(), before, "the passes leave no trace on it");
    for status in [
        "done",
        "backlog",
        "in-progress",
        "blocked",
        "rejected",
        "archived",
    ] {
        agent_moves(&fx, &id, status, true).expect_err(status);
        assert_eq!(
            recorded(),
            before,
            "{status}: a refused move writes nothing"
        );
    }
    // The status alone reaches the store, whose refusal names the reason.
    for status in ["backlog", "blocked", "rejected", "archived"] {
        let refused = agent_moves(&fx, &id, status, false).expect_err(status);
        assert!(refused.contains("the operator reopened"), "{refused}");
        assert_eq!(recorded(), before, "{status}");
    }

    let history = task::get_task_history(fx.runtime.stored(), &id).unwrap();
    let told: Vec<_> = history
        .iter()
        .map(|entry| entry.event.as_str())
        .filter(|event| [OPERATOR_TASK_CLOSED_EVENT, OPERATOR_TASK_REOPENED_EVENT].contains(event))
        .collect();
    assert_eq!(
        told,
        [OPERATOR_TASK_CLOSED_EVENT, OPERATOR_TASK_REOPENED_EVENT]
    );
    assert!(reopening_holds(&history));

    // The operator's next close is the answer.
    close(&fx, &id);
    let history = task::get_task_history(fx.runtime.stored(), &id).unwrap();
    assert!(!reopening_holds(&history));
}

/// A delivery with completion authority and green checks lands on the owner's
/// next pass, unless the operator reopened its task.
fn a_reopened_task_is_not_landed() {
    let (fx, forge, id) = mergeability_land(&[], Mergeable);
    auto_landing::delivery_run(&fx, &id, "done", JobRunState::Success, None);
    auto_landing::observe_passed(&fx, &id);
    close(&fx, &id);
    reopen(&fx, &id).unwrap();
    let before = task::get_task_history(fx.runtime.stored(), &id).unwrap();
    assert!(
        task::land_completion_authorized_tasks(&fx.runtime)
            .unwrap()
            .is_empty()
    );
    assert!(forge.merges().is_empty());
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &id).unwrap(),
        before
    );
    assert_eq!(fx.status(&id), Review);
}

fn only_a_standing_close_from_the_dashboard_is_taken_back() {
    let fx = Fixture::new();
    let settled = merged_in_review(&fx, 73);
    assert_eq!(fx.settle_all().len(), 1);
    let open = fx.add_task("Still in review", Review, &[]);
    let twice = merged_in_review(&fx, 74);
    close(&fx, &twice);
    reopen(&fx, &twice).unwrap();
    for (id, status) in [(&settled, Done), (&open, Review), (&twice, Review)] {
        let history = task::get_task_history(fx.runtime.stored(), id).unwrap();
        let refused = reopen(&fx, id).unwrap_err();
        assert!(refused.contains("cannot be reopened"), "{refused}");
        assert_eq!(fx.status(id), status);
        assert_eq!(
            task::get_task_history(fx.runtime.stored(), id).unwrap(),
            history
        );
    }
}

fn a_close_something_was_built_on_is_final() {
    let fx = Fixture::new();
    let id = merged_in_review(&fx, 75);
    let dependent = task::add_task(
        &fx.runtime,
        task::TaskAddParams {
            title: "Builds on it".into(),
            description: "Needs the first task.".into(),
            plan: "Build on it.".into(),
            status: Some(TaskStatus::Backlog),
            relations: vec![TaskRelation {
                relation_type: TaskRelationType::BlockedBy,
                target: id.clone(),
                regression: None,
            }],
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    close(&fx, &id);
    // Waiting for it is not building on it.
    reopen(&fx, &id).unwrap();
    close(&fx, &id);
    agent_moves(&fx, &dependent, "in-progress", true).unwrap();
    let refused = reopen(&fx, &id).unwrap_err();
    assert!(refused.contains(&dependent), "{refused}");
    assert_eq!(fx.status(&id), Done);
}

fn a_close_that_ended_a_claim_says_so() {
    let fx = Fixture::new();
    let id = fx.add_task("Closed with its claim", Review, &[]);
    orbit_engine::RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&fx.runtime),
        &id,
        orbit_engine::TaskAutomationUpdate {
            status: Some(Done),
            execution_summary: Some("Outcome: success".into()),
            status_event: Some(CLAIM_REVOKED_EVENT.into()),
            ..Default::default()
        },
    )
    .unwrap();
    let refused = reopen(&fx, &id).unwrap_err();
    assert!(refused.contains("ended a worker's claim"), "{refused}");
    assert_eq!(fx.status(&id), Done);
}

fn only_the_operator_reopens() {
    let fx = Fixture::new();
    let id = merged_in_review(&fx, 76);
    close(&fx, &id);
    let action = task::DashboardAction::Reopen { id: id.clone() };
    press(&fx.runtime, false, "reopen", &id, action).unwrap_err();
    for status in ["review", "backlog"] {
        agent_moves(&fx, &id, status, true).expect_err(status);
    }
    assert_eq!(fx.status(&id), Done);
}
