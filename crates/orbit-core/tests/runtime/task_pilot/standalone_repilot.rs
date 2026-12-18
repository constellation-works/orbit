//! Failed standalone repilots hold unchanged requirements after the run ends; a
//! task-dependent failure of a selector-only repilot records no hold.

use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_types::task::{
    TASK_FIELDS_UPDATED_EVENT, TaskDecision, TaskDocumentKind, TaskHistoryEntry,
    task_fields_updated_note,
};

use super::admission::append_history;
use super::freshness::apply_explicit_pilot_assessment;
use super::races::apply_input;
use super::*;

fn discover(workspace: &Workspace) -> Value {
    workspace.prepare(&[])
}

fn stale_task(workspace: &Workspace, status: TaskStatus) -> Task {
    let task = workspace.task("standalone failed repilot");
    apply_explicit_pilot_assessment(workspace, &task, false);
    if status == TaskStatus::Backlog {
        task::update_task_as_human(
            &workspace.runtime,
            &task.id,
            TaskUpdateParams {
                status: Some(status),
                ..Default::default()
            },
            "human:fixture".into(),
        )
        .unwrap();
    }
    orbit_core::adapter::tool_execution::run_tool(
        &workspace.runtime,
        "orbit.task.update",
        json!({
            "id": task.id, "model": "codex", "description": "Changed requirements."
        }),
    )
    .unwrap();
    task
}

fn finish_failed_run(workspace: &Workspace, run_id: &str) {
    workspace
        .jobs
        .finalize_job_run_with_outcome(run_id, JobRunState::Failed, Utc::now(), None)
        .unwrap();
}

fn standalone_task_dependent_failures_hold_proposed_and_backlog_repilots() {
    for status in [TaskStatus::Proposed, TaskStatus::Backlog] {
        for malformed_partition in [false, true] {
            let workspace = Workspace::new();
            let task = stale_task(&workspace, status);
            let run_id = workspace.live_run();
            let prepared = workspace.prepare_in_run(&run_id, &[]);
            assert_eq!(prepared["task_ids"], json!([task.id]));
            let mut input = apply_input(&workspace, &prepared);
            input["run_id"] = json!(run_id);
            if malformed_partition {
                input["results"][0]["tasks"] = json!([]);
            } else {
                // Deterministic refusal tied to this task's assessment.
                input["results"][0]["tasks"][0]["context_files_after"] = json!(["file:missing.rs"]);
            }
            let failed = workspace.action("apply_task_pilot_results", input.clone());
            assert_eq!(failed["status"], "failed", "{failed}");
            assert_eq!(failed["applied_count"], 0, "{failed}");
            workspace.action("apply_task_pilot_results", input);
            finish_failed_run(&workspace, &run_id);
            assert_eq!(
                discover(&workspace)["task_ids"],
                json!([]),
                "an unchanged {status:?} task must stay held after standalone failure"
            );
            let history = task::get_task_history(workspace.runtime.stored(), &task.id).unwrap();
            let holds = history
                .iter()
                .filter(|entry| entry.event == "task_pilot_unresolved")
                .collect::<Vec<_>>();
            assert_eq!(holds.len(), 1, "apply replay must not duplicate the hold");
            assert_eq!(
                holds[0].note.as_deref(),
                Some(json!({ "pilot_run_id": run_id }).to_string().as_str()),
                "history views keep showing the same note"
            );
            assert_eq!(
                holds[0].decision,
                Some(TaskDecision::PilotUnresolved {
                    pilot_run_id: run_id.clone()
                })
            );
            assert_eq!(
                workspace.prepare(&[&task.id])["task_ids"],
                json!([task.id]),
                "an explicit operator request can retry unchanged requirements"
            );
            orbit_core::adapter::tool_execution::run_tool(
                &workspace.runtime,
                "orbit.task.update",
                json!({
                    "id": task.id, "model": "codex", "plan": "Administrative update."
                }),
            )
            .unwrap();
            assert_eq!(discover(&workspace)["task_ids"], json!([]));
            // An envelope-only update writes empty typed documents and does not release the hold.
            orbit_core::adapter::tool_execution::run_tool(
                &workspace.runtime,
                "orbit.task.update",
                json!({
                    "id": task.id, "model": "codex", "priority": "low"
                }),
            )
            .unwrap();
            assert_eq!(discover(&workspace)["task_ids"], json!([]));
            let mut edit = json!({"id": task.id, "model": "codex"});
            let expected_spec_doc = if malformed_partition {
                edit["acceptance_criteria"] = json!(["Revised criterion."]);
                TaskDocumentKind::AcceptanceCriteria
            } else {
                edit["description"] = json!("Requirements changed again.");
                TaskDocumentKind::Description
            };
            orbit_core::adapter::tool_execution::run_tool(
                &workspace.runtime,
                "orbit.task.update",
                edit,
            )
            .unwrap();
            let updated_entries: Vec<_> =
                task::get_task_history(workspace.runtime.stored(), &task.id)
                    .unwrap()
                    .into_iter()
                    .filter(|entry| entry.event == TASK_FIELDS_UPDATED_EVENT)
                    .collect();
            let tail = &updated_entries[updated_entries.len() - 3..];
            assert_eq!(
                tail[0].decision,
                Some(TaskDecision::FieldsUpdated {
                    documents: vec![TaskDocumentKind::Plan],
                })
            );
            assert_eq!(tail[0].note.as_deref(), Some("task fields updated: plan"));
            assert_eq!(
                tail[1].decision,
                Some(TaskDecision::FieldsUpdated {
                    documents: Vec::new(),
                })
            );
            assert_eq!(tail[1].note.as_deref(), Some("task fields updated"));
            assert_eq!(
                tail[2].decision,
                Some(TaskDecision::FieldsUpdated {
                    documents: vec![expected_spec_doc],
                })
            );
            assert_eq!(
                tail[2].note.as_deref(),
                Some(TaskDocumentKind::updated_note(&[expected_spec_doc]).as_str())
            );
            let retried = discover(&workspace);
            assert_eq!(retried["task_ids"], json!([task.id]));
            let applied = workspace.action(
                "apply_task_pilot_results",
                apply_input(&workspace, &retried),
            );
            assert_eq!(applied["applied_count"], 1, "{applied}");
            assert_eq!(discover(&workspace)["task_ids"], json!([]));
        }
    }
}

fn standalone_partition_failure_holds_only_task_dependent_repilots() {
    for (code, message, held) in [
        (
            "provider_unavailable",
            "Provider unavailable during inspection.",
            false,
        ),
        (
            "inspection_crew_unavailable",
            "job validation failed: activity crew drawn from `workflow.purpose_crews.task_pilot` \
             cannot be resolved or used",
            false,
        ),
        // A step recorded before the typed code carried the token only in its
        // message, under the generic code.
        (
            "pipeline_step_failed",
            "job validation failed: invalid input: inspection_crew_unavailable: no inspection crew",
            false,
        ),
        // Any other code names its own failure; a quoted token is not read.
        (
            "executor_failed",
            "inspection_crew_unavailable: no inspection crew",
            true,
        ),
        (
            "invalid_response",
            "Task-dependent malformed pilot output.",
            true,
        ),
    ] {
        let workspace = Workspace::new();
        let task = stale_task(&workspace, TaskStatus::Backlog);
        let run_id = workspace.live_run();
        let prepared = workspace.prepare_in_run(&run_id, &[]);
        assert_eq!(prepared["task_ids"], json!([task.id]));
        workspace
            .runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                tx.job_run().put_step(
                    &workspace.runtime.base().workspace_id().unwrap(),
                    &run_id,
                    &orbit_types::workflow::JobRunStep {
                        held_cause: None,
                        step_index: 1,
                        target_type: orbit_types::workflow::JobTargetType::Activity,
                        target_id: "task_pilot".into(),
                        state: JobRunState::Failed,
                        error_code: Some(code.into()),
                        failure_code: None,
                        error_message: Some(message.into()),
                        lock_wait_ms: None,
                        started_at: None,
                        finished_at: None,
                        duration_ms: None,
                        exit_code: Some(1),
                        agent_response_json: None,
                    },
                )
            })
            .unwrap();
        let failed = workspace.action(
            "apply_task_pilot_results",
            json!({
                "workspace_path": workspace.repo, "prepared": prepared,
                "run_id": run_id, "results": [null],
            }),
        );
        assert_eq!(failed["status"], "failed", "{failed}");
        finish_failed_run(&workspace, &run_id);
        assert_eq!(
            discover(&workspace)["task_ids"],
            if held { json!([]) } else { json!([task.id]) },
            "{code}"
        );
        assert_eq!(
            task::get_task_history(workspace.runtime.stored(), &task.id)
                .unwrap()
                .iter()
                .any(|entry| entry.event == "task_pilot_unresolved"),
            held,
            "{code}"
        );
    }
}

/// A selector-only repilot is reselected by a recorded `context_files` edit on
/// a holding-warning assessment while its feasibility rules are current and its
/// description and criteria are unchanged. When it fails on a task-dependent
/// outcome, apply records no `task_pilot_unresolved` hold: the early return in
/// `record_failed_repilots` takes it. The edit still names the receipt, so the
/// next zero-input pass selects the task again. The requirements-change fixture
/// above holds the task instead, and provider and inspection-crew outages stay
/// retryable without a hold.
fn selector_only_failed_repilot_records_no_hold_and_is_reselected() {
    for status in [TaskStatus::Proposed, TaskStatus::Backlog] {
        let workspace = Workspace::new();
        let task = workspace.task("selector only failed repilot");
        apply_explicit_pilot_assessment(&workspace, &task, true);
        if status == TaskStatus::Backlog {
            task::update_task_as_human(
                &workspace.runtime,
                &task.id,
                TaskUpdateParams {
                    status: Some(status),
                    ..Default::default()
                },
                "human:fixture".into(),
            )
            .unwrap();
        }
        orbit_core::adapter::tool_execution::run_tool(
            &workspace.runtime,
            "orbit.task.update",
            json!({
                "id": task.id, "model": "codex", "allow_missing_context": true,
                "context_files": ["file:README.md", "file:Cargo.toml"],
            }),
        )
        .unwrap();
        let run_id = workspace.live_run();
        let prepared = workspace.prepare_in_run(&run_id, &[]);
        assert_eq!(prepared["task_ids"], json!([task.id]));
        let mut input = apply_input(&workspace, &prepared);
        input["run_id"] = json!(run_id);
        // Deterministic refusal tied to this task's assessment.
        input["results"][0]["tasks"][0]["context_files_after"] = json!(["file:missing.rs"]);
        let failed = workspace.action("apply_task_pilot_results", input);
        assert_eq!(failed["status"], "failed", "{failed}");
        assert_eq!(failed["applied_count"], 0, "{failed}");
        finish_failed_run(&workspace, &run_id);
        assert!(
            task::get_task_history(workspace.runtime.stored(), &task.id)
                .unwrap()
                .iter()
                .all(|entry| entry.event != "task_pilot_unresolved"),
            "{status:?}: a selector-only failure with unchanged requirements records no hold"
        );
        assert_eq!(
            discover(&workspace)["task_ids"],
            json!([task.id]),
            "{status:?}: the unchanged selector edit reselects the task on the next zero-input pass"
        );
    }
}

/// A hold written before `task_pilot_unresolved` carried a typed decision
/// names its run only in the JSON note. A replay of that run's settlement
/// still finds it and adds no second hold.
fn a_legacy_note_only_hold_still_dedupes_the_replay_of_its_run() {
    let workspace = Workspace::new();
    let task = stale_task(&workspace, TaskStatus::Proposed);
    let run_id = workspace.live_run();
    let prepared = workspace.prepare_in_run(&run_id, &[]);
    assert_eq!(prepared["task_ids"], json!([task.id]));
    append_history(
        &workspace,
        &task,
        TaskHistoryEntry {
            actor: None,
            at: Utc::now(),
            by: "system".into(),
            event: "task_pilot_unresolved".into(),
            note: Some(json!({ "pilot_run_id": run_id }).to_string()),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: None,
            surface: None,
            caller: None,
        },
    );
    let mut input = apply_input(&workspace, &prepared);
    input["run_id"] = json!(run_id);
    input["results"][0]["tasks"][0]["context_files_after"] = json!(["file:missing.rs"]);
    let failed = workspace.action("apply_task_pilot_results", input);
    assert_eq!(failed["status"], "failed", "{failed}");
    finish_failed_run(&workspace, &run_id);
    let history = task::get_task_history(workspace.runtime.stored(), &task.id).unwrap();
    let holds = history
        .iter()
        .filter(|entry| entry.event == "task_pilot_unresolved")
        .collect::<Vec<_>>();
    assert_eq!(holds.len(), 1, "the legacy hold already records this run");
    assert_eq!(holds[0].decision, None);
    assert_eq!(discover(&workspace)["task_ids"], json!([]));
}

/// Pre-change note-only `updated` entries (`decision: None`) keep the same
/// repilot hold semantics: envelope-only and plan-only updates do not release
/// a failed repilot hold, while description and acceptance_criteria updates do.
fn legacy_note_only_updated_entries_preserve_repilot_hold_semantics() {
    for spec_doc in ["description", "acceptance_criteria"] {
        let workspace = Workspace::new();
        let task = stale_task(&workspace, TaskStatus::Proposed);
        let run_id = workspace.live_run();
        let prepared = workspace.prepare_in_run(&run_id, &[]);
        assert_eq!(prepared["task_ids"], json!([task.id]));
        let mut input = apply_input(&workspace, &prepared);
        input["run_id"] = json!(run_id);
        input["results"][0]["tasks"][0]["context_files_after"] = json!(["file:missing.rs"]);
        let failed = workspace.action("apply_task_pilot_results", input);
        assert_eq!(failed["status"], "failed", "{failed}");
        finish_failed_run(&workspace, &run_id);
        assert_eq!(discover(&workspace)["task_ids"], json!([]));

        let legacy_updated = |offset_secs: i64, note: String| {
            append_history(
                &workspace,
                &task,
                TaskHistoryEntry {
                    actor: None,
                    at: Utc::now() + chrono::Duration::seconds(offset_secs),
                    by: "codex".into(),
                    event: TASK_FIELDS_UPDATED_EVENT.into(),
                    note: Some(note),
                    from_status: None,
                    to_status: None,
                    operation_id: None,
                    decision: None,
                    surface: None,
                    caller: None,
                },
            );
        };

        legacy_updated(1, task_fields_updated_note(&[]));
        assert_eq!(
            discover(&workspace)["task_ids"],
            json!([]),
            "legacy envelope-only update must not release hold"
        );
        legacy_updated(2, task_fields_updated_note(&["plan"]));
        assert_eq!(
            discover(&workspace)["task_ids"],
            json!([]),
            "legacy plan-only update must not release hold"
        );
        legacy_updated(3, task_fields_updated_note(&[spec_doc]));
        assert_eq!(
            discover(&workspace)["task_ids"],
            json!([task.id]),
            "legacy {spec_doc} update must release hold"
        );
    }
}

crate::scenario_table!(
    standalone_failed_repilot_scenarios,
    a_legacy_note_only_hold_still_dedupes_the_replay_of_its_run,
    legacy_note_only_updated_entries_preserve_repilot_hold_semantics,
    standalone_task_dependent_failures_hold_proposed_and_backlog_repilots,
    standalone_partition_failure_holds_only_task_dependent_repilots,
    selector_only_failed_repilot_records_no_hold_and_is_reselected
);
