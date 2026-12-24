#![allow(clippy::expect_used, clippy::unwrap_used)]
#![allow(missing_docs)]

use chrono::{TimeZone, Utc};
use orbit_common::OrbitError;
use orbit_core::app::task;
use orbit_core::runtime::Run;
use orbit_core::runtime::stored::friction::WorkspaceFrictions as FrictionStore;
use orbit_engine::TaskAutomationUpdate;
use orbit_engine::{HostEnvironment, RunLifecycle};
use orbit_store::contract::FrictionAddParams;
use orbit_tools::ToolContext;
use orbit_types::desktop::{DesktopTaskOperation, DesktopTaskRequest};
use orbit_types::record::FrictionStatus;
use orbit_types::task::{ExternalRef, GITHUB_PR_EXTERNAL_REF_SYSTEM, TaskStatus};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde_json::json;
use std::collections::BTreeSet;
use tempfile::TempDir;

fn test_runtime() -> (TempDir, Run, std::path::PathBuf) {
    let root =
        TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).expect("create tempdir");
    let global_root = root.path().join("global");
    let repo_root = root.path().join("repo");
    let workspace_root = repo_root.join(".orbit");
    std::fs::create_dir_all(&global_root).expect("create global root");
    std::fs::create_dir_all(&workspace_root).expect("create workspace root");
    let runtime = orbit_core::composition::from_roots(&global_root, &workspace_root)
        .expect("build test runtime");
    (root, runtime, repo_root)
}

/// The workspace-partitioned friction store this runtime reads and writes
/// (ORB-10680): records live in the host-global database keyed by
/// `(workspace_id, friction_id)`.
fn frictions(runtime: &Run) -> FrictionStore {
    FrictionStore::open(
        runtime.stored().sqlite_store().expect("store"),
        runtime.base().workspace_id().expect("workspace id"),
        orbit_core::runtime::data_root(runtime.base()).join("frictions"),
    )
    .expect("open friction store")
}

fn add_test_friction(runtime: &Run) -> String {
    let stored = frictions(runtime)
        .add(FrictionAddParams {
            actor: None,
            model: "codex".to_string(),
            title: None,
            body: "Approval should close this friction".to_string(),
            tags: vec!["tooling".to_string()],
            status: orbit_types::record::FrictionStatus::Open,
            during_task: None,
            applicable_workspace_ids: Vec::new(),
            created_at: Utc.with_ymd_and_hms(2026, 5, 17, 4, 5, 0).unwrap(),
        })
        .expect("add friction");
    stored.record.id
}

fn add_task_with_resolves(
    runtime: &Run,
    repo_root: &std::path::Path,
    target: &str,
    status: &str,
) -> String {
    let task = orbit_core::adapter::tool_execution::run_tool(
        runtime,
        "orbit.task.add",
        json!({
            "title": format!("Resolve {target}"),
            "description": "Fixture task with a resolves relation.",
            "acceptance_criteria": ["Relation is visible."],
            "complexity": "low",
            "workspace": repo_root.to_string_lossy(),
            "type": "feature",
            "relations": [
                { "type": "resolves", "target": target }
            ],
            "model": "codex"
        }),
    )
    .expect("add task");
    let task_id = task["id"].as_str().expect("task id").to_string();
    // ORB-00255 retired `plan` and `status` from the orbit.task.add schema,
    // so seed the plan via update and approve into the desired status here.
    orbit_core::adapter::tool_execution::run_tool(
        runtime,
        "orbit.task.update",
        json!({
            "id": task_id,
            "plan": "1. Exercise the relation transition.",
            "model": "codex",
        }),
    )
    .expect("set plan via update");
    if status == "backlog" {
        orbit_core::adapter::tool_execution::run_tool(
            runtime,
            "orbit.task.update",
            json!({ "id": task_id, "status": "backlog", "model": "codex" }),
        )
        .expect("approve task into backlog");
    }
    task_id
}

fn move_backlog_task_to_review(runtime: &Run, task_id: &str) {
    orbit_core::adapter::tool_execution::run_tool(
        runtime,
        "orbit.task.update",
        json!({ "id": task_id, "status": "in_progress", "model": "codex" }),
    )
    .expect("start task");
    orbit_core::adapter::tool_execution::run_tool(
        runtime,
        "orbit.task.update",
        json!({
            "id": task_id,
            "status": "review",
            "execution_summary": "Ready for approval.",
            "model": "codex"
        }),
    )
    .expect("move task to review");
}

fn assert_friction_resolved_by(runtime: &Run, friction_id: &str, task_id: &str) {
    let friction = orbit_core::adapter::tool_execution::run_tool(
        runtime,
        "orbit.friction.show",
        json!({ "id": friction_id }),
    )
    .expect("show friction");
    assert_eq!(friction["status"], json!("resolved"));
    assert!(friction["resolved_at"].as_str().is_some());
    assert_eq!(friction["resolved_by_task"], json!(task_id));
}

fn filing_names_the_frictions_a_task_quotes_without_a_resolves_relation_scenario() {
    let (_root, runtime, repo_root) = test_runtime();
    let linked = add_test_friction(&runtime);
    let in_description = add_test_friction(&runtime);
    let in_criterion = add_test_friction(&runtime);
    let file = |description: String, criterion: String| {
        orbit_core::adapter::tool_execution::run_tool(
            &runtime,
            "orbit.task.add",
            json!({
                "title": "Fixture filing",
                "description": description,
                "acceptance_criteria": [criterion],
                "complexity": "low",
                "workspace": repo_root.to_string_lossy(),
                "relations": [{ "type": "resolves", "target": linked }],
                "model": "codex"
            }),
        )
        .expect("filing succeeds")
    };
    let notice = |warnings: &serde_json::Value| -> Option<String> {
        warnings
            .as_array()?
            .iter()
            .filter_map(serde_json::Value::as_str)
            .find(|warning| warning.contains("`resolves` relation"))
            .map(str::to_string)
    };

    let linked_only = file(format!("Fix {linked}."), "Fixed.".to_string());
    assert_eq!(notice(&linked_only["warnings"]), None, "{linked_only}");

    let filed = file(
        format!("Fix {linked}; {in_description} is background."),
        format!("Unlike {in_criterion}."),
    );
    let warning = notice(&filed["warnings"]).expect("notice");
    assert!(
        warning.contains(&format!("names {in_description}, {in_criterion} without")),
        "{warning}"
    );

    // The shown update is accepted and keeps the relation the task had.
    let (_, shown) = warning.split_once("--input '").expect("shown input");
    let (input, _) = shown.split_once('\'').expect("closing quote");
    orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.update",
        serde_json::from_str(input).expect("shown input is JSON"),
    )
    .expect("add the relations");
    let task = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.show",
        json!({ "id": filed["id"] }),
    )
    .expect("show task");
    let targets: Vec<_> = task["relations"]
        .as_array()
        .expect("relations")
        .iter()
        .map(|relation| relation["target"].as_str().expect("target"))
        .collect();
    assert_eq!(targets, [&linked, &in_description, &in_criterion]);

    // Retry-safe creation takes no relations, so it says the same.
    let operator = ToolContext {
        session_context: ToolSessionContext {
            effective_capabilities: BTreeSet::from([McpCapability::Operator]),
            ..Default::default()
        },
        ..Default::default()
    };
    let guarded = orbit_core::test_support::EngineHost::new(&runtime)
        .run_tool_with_context(
            "orbit.task.add",
            json!({
                "title": "Guarded filing",
                "description": format!("Fix {in_description}."),
                "acceptance_criteria": ["Fixed."],
                "workspace": repo_root.to_string_lossy(),
                "request_id": "friction-notice-1",
            }),
            operator,
        )
        .expect("guarded filing succeeds");
    let warning = notice(&guarded["warnings"]).expect("guarded notice");
    assert!(warning.contains(&in_description), "{warning}");
}

fn review_approval_resolves_related_friction_and_surfaces_json_fields_scenario() {
    let (_root, runtime, repo_root) = test_runtime();
    let friction_id = add_test_friction(&runtime);
    let task_id = add_task_with_resolves(&runtime, &repo_root, &friction_id, "backlog");
    move_backlog_task_to_review(&runtime, &task_id);

    orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.update",
        json!({ "id": task_id, "status": "done", "model": "codex" }),
    )
    .expect("approve task");

    assert_friction_resolved_by(&runtime, &friction_id, &task_id);

    let task = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.show",
        json!({ "id": task_id }),
    )
    .expect("show task");
    assert_eq!(task["relations"][0]["type"], json!("resolves"));
    assert_eq!(task["relations"][0]["target"], json!(friction_id));
}

fn automation_update_to_done_resolves_related_friction_scenario() {
    let (_root, runtime, repo_root) = test_runtime();
    let friction_id = add_test_friction(&runtime);
    let task_id = add_task_with_resolves(&runtime, &repo_root, &friction_id, "backlog");

    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &task_id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Done),
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("automation update task to done");

    assert_friction_resolved_by(&runtime, &friction_id, &task_id);
}

fn approving_task_with_dangling_friction_relation_succeeds_scenario() {
    let (_root, runtime, repo_root) = test_runtime();
    let task_id = add_task_with_resolves(&runtime, &repo_root, "F9999-12-999", "backlog");
    move_backlog_task_to_review(&runtime, &task_id);

    let approved = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.update",
        json!({ "id": task_id, "status": "done", "model": "codex" }),
    )
    .expect("approve task");
    assert_eq!(approved["status"], json!("done"));

    assert!(
        frictions(&runtime)
            .show("F9999-12-999")
            .expect("show dangling target")
            .is_none()
    );
}

fn approving_task_does_not_overwrite_existing_friction_resolution_scenario() {
    let (_root, runtime, repo_root) = test_runtime();
    let friction_id = add_test_friction(&runtime);
    let original_resolved_at = Utc.with_ymd_and_hms(2026, 5, 17, 3, 0, 0).unwrap();
    frictions(&runtime)
        .resolve_by_task(&friction_id, "ORB-99999", original_resolved_at)
        .expect("pre-resolve friction");

    let task_id = add_task_with_resolves(&runtime, &repo_root, &friction_id, "backlog");
    move_backlog_task_to_review(&runtime, &task_id);
    orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.update",
        json!({ "id": task_id, "status": "done", "model": "codex" }),
    )
    .expect("approve task");

    let stored = frictions(&runtime)
        .show(&friction_id)
        .expect("show friction")
        .expect("friction exists");
    assert_eq!(stored.record.status, FrictionStatus::Resolved);
    assert_eq!(stored.record.resolved_by_task.as_deref(), Some("ORB-99999"));
    assert_eq!(stored.record.resolved_at, Some(original_resolved_at));
}

fn approving_proposed_task_does_not_resolve_friction_scenario() {
    let (_root, runtime, repo_root) = test_runtime();
    let friction_id = add_test_friction(&runtime);
    let task_id = add_task_with_resolves(&runtime, &repo_root, &friction_id, "proposed");

    let approved = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.update",
        json!({ "id": task_id, "status": "backlog", "model": "codex" }),
    )
    .expect("approve proposed task");
    assert_eq!(approved["status"], json!("backlog"));

    let stored = frictions(&runtime)
        .show(&friction_id)
        .expect("show friction")
        .expect("friction exists");
    assert_eq!(stored.record.status, FrictionStatus::Open);
    assert_eq!(stored.record.resolved_at, None);
    assert_eq!(stored.record.resolved_by_task, None);

    let task = task::get_task(runtime.stored(), &task_id).expect("get task");
    assert_eq!(task.status, TaskStatus::Backlog);
}

fn dual_workspace_runtimes() -> (TempDir, Run, std::path::PathBuf, Run, std::path::PathBuf) {
    let root =
        TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).expect("create tempdir");
    let global_root = root.path().join("global");
    std::fs::create_dir_all(&global_root).expect("create global root");

    let repo_a = root.path().join("repo_a");
    let orbit_a = repo_a.join(".orbit");
    std::fs::create_dir_all(&orbit_a).expect("create workspace a");
    let runtime_a = orbit_core::composition::from_roots(&global_root, &orbit_a)
        .expect("build workspace a runtime");

    let repo_b = root.path().join("repo_b");
    let orbit_b = repo_b.join(".orbit");
    std::fs::create_dir_all(&orbit_b).expect("create workspace b");
    let runtime_b = orbit_core::composition::from_roots(&global_root, &orbit_b)
        .expect("build workspace b runtime");

    (root, runtime_a, repo_a, runtime_b, repo_b)
}

fn assert_friction_not_local(error: &OrbitError, friction_id: &str, found_in: &str) {
    let details = error
        .friction_not_local_details()
        .expect("structured friction_not_local error");
    assert_eq!(details.friction_id, friction_id);
    assert!(
        details
            .found_in
            .iter()
            .any(|workspace| workspace == found_in),
        "expected owner {found_in}, got {:?}",
        details.found_in
    );
    assert_ne!(details.workspace_id, found_in);
}

fn assert_friction_still_open(runtime: &Run, friction_id: &str) {
    let stored = frictions(runtime)
        .show(friction_id)
        .expect("show friction")
        .expect("friction exists");
    assert_eq!(stored.record.status, FrictionStatus::Open);
    assert_eq!(stored.record.resolved_by_task, None);
}

/// F2026-08-094: a done task in one workspace named an unqualified friction
/// ID that lived in another, and auto-resolve silently no-op'd. Completing
/// that edge must now fail with `friction_not_local` and leave the foreign
/// friction open.
fn cross_workspace_resolves_update_to_done_is_rejected_scenario() {
    let (_root, runtime_a, _repo_a, runtime_b, repo_b) = dual_workspace_runtimes();
    let friction_id = add_test_friction(&runtime_a);
    let owner = runtime_a.base().workspace_id().expect("workspace a id");
    let task_id = add_task_with_resolves(&runtime_b, &repo_b, &friction_id, "backlog");
    move_backlog_task_to_review(&runtime_b, &task_id);

    let error = orbit_core::adapter::tool_execution::run_tool(
        &runtime_b,
        "orbit.task.update",
        json!({
            "id": task_id,
            "status": "done",
            "model": "codex"
        }),
    )
    .expect_err("cross-workspace resolves must not complete");
    assert_friction_not_local(&error, &friction_id, &owner);
    assert_friction_still_open(&runtime_a, &friction_id);
    assert_eq!(
        task::get_task(runtime_b.stored(), &task_id)
            .expect("get task")
            .status,
        TaskStatus::Review
    );
}

fn cross_workspace_resolves_automation_update_is_rejected_scenario() {
    let (_root, runtime_a, _repo_a, runtime_b, repo_b) = dual_workspace_runtimes();
    let friction_id = add_test_friction(&runtime_a);
    let owner = runtime_a.base().workspace_id().expect("workspace a id");
    let task_id = add_task_with_resolves(&runtime_b, &repo_b, &friction_id, "backlog");

    let error = orbit_core::test_support::EngineHost::new(&runtime_b)
        .apply_task_automation_update(
            &task_id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Done),
                ..TaskAutomationUpdate::default()
            },
        )
        .expect_err("cross-workspace resolves must not complete via automation");
    assert_friction_not_local(&error, &friction_id, &owner);
    assert_friction_still_open(&runtime_a, &friction_id);
    assert_eq!(
        task::get_task(runtime_b.stored(), &task_id)
            .expect("get task")
            .status,
        TaskStatus::Backlog
    );
}

fn same_workspace_resolves_still_wins_when_another_workspace_shares_the_id_scenario() {
    let (_root, runtime_a, _repo_a, runtime_b, repo_b) = dual_workspace_runtimes();
    let foreign_id = add_test_friction(&runtime_a);
    let local_id = add_test_friction(&runtime_b);
    assert_eq!(foreign_id, local_id);

    let task_id = add_task_with_resolves(&runtime_b, &repo_b, &local_id, "backlog");
    move_backlog_task_to_review(&runtime_b, &task_id);
    orbit_core::adapter::tool_execution::run_tool(
        &runtime_b,
        "orbit.task.update",
        json!({
            "id": task_id,
            "status": "done",
            "model": "codex"
        }),
    )
    .expect("local resolves still completes");

    assert_friction_resolved_by(&runtime_b, &local_id, &task_id);
    assert_friction_still_open(&runtime_a, &foreign_id);
}

fn complete_task_with_resolves(runtime: &Run, repo_root: &std::path::Path) -> (String, String) {
    let friction_id = add_test_friction(runtime);
    let task_id = add_task_with_resolves(runtime, repo_root, &friction_id, "backlog");
    move_backlog_task_to_review(runtime, &task_id);
    orbit_core::adapter::tool_execution::run_tool(
        runtime,
        "orbit.task.update",
        json!({ "id": task_id, "status": "done", "model": "codex" }),
    )
    .expect("complete task");
    (friction_id, task_id)
}

fn reopen_friction(runtime: &Run, friction_id: &str) {
    orbit_core::adapter::tool_execution::run_tool(
        runtime,
        "orbit.friction.update",
        json!({ "id": friction_id, "status": "open" }),
    )
    .expect("reopen friction");
    assert_friction_still_open(runtime, friction_id);
}

fn comment_on_task(runtime: &Run, task_id: &str, comment: &str) {
    orbit_core::adapter::tool_execution::run_tool(
        runtime,
        "orbit.task.update",
        json!({ "id": task_id, "comment": comment, "model": "codex" }),
    )
    .expect("comment on done task");
}

fn writes_to_a_done_task_do_not_re_resolve_a_friction_a_human_reopened_scenario() {
    let (_root, runtime, repo_root) = test_runtime();
    let (friction_id, task_id) = complete_task_with_resolves(&runtime, &repo_root);
    assert_friction_resolved_by(&runtime, &friction_id, &task_id);
    reopen_friction(&runtime, &friction_id);

    comment_on_task(&runtime, &task_id, "The fix shipped in the last release.");
    assert_friction_still_open(&runtime, &friction_id);

    // Delivery automation syncing the merged PR onto the done task.
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &task_id,
            TaskAutomationUpdate {
                external_refs: vec![
                    ExternalRef::try_new(
                        GITHUB_PR_EXTERNAL_REF_SYSTEM.to_string(),
                        "42".to_string(),
                        None,
                    )
                    .unwrap(),
                ],
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("automation PR sync on done task");
    assert_friction_still_open(&runtime, &friction_id);

    let session = ToolSessionContext::default();
    let revision = task::desktop_task_snapshot(&runtime, &task_id, &session)
        .expect("desktop snapshot")
        .revision;
    task::desktop_task_write(
        &runtime,
        DesktopTaskRequest {
            request_id: "comment-on-done-task".to_string(),
            operation: DesktopTaskOperation::Comment {
                id: task_id.clone(),
                expected_revision: revision,
                comment: "Looks good from the desktop.".to_string(),
            },
        },
        None,
        Some("codex".to_string()),
        &session,
    )
    .expect("desktop comment on done task");
    assert_friction_still_open(&runtime, &friction_id);
}

fn a_resolves_side_effect_that_failed_at_done_is_retried_by_a_later_write_scenario() {
    let (_root, runtime, repo_root) = test_runtime();
    let friction_id = add_test_friction(&runtime);
    let task_id = add_task_with_resolves(&runtime, &repo_root, &friction_id, "backlog");
    move_backlog_task_to_review(&runtime, &task_id);
    let database =
        rusqlite::Connection::open(runtime.base().global_root().join("orbit.db")).unwrap();
    database
        .execute_batch(
            "CREATE TRIGGER fail_friction_resolution BEFORE UPDATE ON friction_records \
             WHEN NEW.status = 'resolved' BEGIN SELECT RAISE(ABORT, 'injected friction write failure'); END;",
        )
        .unwrap();

    // The task write commits even though resolving its friction fails.
    let updated = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.update",
        json!({ "id": task_id, "status": "done", "model": "codex" }),
    )
    .expect("completing the task survives a failed side effect");
    assert_eq!(updated["status"], json!("done"));
    assert_friction_still_open(&runtime, &friction_id);

    database
        .execute_batch("DROP TRIGGER fail_friction_resolution;")
        .unwrap();
    comment_on_task(&runtime, &task_id, "Store recovered.");
    assert_friction_resolved_by(&runtime, &friction_id, &task_id);

    // The retry settled the failure, so the next write leaves a reopened
    // friction alone.
    reopen_friction(&runtime, &friction_id);
    comment_on_task(&runtime, &task_id, "Follow-up note.");
    assert_friction_still_open(&runtime, &friction_id);
}

/// Completion owes only the linked target: a friction the text quotes is
/// neither resolved nor recorded as owed.
fn manual_done_ignores_a_quoted_friction_scenario() {
    let (_root, runtime, repo_root) = test_runtime();
    let text = add_test_friction(&runtime);
    let related = add_test_friction(&runtime);
    let task = add_task_with_resolves(&runtime, &repo_root, &related, "backlog");
    orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.update",
        json!({
            "id": task,
            "model": "codex",
            "description": format!("Background: {text}."),
        }),
    )
    .expect("quote the friction");
    move_backlog_task_to_review(&runtime, &task);
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
        )
        .expect("complete task");
    assert_friction_resolved_by(&runtime, &related, &task);
    assert_friction_still_open(&runtime, &text);
    let history = task::get_task_history(runtime.stored(), &task).expect("task history");
    assert!(
        history.iter().all(|entry| entry
            .note
            .as_deref()
            .is_none_or(|note| !note.contains(&text))),
        "{history:?}"
    );
}

crate::scenario_table!(
    review_approval_resolves_related_friction_and_surfaces_json_fields,
    review_approval_resolves_related_friction_and_surfaces_json_fields_scenario
);

crate::scenario_table!(
    automation_update_to_done_resolves_related_friction,
    automation_update_to_done_resolves_related_friction_scenario
);

crate::scenario_table!(
    approving_task_with_dangling_friction_relation_succeeds,
    approving_task_with_dangling_friction_relation_succeeds_scenario
);

crate::scenario_table!(
    approving_task_does_not_overwrite_existing_friction_resolution,
    approving_task_does_not_overwrite_existing_friction_resolution_scenario
);

crate::scenario_table!(
    approving_proposed_task_does_not_resolve_friction,
    approving_proposed_task_does_not_resolve_friction_scenario
);

crate::scenario_table!(
    cross_workspace_resolves_update_to_done_is_rejected,
    cross_workspace_resolves_update_to_done_is_rejected_scenario
);

crate::scenario_table!(
    cross_workspace_resolves_automation_update_is_rejected,
    cross_workspace_resolves_automation_update_is_rejected_scenario
);

crate::scenario_table!(
    same_workspace_resolves_still_wins_when_another_workspace_shares_the_id,
    same_workspace_resolves_still_wins_when_another_workspace_shares_the_id_scenario
);

crate::scenario_table!(
    writes_to_a_done_task_do_not_re_resolve_a_friction_a_human_reopened,
    writes_to_a_done_task_do_not_re_resolve_a_friction_a_human_reopened_scenario
);

crate::scenario_table!(
    a_resolves_side_effect_that_failed_at_done_is_retried_by_a_later_write,
    a_resolves_side_effect_that_failed_at_done_is_retried_by_a_later_write_scenario
);

crate::scenario_table!(
    manual_done_ignores_a_quoted_friction,
    manual_done_ignores_a_quoted_friction_scenario
);

crate::scenario_table!(
    filing_names_the_frictions_a_task_quotes_without_a_resolves_relation,
    filing_names_the_frictions_a_task_quotes_without_a_resolves_relation_scenario
);
