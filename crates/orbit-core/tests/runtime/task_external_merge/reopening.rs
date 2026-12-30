//! Taking back a close the operator made on the dashboard. The task returns to
//! `review` with its pull request merged, which is what the settlement pass
//! closes, so these run the owner's real passes over it.

use orbit_core::app::task;
use orbit_core::runtime::Run;
use orbit_types::desktop::{
    DesktopCriterionOutcome, DesktopReviewDecision, DesktopReviewVerdict, DesktopTaskFields,
    DesktopTaskOperation, DesktopTaskRequest,
};
use orbit_types::task::{
    CLAIM_REVOKED_EVENT, DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest,
    OPERATOR_TASK_CLOSED_EVENT, OPERATOR_TASK_REOPENED_EVENT, TaskRelation, TaskRelationType,
    reopening_holds,
};

use super::*;

crate::scenario_table!(
    reopening,
    a_reopened_task_stays_open_until_the_operator_moves_it,
    a_reopened_task_is_not_landed,
    only_a_standing_close_from_the_dashboard_is_taken_back,
    a_close_something_was_built_on_is_final,
    a_close_a_task_in_another_workspace_built_on_is_final,
    an_absent_task_folder_blocks_reopening_only_for_an_indexed_dependent,
    operator_reject_archive_and_desktop_end_the_hold_while_refused_writers_stay_refused,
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

fn a_close_a_task_in_another_workspace_built_on_is_final() {
    let fx = Fixture::new();
    let global_root = fx.runtime.base().global_root();
    let other_root =
        tempfile::TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let other_orbit = other_root.path().join(".orbit");
    std::fs::create_dir_all(&other_orbit).unwrap();
    let other = orbit_core::composition::from_roots(&global_root, &other_orbit).unwrap();

    let id = merged_in_review(&fx, 77);
    let dependent = task::add_task(
        &other,
        task::TaskAddParams {
            title: "Builds on another workspace task".into(),
            description: "Needs the prerequisite in the first workspace.".into(),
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
    let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
        &orbit_store::maintenance::task_registry::task_registry_path(&global_root),
    )
    .unwrap();
    let binding = registry.find_task_binding(&dependent).unwrap().unwrap();
    let envelope_path = binding
        .canonical_path
        .join(orbit_types::task::TASK_ENVELOPE_FILE_NAME);
    let omit_generated_dependency = || {
        let mut projection: orbit_types::task::TaskEnvelopeV2 =
            serde_yaml::from_slice(&std::fs::read(&envelope_path).unwrap()).unwrap();
        projection.relations.clear();
        registry
            .replace_task_index(&binding.partition_id, &projection)
            .unwrap();
    };
    let generated_dependents = || {
        registry
            .relation_sources_for_target(TaskRelationType::BlockedBy, &id)
            .unwrap()
    };

    close(&fx, &id);
    omit_generated_dependency();
    // A waiting dependent permits reopening even when its projection is stale.
    reopen(&fx, &id).unwrap();
    assert!(generated_dependents().is_empty());
    close(&fx, &id);

    task::update_task_with_identity(
        &other,
        &dependent,
        task::TaskUpdateParams {
            status: Some(InProgress),
            execution_summary: Some("Started in the other workspace.".into()),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    let refused = reopen(&fx, &id).unwrap_err();
    assert!(refused.contains(&dependent), "{refused}");
    assert_eq!(fx.status(&id), Done);

    omit_generated_dependency();
    let refused = reopen(&fx, &id).unwrap_err();
    assert!(refused.contains(&dependent), "{refused}");
    assert_eq!(fx.status(&id), Done);
    assert!(generated_dependents().is_empty());

    // YAML escape spelling does not hide the canonical dependency.
    let original = std::fs::read_to_string(&envelope_path).unwrap();
    let mut chars = id.chars();
    let first = chars.next().unwrap();
    let escaped = format!("target: \"\\x{:02x}{}\"", u32::from(first), chars.as_str());
    let alternate = original.replace(&format!("target: {id}"), &escaped);
    assert_ne!(alternate, original);
    std::fs::write(&envelope_path, alternate.as_bytes()).unwrap();
    let refused = reopen(&fx, &id).unwrap_err();
    assert!(
        refused.contains(&dependent) && refused.contains("has started"),
        "{refused}"
    );
    assert_eq!(std::fs::read(&envelope_path).unwrap(), alternate.as_bytes());
    assert!(generated_dependents().is_empty());

    // A registered folder with a missing envelope still needs investigation.
    std::fs::remove_file(envelope_path).unwrap();
    assert!(binding.canonical_path.is_dir());
    let unreadable = reopen(&fx, &id).unwrap_err();
    assert!(
        unreadable.contains(&dependent)
            && unreadable.contains("envelope")
            && !unreadable.contains("task.yaml")
            && fx.status(&id) == Done,
        "unreadable dependent must fail closed: {unreadable}"
    );
}

fn an_absent_task_folder_blocks_reopening_only_for_an_indexed_dependent() {
    let fx = Fixture::new();
    let id = merged_in_review(&fx, 78);
    let dependent = task::add_task(
        &fx.runtime,
        task::TaskAddParams {
            title: "A registered dependency".into(),
            description: "Needs the prerequisite task.".into(),
            plan: "Build on the prerequisite.".into(),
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
    let global_root = fx.runtime.base().global_root();
    let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
        &orbit_store::maintenance::task_registry::task_registry_path(&global_root),
    )
    .unwrap();
    let binding = registry.find_task_binding(&dependent).unwrap().unwrap();
    let envelope_path = binding
        .canonical_path
        .join(orbit_types::task::TASK_ENVELOPE_FILE_NAME);
    let mut projection: orbit_types::task::TaskEnvelopeV2 =
        serde_yaml::from_slice(&std::fs::read(envelope_path).unwrap()).unwrap();

    close(&fx, &id);
    std::fs::rename(
        &binding.canonical_path,
        binding.canonical_path.with_extension("moved-for-test"),
    )
    .unwrap();
    let refused = reopen(&fx, &id).unwrap_err();
    assert!(
        refused.contains(&format!("indexed dependent {dependent}")) && fx.status(&id) == Done,
        "the missing indexed dependent must block reopening: {refused}"
    );

    projection.relations.clear();
    registry
        .replace_task_index(&binding.partition_id, &projection)
        .unwrap();
    reopen(&fx, &id).unwrap();
    assert_eq!(fx.status(&id), Review);
    assert!(registry.find_task_binding(&dependent).unwrap().is_some());
    assert!(!binding.canonical_path.exists());
}

fn reopened_in_review(fx: &Fixture, number: u64) -> String {
    let id = merged_in_review(fx, number);
    close(fx, &id);
    reopen(fx, &id).unwrap();
    assert_eq!(fx.status(&id), Review);
    let history = task::get_task_history(fx.runtime.stored(), &id).unwrap();
    assert!(reopening_holds(&history));
    id
}

fn session_for(operator: bool) -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: [if operator {
            McpCapability::Operator
        } else {
            McpCapability::Agent
        }]
        .into_iter()
        .collect(),
        ..Default::default()
    }
}

fn operator_reject_archive_and_desktop_end_the_hold_while_refused_writers_stay_refused() {
    let _env = orbit_common::test_env::scoped([
        ("ORBIT_AGENT_NAME", None::<&str>),
        ("ORBIT_AGENT_MODEL", None::<&str>),
        ("ORBIT_MANAGED_RUN_CONTEXT", None::<&str>),
        ("ORBIT_TASK_ACTOR_KIND", None::<&str>),
    ]);
    let fx = Fixture::new();

    // 1. Dashboard reject: non-operator and bare reject_task stay refused;
    // operator succeeds and ends the hold.
    let id = reopened_in_review(&fx, 81);
    let refused = press(
        &fx.runtime,
        false,
        "reject",
        &id,
        task::DashboardAction::Reject {
            id: id.clone(),
            note: "Non-operator reject".into(),
            comment: None,
        },
    )
    .unwrap_err();
    assert!(refused.contains("the operator reopened"), "{refused}");
    let refused = task::reject_task(fx.runtime.host(), &id, "Automation reject".into(), None)
        .unwrap_err()
        .to_string();
    assert!(refused.contains("the operator reopened"), "{refused}");
    assert_eq!(fx.status(&id), Review);
    press(
        &fx.runtime,
        true,
        "reject",
        &id,
        task::DashboardAction::Reject {
            id: id.clone(),
            note: "Operator reject".into(),
            comment: None,
        },
    )
    .unwrap();
    assert_eq!(fx.status(&id), TaskStatus::Rejected);
    assert!(!reopening_holds(
        &task::get_task_history(fx.runtime.stored(), &id).unwrap()
    ));

    // 2. Plain archive (without force): non-operator stays refused;
    // operator succeeds and ends the hold.
    let id = reopened_in_review(&fx, 82);
    let refused = press(
        &fx.runtime,
        false,
        "archive",
        &id,
        task::DashboardAction::Archive {
            id: id.clone(),
            force: false,
        },
    )
    .unwrap_err();
    assert!(refused.contains("the operator reopened"), "{refused}");
    assert_eq!(fx.status(&id), Review);
    press(
        &fx.runtime,
        true,
        "archive",
        &id,
        task::DashboardAction::Archive {
            id: id.clone(),
            force: false,
        },
    )
    .unwrap();
    assert_eq!(fx.status(&id), TaskStatus::Archived);
    assert!(!reopening_holds(
        &task::get_task_history(fx.runtime.stored(), &id).unwrap()
    ));

    // 3. Decision answer reject by human operator succeeds and ends the hold.
    let id = reopened_in_review(&fx, 83);
    let current = task::get_task(fx.runtime.stored(), &id).unwrap();
    let request = DecisionRequest::new(
        id.clone(),
        DecisionGate::ReviewApproval,
        vec![
            DecisionAnswer::plain("approve", "Approve", "Approve the task."),
            DecisionAnswer::plain("reject", "Reject", "Reject the task."),
        ],
        DecisionBinding::for_task(&current, None),
        "dashboard".into(),
        Utc::now(),
    );
    EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &id,
            TaskAutomationUpdate {
                append_history: vec![request.history_entry("system")],
                ..Default::default()
            },
        )
        .unwrap();
    task::answer_decision_request_as_human(
        &fx.runtime,
        &request.id,
        "reject",
        Some("Rejected after reopening.".into()),
        "operator".into(),
        Some("dashboard".into()),
    )
    .unwrap();
    assert_eq!(fx.status(&id), TaskStatus::Rejected);
    assert!(!reopening_holds(
        &task::get_task_history(fx.runtime.stored(), &id).unwrap()
    ));

    // 4. Desktop edit to rejected: agent stays refused; operator succeeds and ends the hold.
    let id = reopened_in_review(&fx, 84);
    let agent = session_for(false);
    let operator = session_for(true);
    let revision = task::desktop_task_snapshot(&fx.runtime, &id, &operator)
        .unwrap()
        .revision;
    let edit_rejected = |request_id: &str| DesktopTaskRequest {
        request_id: request_id.into(),
        operation: DesktopTaskOperation::Edit {
            id: id.clone(),
            expected_revision: revision.clone(),
            fields: DesktopTaskFields {
                status: Some(TaskStatus::Rejected),
                ..Default::default()
            },
        },
    };
    let refused = task::desktop_task_write(
        &fx.runtime,
        edit_rejected("agent-edit-rejected"),
        None,
        None,
        &agent,
    )
    .unwrap_err()
    .to_string();
    assert!(refused.contains("the operator reopened"), "{refused}");
    assert_eq!(fx.status(&id), Review);
    task::desktop_task_write(
        &fx.runtime,
        edit_rejected("operator-edit-rejected"),
        None,
        None,
        &operator,
    )
    .unwrap();
    assert_eq!(fx.status(&id), TaskStatus::Rejected);
    assert!(!reopening_holds(
        &task::get_task_history(fx.runtime.stored(), &id).unwrap()
    ));

    // 5. Desktop review completion: agent stays refused; operator succeeds and ends the hold.
    let id = fx.add_task("Desktop completion after reopen", Review, &[]);
    let jobs = fx.runtime.stored().stores().jobs();
    let run_id = jobs
        .insert_job_run("delivery_pipeline", 1, Utc::now(), None, None)
        .unwrap()
        .run_id;
    jobs.mark_job_run_running(&run_id, Utc::now(), std::process::id())
        .unwrap();
    jobs.finalize_job_run(&run_id, JobRunState::Success, Utc::now(), None)
        .unwrap();
    task::update_task_with_identity(
        &fx.runtime,
        &id,
        task::TaskUpdateParams {
            tags: Some(vec!["no-diff-expected".into()]),
            acceptance_criteria: Some(vec!["Done.".into()]),
            execution_summary: Some("Outcome: success".into()),
            job_run_id: Some(Some(run_id.clone())),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    close(&fx, &id);
    reopen(&fx, &id).unwrap();
    assert_eq!(fx.status(&id), Review);
    let revision = task::desktop_task_snapshot(&fx.runtime, &id, &operator)
        .unwrap()
        .revision;
    let complete_req = |request_id: &str| DesktopTaskRequest {
        request_id: request_id.into(),
        operation: DesktopTaskOperation::Review {
            id: id.clone(),
            expected_revision: revision.clone(),
            complete: true,
            verdict: DesktopReviewVerdict {
                decision: DesktopReviewDecision::Accept,
                rationale: "Accepted by operator.".into(),
                criteria: vec![DesktopCriterionOutcome {
                    criterion: "Done.".into(),
                    met: true,
                    evidence: vec!["execution_summary".into()],
                }],
                evidence: vec!["execution_summary".into()],
                expected_run_id: Some(run_id.clone()),
                expected_head: None,
            },
        },
    };
    task::desktop_task_write(
        &fx.runtime,
        complete_req("agent-desktop-complete"),
        None,
        None,
        &agent,
    )
    .expect_err("agent cannot complete a task via desktop");
    assert_eq!(fx.status(&id), Review);
    task::desktop_task_write(
        &fx.runtime,
        complete_req("operator-desktop-complete"),
        None,
        None,
        &operator,
    )
    .unwrap();
    assert_eq!(fx.status(&id), Done);
    assert!(!reopening_holds(
        &task::get_task_history(fx.runtime.stored(), &id).unwrap()
    ));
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
