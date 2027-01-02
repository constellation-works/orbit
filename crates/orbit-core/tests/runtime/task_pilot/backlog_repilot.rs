//! The bundled routine reassesses edited backlog requirements without an
//! operator request, while preserving execution and failure holds.

use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_engine::RunLifecycle;

use super::freshness;
use super::source_moves::{apply_claim, prepare_claim};
use super::*;

fn bundled_routine(workspace: &Workspace) -> RoutineDefinition {
    let template = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/routines/task_pilot.yaml"),
    )
    .unwrap()
    .replace("__ORBIT_ROUTINE_NAME__", "fixture-pilot")
    .replace("__ORBIT_OWNER_MACHINE__", "fixture-machine")
    .replace("__ORBIT_BASE_BRANCH__", "main");
    let mut routine: RoutineDefinition = serde_yaml::from_str(&template).unwrap();
    routine.enabled = true;
    // Prepare and apply reload the explicit bundled filters from the catalog.
    let routines = workspace.runtime.base().shared_root().join("routines");
    std::fs::create_dir_all(&routines).unwrap();
    std::fs::write(
        routines.join("fixture-pilot.yaml"),
        serde_yaml::to_string(&routine).unwrap(),
    )
    .unwrap();
    routine
}

fn assessed_backlog(workspace: &Workspace) -> Task {
    assessed_backlog_with(workspace, false)
}

fn assessed_backlog_with(workspace: &Workspace, warning: bool) -> Task {
    let task = workspace.task("backlog requirements");
    freshness::apply_explicit_pilot_assessment(workspace, &task, warning);
    task::update_task_as_human(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &task.id)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );
    task
}

fn edit_requirements(workspace: &Workspace, task: &Task, field: &str) {
    let mut input = json!({"id": task.id, "model": "codex"});
    input[field] = if field == "description" {
        json!("Changed requirements.")
    } else {
        json!(["Changed acceptance criterion."])
    };
    orbit_core::adapter::tool_execution::run_tool(&workspace.runtime, "orbit.task.update", input)
        .unwrap();
    let selected = workspace.action("list_backlog_tasks", json!({}));
    assert_eq!(selected["task_ids"], json!([]), "{selected}");
    assert!(
        selected.to_string().contains("pilot_assessment_stale"),
        "{selected}"
    );
}

fn edited_backlog_is_repiloted_once_by_the_bundled_routine() {
    for field in ["description", "acceptance_criteria"] {
        let mut workspace = Workspace::new();
        workspace.install_pilot_job();
        workspace.own_substitute_workers();
        let task = assessed_backlog(&workspace);
        let routine = bundled_routine(&workspace);
        let now = Utc::now();
        let unchanged = evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
        assert!(unchanged.batch.is_empty(), "{unchanged:?}");
        update_as(&workspace, &task, "comment", json!("Ready for pickup."));
        let commented = evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
        assert!(
            !commented
                .state
                .unwrap()
                .members
                .unwrap()
                .pending
                .contains_key(&task.id)
        );
        edit_requirements(&workspace, &task, field);
        let observed = evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
        assert!(
            observed
                .state
                .unwrap()
                .members
                .unwrap()
                .pending
                .contains_key(&task.id)
        );
        let due = evaluate_routine(
            &workspace.runtime,
            &routine,
            false,
            now + Duration::minutes(3),
        )
        .unwrap();
        let attempt = due.state.unwrap().members.unwrap().active.unwrap();
        let run_id = attempt.action_id.as_ref().unwrap();
        assert_eq!(
            workspace
                .jobs
                .list_job_runs("task_pilot_pipeline")
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            workspace
                .jobs
                .get_job_run(run_id)
                .unwrap()
                .unwrap()
                .input
                .unwrap()["task_ids"],
            json!([task.id])
        );
        let preparing = evaluate_routine(
            &workspace.runtime,
            &routine,
            false,
            now + Duration::minutes(4),
        )
        .unwrap();
        assert_eq!(preparing.reason, "batch_pending", "{preparing:?}");
        assert_eq!(
            workspace
                .jobs
                .list_job_runs("task_pilot_pipeline")
                .unwrap()
                .len(),
            1
        );
        let prepared = prepare_claim(&workspace, &attempt);
        assert_eq!(prepared["task_ids"], json!([task.id]), "{prepared}");
        let applied = apply_claim(&workspace, &attempt, &prepared);
        assert_eq!(applied["applied_count"], 1, "{applied}");
        workspace.record_steps(run_id, &[("prepare", &prepared), ("apply", &applied)]);
        orbit_core::app::run::cancel_job_run(&workspace.runtime, run_id).unwrap();
        assert_eq!(
            workspace.action("list_backlog_tasks", json!({}))["task_ids"],
            json!([task.id])
        );
        for minutes in [15, 60, 1440] {
            let evaluated = evaluate_routine(
                &workspace.runtime,
                &routine,
                false,
                now + Duration::minutes(minutes),
            )
            .unwrap();
            assert!(evaluated.batch.is_empty(), "{evaluated:?}");
            assert!(evaluated.state.unwrap().members.unwrap().active.is_none());
            assert_eq!(
                workspace
                    .jobs
                    .list_job_runs("task_pilot_pipeline")
                    .unwrap()
                    .len(),
                1
            );
        }
    }
}

fn manual_backlog_starts_after_edits_without_a_routine_pilot() {
    use orbit_types::workflow::JobRunTrigger;

    for field in ["acceptance_criteria", "context_files", "comment"] {
        let mut workspace = Workspace::new();
        workspace.install_pilot_job();
        workspace.own_substitute_workers();
        let task = assessed_backlog(&workspace);
        update_as(&workspace, &task, "tags", json!(["no-drain"]));
        let routine = bundled_routine(&workspace);
        let now = Utc::now();
        evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();

        match field {
            "acceptance_criteria" => {
                update_as(
                    &workspace,
                    &task,
                    field,
                    json!(["Changed acceptance criterion."]),
                );
            }
            "context_files" => {
                // Record a creation grant independently of any selector or
                // requirement edit. The assessed file is absent from the
                // checkout but is still in the pinned source.
                let before = task::get_task(workspace.runtime.stored(), &task.id).unwrap();
                assert_eq!(before.context_files, ["file:README.md"]);
                std::fs::remove_file(workspace.repo.join("README.md")).unwrap();
                let history = task::get_task_history(workspace.runtime.stored(), &task.id).unwrap();
                update_as(&workspace, &task, field, json!(before.context_files));
                let after = task::get_task(workspace.runtime.stored(), &task.id).unwrap();
                assert_eq!(after.context_files, before.context_files);
                assert_eq!(after.acceptance_criteria, before.acceptance_criteria);
                assert!(
                    task::get_task_history(workspace.runtime.stored(), &task.id).unwrap()
                        [history.len()..]
                        .iter()
                        .any(|entry| entry.event == "context_creation_authorized")
                );
            }
            _ => update_as(&workspace, &task, field, json!("Ready for manual pickup.")),
        }
        evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
        let due = evaluate_routine(
            &workspace.runtime,
            &routine,
            false,
            now + Duration::minutes(11),
        )
        .unwrap();
        let members = due.state.unwrap().members.unwrap();
        let run = members.active;
        let started = task::start_task(&workspace.runtime, &task.id, None, None);
        // Cancel an unexpected run before asserting, including when reproducing
        // the original refusal on the unmodified scheduler.
        if let Some(run_id) = run.as_ref().and_then(|attempt| attempt.action_id.as_ref()) {
            orbit_core::app::run::cancel_job_run(&workspace.runtime, run_id).unwrap();
        }
        assert_eq!(
            started
                .unwrap_or_else(|error| panic!("{field}: {error}"))
                .status,
            TaskStatus::InProgress
        );
        assert!(run.is_none(), "{field}: the routine started a pilot");
        assert!(!members.pending.contains_key(&task.id), "{field}");
        assert!(
            workspace
                .jobs
                .list_job_runs("task_pilot_pipeline")
                .unwrap()
                .is_empty()
        );

        if field == "acceptance_criteria" {
            task::update_task_as_human(
                &workspace.runtime,
                &task.id,
                TaskUpdateParams {
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
                "human:fixture".into(),
            )
            .unwrap();
            let explicit = orbit_core::app::run::submit_explicit_task_pilot(
                &workspace.runtime,
                &task.id,
                Some("operator"),
                JobRunTrigger::cli(),
            )
            .unwrap();
            orbit_core::app::run::cancel_job_run(&workspace.runtime, &explicit.run_id).unwrap();
            let run = workspace
                .jobs
                .get_job_run(&explicit.run_id)
                .unwrap()
                .unwrap();
            assert_eq!(run.input.unwrap()["task_ids"], json!([task.id]));

            let delivery = RunLifecycle::insert_job_run(
                &orbit_core::test_support::EngineHost::new(&workspace.runtime),
                "task_pr_pipeline",
                1,
                Utc::now(),
                Some(json!({"task_ids": [task.id]})),
                None,
            )
            .unwrap();
            let refused = task::start_task(&workspace.runtime, &task.id, None, None).unwrap_err();
            let owner = refused.force_overridable().unwrap();
            assert_eq!(
                owner.kind,
                orbit_common::ForceOverridableKind::RunStillOwnsTask
            );
            assert_eq!(owner.run_id.as_deref(), Some(delivery.run_id.as_str()));
            RunLifecycle::finalize_job_run(
                &orbit_core::test_support::EngineHost::new(&workspace.runtime),
                &delivery.run_id,
                JobRunState::Cancelled,
                Utc::now(),
                None,
            )
            .unwrap();

            let _connection = hold_execution_claim(&workspace, &task);
            let refused = task::start_task(&workspace.runtime, &task.id, None, None).unwrap_err();
            assert!(
                refused.to_string().contains("fixture-claim-run"),
                "{refused}"
            );
            assert_eq!(
                task::get_task(workspace.runtime.stored(), &task.id)
                    .unwrap()
                    .status,
                TaskStatus::Backlog
            );
        }
    }
}

fn hold_execution_claim(workspace: &Workspace, task: &Task) -> rusqlite::Connection {
    use orbit_store::contract::{
        AdmissionRunContext, ExecutionClaim, ExecutionClaimPhase, ExecutionLocation,
    };
    let claim = ExecutionClaim {
        claim_id: "backlog-repilot-claim".into(),
        task_id: task.id.clone(),
        request_id: "backlog-repilot-request".into(),
        executed_on: ExecutionLocation {
            machine_id: "fixture-machine".into(),
            machine_name: None,
        },
        run_context: AdmissionRunContext {
            run_id: "fixture-claim-run".into(),
            job_name: "task_pr_pipeline".into(),
            machine_name: None,
        },
        footprint: Vec::new(),
        reservation_id: "backlog-repilot-reservation".into(),
        reservation_expires_at: (Utc::now() + Duration::minutes(30)).to_rfc3339(),
        phase: ExecutionClaimPhase::Running,
        repair: None,
    };
    let connection =
        rusqlite::Connection::open(workspace.runtime.base().global_root().join("orbit.db"))
            .unwrap();
    connection.execute(
        "INSERT INTO task_coordination_rows(workspace_id, kind, row_id, payload_json, journal_id, created_at)
         VALUES (?1, 'distributed-execution-claim-v1', ?2, ?3, 'fixture', ?4)",
        rusqlite::params![
            workspace.runtime.base().workspace_id().unwrap(),
             claim.claim_id,
             serde_json::to_string(&claim).unwrap(),
             Utc::now().to_rfc3339()
        ],
    ).unwrap();
    connection
}

fn live_execution_claim_keeps_edited_backlog_settled() {
    for selector_edit in [false, true] {
        let workspace = Workspace::new();
        let task = assessed_backlog_with(&workspace, selector_edit);
        if selector_edit {
            update_as(
                &workspace,
                &task,
                "context_files",
                json!(["file:README.md", "file:Cargo.toml"]),
            );
        } else {
            edit_requirements(&workspace, &task, "description");
        }
        let connection = hold_execution_claim(&workspace, &task);
        let routine = bundled_routine(&workspace);
        for minutes in [3, 15] {
            let held = evaluate_routine(
                &workspace.runtime,
                &routine,
                false,
                Utc::now() + Duration::minutes(minutes),
            )
            .unwrap();
            assert!(held.batch.is_empty(), "{held:?}");
            let members = held.state.unwrap().members.unwrap();
            assert!(members.active.is_none());
            assert_eq!(members.withheld[&task.id], "execution_claim_active");
            assert!(
                workspace
                    .jobs
                    .list_job_runs("task_pilot_pipeline")
                    .unwrap()
                    .is_empty()
            );
        }
        if !selector_edit {
            assert_eq!(
                workspace.action("list_backlog_tasks", json!({}))["task_ids"],
                json!([])
            );
        }
        // Releasing execution makes the stale task observable again without an
        // operator repilot; the old accepted receipt must not permanently retire it.
        connection
            .execute(
                "DELETE FROM task_coordination_rows WHERE row_id = ?1",
                ["backlog-repilot-claim"],
            )
            .unwrap();
        let observed = evaluate_routine(&workspace.runtime, &routine, true, Utc::now()).unwrap();
        assert!(
            observed
                .state
                .unwrap()
                .members
                .unwrap()
                .pending
                .contains_key(&task.id)
        );
    }
}

fn failed_backlog_repilot_stops_at_the_routine_retry_bound() {
    let mut workspace = Workspace::new();
    workspace.install_pilot_job();
    workspace.own_substitute_workers();
    let task = assessed_backlog(&workspace);
    edit_requirements(&workspace, &task, "description");
    let routine = bundled_routine(&workspace);
    let now = Utc::now();
    evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
    let due = evaluate_routine(
        &workspace.runtime,
        &routine,
        false,
        now + Duration::minutes(3),
    )
    .unwrap();
    let mut attempt = due.state.unwrap().members.unwrap().active.unwrap();
    let max_attempts = attempt.max_attempts;
    let mut tick = 3;
    // Follow the configured retry budget rather than pinning its policy.
    for index in 1..=max_attempts {
        assert_eq!(attempt.attempt, index);
        orbit_core::app::run::cancel_job_run(
            &workspace.runtime,
            attempt.action_id.as_ref().unwrap(),
        )
        .unwrap();
        tick += 1;
        let failed = evaluate_routine(
            &workspace.runtime,
            &routine,
            false,
            now + Duration::minutes(tick),
        )
        .unwrap();
        if index < max_attempts {
            assert_eq!(failed.reason, "retry_backoff", "{failed:?}");
            tick += 6;
            let retry = evaluate_routine(
                &workspace.runtime,
                &routine,
                false,
                now + Duration::minutes(tick),
            )
            .unwrap();
            attempt = retry.state.unwrap().members.unwrap().active.unwrap();
        }
    }
    for minutes in [tick + 1, tick + 60, tick + 1440] {
        let held = evaluate_routine(
            &workspace.runtime,
            &routine,
            false,
            now + Duration::minutes(minutes),
        )
        .unwrap();
        assert!(held.batch.is_empty(), "{held:?}");
        let members = held.state.unwrap().members.unwrap();
        assert!(members.active.is_none());
        assert!(members.failed[&task.id].exhausted);
        assert_eq!(
            workspace
                .jobs
                .list_job_runs("task_pilot_pipeline")
                .unwrap()
                .len(),
            max_attempts as usize
        );
        assert_eq!(
            workspace.action("list_backlog_tasks", json!({}))["task_ids"],
            json!([])
        );
    }
    let connection = hold_execution_claim(&workspace, &task);
    evaluate_routine(
        &workspace.runtime,
        &routine,
        false,
        now + Duration::minutes(tick + 1441),
    )
    .unwrap();
    connection
        .execute(
            "DELETE FROM task_coordination_rows WHERE row_id = ?1",
            ["backlog-repilot-claim"],
        )
        .unwrap();
    let held = evaluate_routine(
        &workspace.runtime,
        &routine,
        false,
        now + Duration::minutes(tick + 1442),
    )
    .unwrap();
    let members = held.state.unwrap().members.unwrap();
    assert!(
        members.failed[&task.id].exhausted,
        "execution holds must preserve the failed input"
    );
    assert!(members.active.is_none());
    assert_eq!(
        workspace
            .jobs
            .list_job_runs("task_pilot_pipeline")
            .unwrap()
            .len(),
        max_attempts as usize
    );
}

/// Whether the next automatic pilot preparation pass selects `task`.
fn selected_for_repilot(workspace: &Workspace, task: &Task) -> bool {
    workspace.action(
        "prepare_task_pilot",
        json!({"workspace_path": workspace.repo, "base_branch": "main"}),
    )["task_ids"]
        .as_array()
        .unwrap()
        .contains(&json!(task.id))
}

fn update_as(workspace: &Workspace, task: &Task, field: &str, value: Value) {
    let mut input = json!({"id": task.id, "model": "codex", "allow_missing_context": true});
    input[field] = value;
    orbit_core::adapter::tool_execution::run_tool(&workspace.runtime, "orbit.task.update", input)
        .unwrap();
}

fn held_selector_edit_is_admitted_by_the_bundled_routine() {
    for status in [TaskStatus::Proposed, TaskStatus::Backlog] {
        let mut workspace = Workspace::new();
        workspace.install_pilot_job();
        workspace.own_substitute_workers();
        let task = workspace.task("held selector edit");
        freshness::apply_explicit_pilot_assessment(&workspace, &task, true);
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
        let routine = bundled_routine(&workspace);
        let now = Utc::now();
        let before = evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
        assert!(before.state.unwrap().members.unwrap().pending.is_empty());
        update_as(
            &workspace,
            &task,
            "context_files",
            json!(["file:README.md", "file:Cargo.toml"]),
        );
        let observed = evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
        assert!(
            observed
                .state
                .unwrap()
                .members
                .unwrap()
                .pending
                .contains_key(&task.id)
        );
        let due = evaluate_routine(
            &workspace.runtime,
            &routine,
            false,
            now + Duration::minutes(3),
        )
        .unwrap();
        let attempt = due.state.unwrap().members.unwrap().active.unwrap();
        let run_id = attempt.action_id.as_ref().unwrap();
        let run = workspace.jobs.get_job_run(run_id).unwrap().unwrap();
        assert_eq!(run.input.unwrap()["task_ids"], json!([task.id]));
        let prepared = prepare_claim(&workspace, &attempt);
        assert_eq!(prepared["task_ids"], json!([task.id]));
        orbit_core::app::run::cancel_job_run(&workspace.runtime, run_id).unwrap();
    }
}

fn context_files_edit_repilots_a_held_backlog_task() {
    let workspace = Workspace::new();
    let task = assessed_backlog_with(&workspace, true);
    assert!(!selected_for_repilot(&workspace, &task));
    update_as(
        &workspace,
        &task,
        "context_files",
        json!(["file:README.md", "file:Cargo.toml"]),
    );
    assert!(selected_for_repilot(&workspace, &task));
    let edit = task::get_task_history(workspace.runtime.stored(), &task.id)
        .unwrap()
        .into_iter()
        .find(|entry| entry.event == "pilot_context_files_edited")
        .unwrap();
    assert_eq!(
        edit.decision,
        Some(orbit_types::task::TaskDecision::PilotAssessmentEdited {
            assessment_operation_id: freshness::latest_receipt_operation_id(&workspace, &task),
        })
    );
    assert!(edit.note.unwrap().contains("pilot_operation_id"));
}

/// A recorded `context_files` edit reselects a held task only when it names
/// the task's latest receipt: by its typed decision, or by its note when it
/// has none. A malformed note or another event names none.
fn recorded_context_files_edit_reselects_only_the_receipt_it_names() {
    let cases: [(&str, Option<&str>, bool, bool); 7] = [
        // (event, note override, note-only entry, selected)
        ("pilot_context_files_edited", None, false, true),
        ("pilot_context_files_edited", Some("not json"), false, true),
        ("pilot_context_files_edited", None, true, true),
        (
            "pilot_context_files_edited",
            Some("{\"pilot_operation_id\":\"other\"}"),
            true,
            false,
        ),
        (
            "pilot_context_files_edited",
            Some("pilot_operation_id=receipt"),
            true,
            false,
        ),
        (
            "pilot_context_files_edited",
            Some("{\"pilot_operation_id\":\"other\"}"),
            false,
            false,
        ),
        ("pilot_requirements_edited", None, true, false),
    ];
    for (event, note, note_only, selected) in cases {
        let workspace = Workspace::new();
        let task = assessed_backlog_with(&workspace, true);
        assert!(!selected_for_repilot(&workspace, &task));
        let operation = freshness::latest_receipt_operation_id(&workspace, &task);
        let recorded = json!({"pilot_operation_id": operation}).to_string();
        let decision = (!note_only).then(|| {
            // A typed entry that names another receipt carries another id.
            let named = match note {
                Some(text) if text.contains("other") => "other".to_string(),
                _ => operation.clone(),
            };
            orbit_types::task::TaskDecision::PilotAssessmentEdited {
                assessment_operation_id: named,
            }
        });
        freshness::append_history_entry(
            &workspace,
            &task,
            orbit_types::task::TaskHistoryEntry {
                actor: None,
                at: Utc::now(),
                by: "human:fixture".into(),
                event: event.into(),
                note: Some(note.map_or(recorded, str::to_string)),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision,
                surface: None,
                caller: None,
            },
        );
        assert_eq!(
            selected_for_repilot(&workspace, &task),
            selected,
            "{event} {note:?}"
        );
    }
}

fn only_non_edit_writes_leave_a_held_backlog_task_unselected() {
    let workspace = Workspace::new();
    let task = assessed_backlog_with(&workspace, true);
    // The pilot's own apply already rewrote the selectors.
    assert!(!selected_for_repilot(&workspace, &task));
    update_as(&workspace, &task, "plan", json!("Inspect Cargo.toml."));
    update_as(&workspace, &task, "execution_summary", json!("Summary."));
    update_as(&workspace, &task, "comment", json!("Answered the warning."));
    orbit_core::test_support::EngineHost::new(&workspace.runtime)
        .widen_task_context_files(
            &task.id,
            "fixture-run",
            orbit_types::task::ContextWideningStep::Implement,
            "agent_implement",
            &["src/widened.rs".into()],
        )
        .unwrap();
    assert!(
        task::get_task(workspace.runtime.stored(), &task.id)
            .unwrap()
            .context_files
            .contains(&"file:src/widened.rs".to_string())
    );
    assert!(!selected_for_repilot(&workspace, &task));
    // A context edit that changes nothing, and one on a clean assessment,
    // queue no pilot either.
    update_as(
        &workspace,
        &task,
        "context_files",
        json!(
            task::get_task(workspace.runtime.stored(), &task.id)
                .unwrap()
                .context_files
        ),
    );
    assert!(!selected_for_repilot(&workspace, &task));
    let routine = bundled_routine(&workspace);
    let observed = evaluate_routine(&workspace.runtime, &routine, false, Utc::now()).unwrap();
    assert!(
        !observed
            .state
            .unwrap()
            .members
            .unwrap()
            .pending
            .contains_key(&task.id)
    );
    let clean = Workspace::new();
    let clean_task = assessed_backlog(&clean);
    update_as(
        &clean,
        &clean_task,
        "context_files",
        json!(["file:Cargo.toml"]),
    );
    assert!(!selected_for_repilot(&clean, &clean_task));
    let routine = bundled_routine(&clean);
    let observed = evaluate_routine(&clean.runtime, &routine, false, Utc::now()).unwrap();
    assert!(
        !observed
            .state
            .unwrap()
            .members
            .unwrap()
            .pending
            .contains_key(&clean_task.id)
    );
}

fn pilot_hold_attention_names_the_edits_that_clear_it() {
    let workspace = Workspace::new();
    // A held proposed task: the warning item.
    let warned = workspace.task("warned proposal");
    freshness::apply_explicit_pilot_assessment(&workspace, &warned, true);
    update_as(
        &workspace,
        &warned,
        "context_files",
        json!(["file:README.md", "file:Cargo.toml"]),
    );
    assert!(
        task::get_task_history(workspace.runtime.stored(), &warned.id)
            .unwrap()
            .iter()
            .any(|entry| entry.event == "pilot_context_files_edited")
    );
    // A backlog task whose description changed after its assessment: the
    // stale-assessment hold item.
    let stale = assessed_backlog(&workspace);
    update_as(&workspace, &stale, "description", json!("Changed."));
    let session = orbit_types::tool::ToolSessionContext {
        effective_capabilities: [orbit_types::tool::McpCapability::Operator].into(),
        ..Default::default()
    };
    let response =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            &workspace.runtime,
            "orbit.attention",
            json!({"kind": ["pilot_warning", "pilot_hold"]}),
            None,
            None,
            orbit_core::adapter::command::ToolEntryPoint::Mcp,
            session,
        )
        .unwrap()
        .value;
    let items = response["items"].as_array().unwrap();
    for (kind, id) in [("pilot_warning", &warned.id), ("pilot_hold", &stale.id)] {
        let item = items
            .iter()
            .find(|item| item["kind"] == kind && item["refs"]["task_id"] == json!(id))
            .unwrap_or_else(|| panic!("no {kind} item for {id}: {response}"));
        let summary = item["next"]["summary"].as_str().unwrap();
        assert_eq!(
            summary,
            "After editing the description, acceptance criteria or context_files, run `task repilot`; automatic re-pilot depends on the routine. A comment alone does not clear the hold.",
            "{item}"
        );
        if kind == "pilot_hold" {
            let reason = item["reason"].as_str().unwrap();
            assert_eq!(
                reason.chars().count(),
                orbit_types::tool::ATTENTION_REASON_MAX_CHARS,
                "{item}"
            );
            assert!(reason.ends_with('…'), "{item}");
            let reason_full = item["reason_full"]
                .as_str()
                .expect("long pilot_hold reason must populate reason_full");
            let expected_cmd = format!("orbit task update {id} --tag no-pilot");
            assert!(
                reason_full.contains(&expected_cmd),
                "expected full command `{expected_cmd}` in reason_full: {item}"
            );
            assert!(
                reason_full.starts_with(reason.trim_end_matches('…')),
                "{item}"
            );
        }
    }
}

fn description_edit_after_failed_repilot_returns_to_routine_pending() {
    let workspace = Workspace::new();
    let task = assessed_backlog(&workspace);
    let routine = bundled_routine(&workspace);
    edit_requirements(&workspace, &task, "description");
    freshness::append_history_entry(
        &workspace,
        &task,
        orbit_types::task::TaskHistoryEntry::new(Utc::now(), "system", "task_pilot_unresolved"),
    );
    let held = evaluate_routine(&workspace.runtime, &routine, false, Utc::now()).unwrap();
    assert!(
        !held
            .state
            .unwrap()
            .members
            .unwrap()
            .pending
            .contains_key(&task.id)
    );
    orbit_core::adapter::tool_execution::run_tool(
        &workspace.runtime,
        "orbit.task.update",
        json!({"id": task.id, "description": "Changed again after the failed pilot."}),
    )
    .unwrap();
    let observed = evaluate_routine(&workspace.runtime, &routine, false, Utc::now()).unwrap();
    assert!(
        observed
            .state
            .unwrap()
            .members
            .unwrap()
            .pending
            .contains_key(&task.id)
    );
}

crate::scenario_table!(
    backlog_repilot_scenarios,
    description_edit_after_failed_repilot_returns_to_routine_pending,
    pilot_hold_attention_names_the_edits_that_clear_it,
    held_selector_edit_is_admitted_by_the_bundled_routine,
    context_files_edit_repilots_a_held_backlog_task,
    recorded_context_files_edit_reselects_only_the_receipt_it_names,
    only_non_edit_writes_leave_a_held_backlog_task_unselected,
    edited_backlog_is_repiloted_once_by_the_bundled_routine,
    manual_backlog_starts_after_edits_without_a_routine_pilot,
    live_execution_claim_keeps_edited_backlog_settled,
    failed_backlog_repilot_stops_at_the_routine_retry_bound
);
