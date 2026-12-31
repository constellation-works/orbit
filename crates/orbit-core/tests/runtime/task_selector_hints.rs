//! Unknown task selectors point callers to the supported source or fields.

use orbit_common::OrbitError;
use orbit_core::runtime::Run;
use orbit_types::task::TASK_SHOW_PROJECTION_FIELDS_CSV;
use serde_json::{Value, json};
use tempfile::TempDir;

fn test_runtime() -> (TempDir, Run, String) {
    let root =
        TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).expect("create tempdir");
    let global = root.path().join("global");
    let repo = root.path().join("repo");
    let workspace = repo.join(".orbit");
    std::fs::create_dir_all(&global).expect("create global root");
    std::fs::create_dir_all(&workspace).expect("create workspace root");
    let runtime =
        orbit_core::composition::from_roots(&global, &workspace).expect("build test runtime");
    (root, runtime, repo.to_string_lossy().into_owned())
}

fn invalid_input_message(result: Result<Value, OrbitError>) -> String {
    match result.expect_err("unknown selector must be refused") {
        OrbitError::InvalidInput(message) => message,
        error => panic!("expected an invalid-input refusal, got {error:?}"),
    }
}

#[test]
fn task_tool_unknown_selectors_give_specific_recovery_hints() {
    if !super::dispatch_admission::isolated(
        "task_selector_hints::task_tool_unknown_selectors_give_specific_recovery_hints",
    ) {
        return;
    }
    let (_root, runtime, workspace) = test_runtime();
    let added = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.add",
        json!({
            "title": "Selector hint fixture",
            "description": "Exercise task selector validation.",
            "complexity": "low",
            "workspace": workspace.clone(),
            "model": "codex"
        }),
    )
    .expect("seed a task through the task API");
    let id = added["id"].as_str().expect("task id");

    let blocked_note = "Waiting for the owner decision.";
    orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.update",
        json!({
            "id": id,
            "status": "blocked",
            "note": blocked_note,
            "model": "codex"
        }),
    )
    .expect("block the fixture task with an explanatory status note");
    let blocked_history = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.show",
        json!({"id": id, "fields": ["history"], "model": "codex"}),
    )
    .expect("read the blocked task history projection");
    assert!(
        blocked_history["history"]
            .as_array()
            .expect("history projection is an array")
            .iter()
            .any(|entry| entry["note"] == blocked_note),
        "the blocked task history carries its status-transition reason: {blocked_history}"
    );

    let final_validation_error = format!(
        "unknown field selector `final_validation_commands`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}. Read `final_validation_commands` only from the injected execution envelope as `task.final_validation_commands`; it is absent when empty and is not an `orbit.task.show` field."
    );
    let shown = invalid_input_message(orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.show",
        json!({"id": id, "fields": ["final_validation_commands"], "model": "codex"}),
    ));
    assert_eq!(shown, final_validation_error);

    let listed = invalid_input_message(orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.list",
        json!({"fields": ["final_validation_commands"], "model": "codex"}),
    ));
    assert_eq!(listed, shown, "list uses the same shared selector message");

    let added_with_invalid_projection =
        invalid_input_message(orbit_core::adapter::tool_execution::run_tool(
            &runtime,
            "orbit.task.add",
            json!({
                "title": "Invalid projection",
                "description": "The invalid selector is rejected before a write.",
                "complexity": "low",
                "workspace": workspace.clone(),
                "fields": ["final_validation_commands"],
                "model": "codex"
            }),
        ));
    assert_eq!(
        added_with_invalid_projection, shown,
        "add uses the same shared selector message"
    );

    let blocked_by = invalid_input_message(orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.show",
        json!({"id": id, "fields": ["blocked_by"], "model": "codex"}),
    ));
    assert_eq!(
        blocked_by,
        format!(
            "unknown field selector `blocked_by`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}. Use `dependencies`, `resolved_dependencies` or `relations` instead."
        )
    );

    let selector_hints = [
        (
            "fleet_notices",
            "Read open notices from injected prompt data `task.fleet_notices` or `orbit.notice.list`; `fleet_notices` is not an `orbit.task.show` field.",
        ),
        (
            "steering",
            "Read the injected steering snapshot as `task.steering`; `steering` is not an `orbit.task.show` field.",
        ),
        (
            "workspace_path",
            "Pass the workspace filter in the `workspace` argument to `orbit.task.show`; `workspace_path` is not a projection field.",
        ),
        (
            "pilot",
            "Read the `pilot` object from a task-pilot receipt comment and its assessment from that comment's artifact path; `pilot` is not an `orbit.task.show` field.",
        ),
        (
            "pilot_assessment",
            "`pilot_assessment` is not a projection field; read `pilot_warnings`, `pilot_notes` or `readiness` for the pilot's findings, or the `pilot` object and `assessment_artifact` on a task-pilot receipt comment.",
        ),
        (
            "snapshot",
            "`snapshot` is a boolean request parameter, not a task-record projection field; pass `snapshot: true` with `workspace` to `orbit.task.show` for the bounded versioned snapshot.",
        ),
        (
            "workspace_id",
            "`workspace_id` is not a projection field; select the `workspace` projection for `{id, name}` or pass the `workspace` filter argument.",
        ),
        (
            "review",
            "`review` is not a task projection field; read review material from the task context, description, comments or artifacts.",
        ),
        (
            "task",
            "The injected task is task context, not a projection field; call `orbit.task.show` with `id` and omit `fields` for the full task readout.",
        ),
        (
            "url",
            "`url` is not a projection field; it is returned on an unprojected single-task result only when a public URL is configured. Omit `fields` to receive it.",
        ),
        (
            "crew_source",
            "`crew_source` is not a projection field; it is returned when `fields` is omitted and records the task's crew assignment provenance. For projected crew data, select `crew`, `resolved_crew` or `crew_model`.",
        ),
        (
            "resolvable_pilot_admission_hold",
            "`resolvable_pilot_admission_hold` is not a projection field; it is returned when `fields` is omitted. It is derived independently of `pilot_warnings`.",
        ),
        (
            "finding_fingerprint",
            "Read `finding_fingerprint` from the injected task context for an invalid-review-finding task; it is not a projection field.",
        ),
        (
            "blocked_reason",
            "`blocked_reason` is not a task projection field; select `history` to read the status-transition note that records why the task was blocked.",
        ),
        (
            "block",
            "`block` is not a task projection field; select `hold` for an active hold or `history` to read the status-transition note that records why the task was blocked.",
        ),
        (
            "pr_url",
            "`pr_url` is not a projection field; use `pr_status` for the pull-request status and `external_refs` for the pull-request number and recorded URL (the latest `github-pr` ref is first; its `id` is the number and its `url` is present only when recorded).",
        ),
        (
            "pr_number",
            "`pr_number` is not a projection field; use `pr_status` for the pull-request status and `external_refs` for the pull-request number and recorded URL (the latest `github-pr` ref is first; its `id` is the number and its `url` is present only when recorded).",
        ),
        (
            "pr",
            "`pr` is not a projection field; use `pr_status` for the pull-request status and `external_refs` for the pull-request number and recorded URL (the latest `github-pr` ref is first; its `id` is the number and its `url` is present only when recorded).",
        ),
        (
            "related_to",
            "`related_to` is a relation type; select `relations` to read task relations.",
        ),
    ];
    for (selector, recovery) in selector_hints {
        let shown = invalid_input_message(orbit_core::adapter::tool_execution::run_tool(
            &runtime,
            "orbit.task.show",
            json!({"id": id, "fields": [selector], "model": "codex"}),
        ));
        assert_eq!(
            shown,
            format!(
                "unknown field selector `{selector}`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}. {recovery}"
            ),
            "the `{selector}` refusal must direct callers to its source"
        );
        assert!(
            !TASK_SHOW_PROJECTION_FIELDS_CSV
                .split(", ")
                .any(|field| field == selector),
            "`{selector}` remains outside the projection vocabulary"
        );
    }

    let list_selector_hints = [
        (
            "completed_at",
            "There is no completion timestamp in the projection; use `status` for the lifecycle state or `updated_at` for the latest change. `created_at` is the task creation time.",
        ),
        (
            "created",
            "Use `created_at` for the creation time, `updated_at` for the latest change, or `status` for the current lifecycle state.",
        ),
        (
            "pr_url",
            "`pr_url` is not a projection field; use `pr_status` for the pull-request status and `external_refs` for the pull-request number and recorded URL (the latest `github-pr` ref is first; its `id` is the number and its `url` is present only when recorded).",
        ),
        (
            "pr_number",
            "`pr_number` is not a projection field; use `pr_status` for the pull-request status and `external_refs` for the pull-request number and recorded URL (the latest `github-pr` ref is first; its `id` is the number and its `url` is present only when recorded).",
        ),
        (
            "pr",
            "`pr` is not a projection field; use `pr_status` for the pull-request status and `external_refs` for the pull-request number and recorded URL (the latest `github-pr` ref is first; its `id` is the number and its `url` is present only when recorded).",
        ),
        (
            "blocked_reason",
            "`blocked_reason` is not a task projection field; select `history` to read the status-transition note that records why the task was blocked.",
        ),
        (
            "block",
            "`block` is not a task projection field; select `hold` for an active hold or `history` to read the status-transition note that records why the task was blocked.",
        ),
    ];
    for (selector, recovery) in list_selector_hints {
        let listed = invalid_input_message(orbit_core::adapter::tool_execution::run_tool(
            &runtime,
            "orbit.task.list",
            json!({"fields": [selector], "model": "codex"}),
        ));
        assert_eq!(
            listed,
            format!(
                "unknown field selector `{selector}`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}. {recovery}"
            ),
            "the `{selector}` list refusal must direct callers to its source"
        );
        assert!(
            !TASK_SHOW_PROJECTION_FIELDS_CSV
                .split(", ")
                .any(|field| field == selector),
            "`{selector}` remains outside the projection vocabulary"
        );
    }

    let external_refs = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.show",
        json!({"id": id, "fields": ["external_refs"], "model": "codex"}),
    )
    .expect("external_refs remains an accepted task projection");
    assert!(external_refs["external_refs"].is_array());

    // A numeric `github-pr` ref without a recorded URL still reports its
    // number; a mixed record keeps the latest PR first and keeps any URL.
    let mixed_id = orbit_core::app::task::add_task(
        &runtime,
        orbit_core::app::task::TaskAddParams {
            title: "Mixed PR refs fixture".to_string(),
            description: "Exercise number-only and with-URL github-pr projection.".to_string(),
            acceptance_criteria: vec!["Mixed PR refs project in delivery order.".to_string()],
            complexity: orbit_types::task::TaskComplexity::Low,
            external_refs: vec![
                orbit_types::task::ExternalRef::github_pr_with_url(
                    "42",
                    Some("https://github.com/o/r/pull/42"),
                )
                .expect("older PR ref with URL"),
                orbit_types::task::ExternalRef::github_pr("43").expect("latest PR ref without URL"),
            ],
            ..Default::default()
        },
    )
    .expect("seed mixed PR refs")
    .id
    .to_string();
    let mixed = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.show",
        json!({"id": mixed_id, "fields": ["external_refs"], "model": "codex"}),
    )
    .expect("read the mixed PR ref projection");
    assert_eq!(
        mixed["external_refs"][0]["id"], "43",
        "the latest recorded `github-pr` stays first: {mixed}"
    );
    assert!(
        mixed["external_refs"][0].get("url").is_none(),
        "a number-only ref reports its number with no URL: {mixed}"
    );
    assert_eq!(
        mixed["external_refs"][1]["id"], "42",
        "the earlier PR stays recorded: {mixed}"
    );
    assert_eq!(
        mixed["external_refs"][1]["url"], "https://github.com/o/r/pull/42",
        "a recorded URL survives the projection: {mixed}"
    );

    let tasks_before = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.list",
        json!({"fields": ["id"], "model": "codex"}),
    )
    .expect("list tasks before the refused add");
    let added_with_warnings = invalid_input_message(orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.add",
        json!({
            "title": "Warnings projection",
            "description": "Warnings is response metadata, not a selectable field.",
            "complexity": "low",
            "workspace": workspace,
            "fields": ["warnings"],
            "model": "codex"
        }),
    ));
    assert!(
        added_with_warnings.starts_with(&format!(
            "unknown field selector `warnings`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}. "
        )) && added_with_warnings.contains("omit `fields` on the original valid `orbit.task.add`"),
        "warnings refusal names the unprojected recovery: {added_with_warnings}"
    );
    assert!(
        !TASK_SHOW_PROJECTION_FIELDS_CSV
            .split(", ")
            .any(|field| field == "warnings"),
        "warnings stays out of the projection vocabulary"
    );
    let tasks_after = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.list",
        json!({"fields": ["id"], "model": "codex"}),
    )
    .expect("list tasks after the refused add");
    assert_eq!(tasks_before, tasks_after, "the refused add creates no task");

    let unknown = invalid_input_message(orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.show",
        json!({"id": id, "fields": ["not_a_task_field"], "model": "codex"}),
    ));
    assert_eq!(
        unknown,
        format!(
            "unknown field selector `not_a_task_field`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}"
        )
    );
}

#[test]
fn task_write_and_show_refusals_name_valid_values() {
    if !super::dispatch_admission::isolated(
        "task_selector_hints::task_write_and_show_refusals_name_valid_values",
    ) {
        return;
    }
    let (_root, runtime, workspace) = test_runtime();
    let added = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.add",
        json!({
            "title": "Value refusal fixture",
            "description": "Exercise task value validation.",
            "complexity": "low",
            "workspace": workspace.clone(),
            "model": "codex"
        }),
    )
    .expect("seed a task through the task API");
    let id = added["id"].as_str().expect("task id");

    for (tool, input, valid_values) in [
        (
            "orbit.task.add",
            json!({
                "title": "Invalid priority",
                "description": "The invalid value is refused before a write.",
                "priority": "urgent",
                "complexity": "low",
                "workspace": workspace.clone(),
                "model": "codex"
            }),
            "valid priorities: low, medium, high, critical",
        ),
        (
            "orbit.task.add",
            json!({
                "title": "Invalid complexity",
                "description": "The invalid value is refused before a write.",
                "priority": "low",
                "complexity": "huge",
                "workspace": workspace.clone(),
                "model": "codex"
            }),
            "valid complexities: low, medium, hard, xhard",
        ),
        (
            "orbit.task.update",
            json!({"id": id, "priority": "urgent", "model": "codex"}),
            "valid priorities: low, medium, high, critical",
        ),
        (
            "orbit.task.update",
            json!({"id": id, "complexity": "huge", "model": "codex"}),
            "valid complexities: low, medium, hard, xhard",
        ),
    ] {
        let message = invalid_input_message(orbit_core::adapter::tool_execution::run_tool(
            &runtime, tool, input,
        ));
        assert!(
            message.contains(valid_values),
            "{tool} refusal must name {valid_values}: {message}"
        );
    }

    let unsupported_view = invalid_input_message(orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.show",
        json!({"id": id, "view": "summary", "model": "codex"}),
    ));
    assert!(
        unsupported_view.contains("the only accepted value is `bounded`"),
        "show refusal must name the accepted view: {unsupported_view}"
    );
}
