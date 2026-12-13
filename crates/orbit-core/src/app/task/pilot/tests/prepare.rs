//! Admissions that land between task-pilot selection and hydration.

use orbit_engine::{Dispatch, RunLifecycle};
use orbit_tools::ToolContext;
use orbit_types::task::{Task, TaskStatus};
use serde_json::{Value, json};

use super::persist::{Workspace, proof, workspace};
use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::app::task::pilot::prepare::hydration_test_hook;
use crate::app::task::{TaskAddParams, TaskUpdateParams};
use crate::runtime::Run;

fn add_task(runtime: &Run, title: &str, status: TaskStatus) -> Task {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.to_string(),
            description: format!("{title} description"),
            acceptance_criteria: vec![format!("{title} is done")],
            plan: format!("{title} plan"),
            status: Some(status),
            ..Default::default()
        },
    )
    .expect("add task")
}

fn run(workspace: &Workspace, action: &str, input: Value) -> Value {
    workspace
        .runtime
        .engine_host()
        .run_deterministic(action, &json!({}), &input, ToolContext::default())
        .unwrap_or_else(|error| panic!("{action}: {error}"))
}

/// Prepare with `task_ids` (empty for automatic discovery) while the hook
/// lands `between` after selection and before hydration.
fn prepare_racing(
    workspace: &Workspace,
    task_ids: &[&str],
    between: impl FnOnce(&crate::runtime::Run) + 'static,
) -> Value {
    hydration_test_hook::install(between);
    let path = workspace.repo.canonicalize().expect("canonicalize repo");
    run(
        workspace,
        "prepare_task_pilot",
        json!({"workspace_path": path, "task_ids": task_ids, "base_branch": "main"}),
    )
}

/// Apply one assessment per prepared task, partition by partition.
fn apply(workspace: &Workspace, prepared: &Value) -> Value {
    let (revision, tree) = proof(prepared);
    let results = prepared["partitions"]
        .as_array()
        .expect("partitions")
        .iter()
        .map(|partition| {
            let tasks = prepared["tasks"]
                .as_array()
                .expect("tasks")
                .iter()
                .filter(|task| {
                    partition["task_ids"]
                        .as_array()
                        .expect("partition task ids")
                        .contains(&task["task_id"])
                })
                .map(|task| {
                    json!({
                        "task_id": task["task_id"],
                        "context_files_before": task["context_files_before"],
                        "context_files_after": ["file:README.md"],
                        "disposition": "selectors",
                        "recommended_crew": "opus",
                        "recommended_complexity": "low",
                        "assessment_rationale": "README.md is the assessed selector.",
                        "validation_approach": "Run the prepare and apply actions.",
                        "confidence": "high",
                        "evidence_gaps": [], "reassessment_triggers": [], "blocked_by": [],
                        "adr_conflicts": [], "utility_warnings": [], "surface_warnings": [],
                        "duplicate_of": Value::Null, "already_landed": Value::Null,
                    })
                })
                .collect::<Vec<_>>();
            json!({
                "partition_index": partition["partition_index"],
                "observed_revision": revision,
                "observed_tree": tree,
                "task_ids": partition["task_ids"],
                "tasks": tasks,
            })
        })
        .collect::<Vec<_>>();
    run(
        workspace,
        "apply_task_pilot_results",
        json!({
            "workspace_path": prepared["workspace_path"],
            "prepared": prepared,
            "results": results,
        }),
    )
}

fn admit(runtime: &Run, task_id: &str) {
    runtime
        .engine_host()
        .admit_task_for_workflow(task_id, "worktree_setup")
        .expect("admit task");
}

fn outcome<'a>(output: &'a Value, task_id: &str) -> &'a Value {
    output["task_outcomes"]
        .as_array()
        .expect("task outcomes")
        .iter()
        .find(|outcome| outcome["task_id"] == task_id)
        .unwrap_or_else(|| panic!("no outcome for {task_id}: {output}"))
}

fn assert_not_piloted(workspace: &Workspace, task_id: &str) {
    let task = task::get_task(workspace.runtime.stored(), task_id).expect("task");
    assert_eq!(task.status, TaskStatus::InProgress);
    assert!(task.context_files.is_empty(), "{:?}", task.context_files);
    assert!(
        task::get_task_history(workspace.runtime.stored(), task_id)
            .expect("history")
            .iter()
            .all(|entry| entry.event != "task_pilot_applied"),
        "apply wrote the admitted task"
    );
}

#[test]
fn automatic_admission_between_selection_and_hydration_settles_superseded() {
    let workspace = workspace(None);
    let admitted = add_task(&workspace.runtime, "admitted", TaskStatus::Backlog);
    let promoted = add_task(&workspace.runtime, "promoted", TaskStatus::Proposed);
    let (admitted_id, promoted_id) = (admitted.id.clone(), promoted.id.clone());
    let prepared = prepare_racing(&workspace, &[], move |runtime| {
        admit(runtime, &admitted_id);
        task::update_task(
            runtime,
            &promoted_id,
            TaskUpdateParams {
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .expect("promote");
    });
    // The admitted task leaves the pilot; the promoted one is still selected
    // and is assessed against its status after the promotion.
    assert_eq!(prepared["task_ids"], json!([promoted.id]), "{prepared}");
    assert_eq!(prepared["tasks"][0]["status"], "backlog", "{prepared}");

    let output = apply(&workspace, &prepared);
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["outcome"], "superseded", "{output}");
    assert_eq!(output["superseded_count"], 1, "{output}");
    assert_eq!(output["applied_count"], 1, "{output}");
    assert_eq!(output["unresolved_count"], 0, "{output}");
    assert!(output["error"].is_null(), "{output}");
    assert_eq!(outcome(&output, &admitted.id)["reason"], "status_changed");
    assert_eq!(
        run(
            &workspace,
            "pipeline_success_guard",
            json!({"result": output})
        )["succeeded"],
        true
    );
    assert_not_piloted(&workspace, &admitted.id);
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &promoted.id)
            .expect("promoted")
            .context_files,
        ["file:README.md"]
    );
}

#[test]
fn explicit_admission_between_selection_and_hydration_settles_superseded() {
    let workspace = workspace(None);
    let task = add_task(&workspace.runtime, "admitted", TaskStatus::Backlog);
    let task_id = task.id.clone();
    let prepared = prepare_racing(&workspace, &[&task.id], move |runtime| {
        admit(runtime, &task_id);
    });
    assert_eq!(prepared["task_ids"], json!([task.id]), "{prepared}");
    assert_eq!(prepared["tasks"][0]["status"], "backlog", "{prepared}");

    let output = apply(&workspace, &prepared);
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["outcome"], "superseded", "{output}");
    assert_eq!(output["superseded_count"], 1, "{output}");
    assert_eq!(output["unresolved_count"], 0, "{output}");
    assert_eq!(outcome(&output, &task.id)["outcome"], "superseded");
    assert_not_piloted(&workspace, &task.id);
}

/// A requirement stored before filing refused it holds promotion.
#[test]
fn unliftable_required_tool_is_a_blocking_pilot_finding() {
    let workspace = workspace(None);
    let params: orbit_store::contract::TaskCreateParams = serde_json::from_value(json!({
        "actor": "test",
        "title": "Stored disallowed requirement",
        "description": "Filed before the requirement was refused.",
        "acceptance_criteria": ["The stored requirement is reported before dispatch."],
        "dependencies": [],
        "relations": [],
        "tags": [],
        "required_tools": ["orbit.auto_task:update"],
        "plan": "Report the requirement.",
        "execution_summary": "",
        "context_files": [],
        "created_by": "test",
        "status": TaskStatus::Proposed,
        "priority": "medium",
        "task_type": "bug",
        "external_refs": [],
        "comments": [],
    }))
    .expect("task create fixture");
    let task = {
        use crate::app::task::TaskRecords;
        workspace
            .runtime
            .stored()
            .stores()
            .task_records()
            .create(params)
            .expect("store a requirement filing would now refuse")
    };

    let activities = workspace
        .runtime
        .base()
        .global_root()
        .join("resources/activities");
    std::fs::create_dir_all(&activities).expect("activity dir");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets/activities/agent_implement.yaml"),
        activities.join("agent_implement.yaml"),
    )
    .expect("seed agent_implement");

    let path = workspace.repo.canonicalize().expect("canonicalize repo");
    let prepared = run(
        &workspace,
        "prepare_task_pilot",
        json!({"workspace_path": path, "task_ids": [task.id], "base_branch": "main"}),
    );
    let warnings = prepared["tasks"][0]["validation_tool_warnings"]
        .as_array()
        .expect("validation findings");
    let finding = warnings
        .iter()
        .find_map(|warning| warning.as_str())
        .unwrap_or_else(|| panic!("no finding: {prepared}"));
    // The finding names the tool and activity it concerns; the hold below
    // is the behavior under test.
    assert!(finding.contains("orbit.auto_task:update"), "{finding}");
    assert!(finding.contains("agent_implement"), "{finding}");

    let assessment = json!({
        "duplicate_of": Value::Null,
        "already_landed": Value::Null,
        "validation_tool_warnings": warnings,
    });
    let held = crate::app::task::pilot::promotion::promotion_findings(
        "prepare_task_pilot",
        &task.id,
        &assessment,
        &[],
        &|_| false,
    )
    .expect("promotion findings");
    assert!(
        held.warnings
            .iter()
            .any(|warning| warning["field"] == "validation_tool_warnings"),
        "the finding must hold promotion before dispatch: {:?}",
        held.warnings
    );
}

#[test]
fn pilot_checks_named_family_actions_against_partial_grants() {
    let workspace = workspace(None);
    let activities = workspace
        .runtime
        .base()
        .global_root()
        .join("resources/activities");
    std::fs::create_dir_all(&activities).expect("activity dir");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets/activities/agent_implement.yaml"),
        activities.join("agent_implement.yaml"),
    )
    .expect("seed agent_implement");
    for (criterion, warning) in [
        (
            r#"Run orbit tool run orbit.auto_task --input '{"action":"list"}' to verify the result."#,
            false,
        ),
        (
            r#"Run orbit.auto_task with action "list" to verify the result."#,
            false,
        ),
        (
            "Run orbit.auto_task with action `list` to verify the result.",
            false,
        ),
        (
            r#"Run orbit.auto_task with action "add" to verify the result."#,
            true,
        ),
        (
            r#"Run orbit.auto_task --input '{"action":"update"}' to verify the result."#,
            true,
        ),
        ("Run orbit.auto_task to verify the result.", true),
        (
            r#"Run orbit.auto_task with action "unknown" to verify the result."#,
            true,
        ),
        (
            r#"Run orbit.auto_task to verify the result. Describe action "list" separately."#,
            true,
        ),
        (
            r#"Run orbit.auto_task with action "list" and action "add" to verify the result."#,
            true,
        ),
        (
            r#"Cannot run orbit.auto_task --input '{"action":"mint"}'; run orbit.auto_task --input '{"action":"list"}'"#,
            false,
        ),
        (
            r#"Cannot run orbit.auto_task --input '{"action":"list"}'; run orbit.auto_task --input '{"action":"mint"}'"#,
            true,
        ),
        (
            r#"Run orbit.auto_task with action "list" and run orbit.run to verify the result."#,
            true,
        ),
        (
            r#"Run orbit.run with action "list" and run orbit.auto_task to verify the result."#,
            true,
        ),
        (
            r#"Run orbit.auto_task with action "list" and run orbit.run with action "list" to verify the result."#,
            false,
        ),
        (
            r#"Run orbit.auto_task with action "list" and action "unknown" to verify the result."#,
            true,
        ),
    ] {
        let task = task::add_task(
            &workspace.runtime,
            TaskAddParams {
                title: "family action".to_string(),
                description: "Check a family action".to_string(),
                acceptance_criteria: vec![criterion.to_string()],
                plan: "Check the result".to_string(),
                status: Some(TaskStatus::Proposed),
                ..Default::default()
            },
        )
        .expect("add task");
        let path = workspace.repo.canonicalize().expect("canonicalize repo");
        let prepared = run(
            &workspace,
            "prepare_task_pilot",
            json!({"workspace_path": path, "task_ids": [task.id], "base_branch": "main"}),
        );
        let warnings = prepared["tasks"][0]["validation_tool_warnings"]
            .as_array()
            .expect("validation findings");
        assert_eq!(
            warnings
                .iter()
                .filter_map(Value::as_str)
                .any(|item| item.contains("allowlist does not grant")),
            warning,
            "{criterion}: {warnings:?}"
        );
    }
}

/// ORB-35163 AC1 names `orbit.pipeline.invoke` as what a runtime test drives,
/// not what the implementer runs, so it must not hold the allowlist check. The
/// implementer instructions in the table still do.
#[test]
fn test_subject_criteria_do_not_hold_the_allowlist_check() {
    let workspace = workspace(None);
    let activities = workspace
        .runtime
        .base()
        .global_root()
        .join("resources/activities");
    std::fs::create_dir_all(&activities).expect("activity dir");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets/activities/agent_implement.yaml"),
        activities.join("agent_implement.yaml"),
    )
    .expect("seed agent_implement");
    for (criterion, warning) in [
        (
            "A runtime test drives a brokered resident cycle holding jobs that calls orbit.pipeline.invoke for store_gc_pipeline with explicit input: {}",
            false,
        ),
        (
            r#"A unit test calls orbit.auto_task with action "add" to verify the result."#,
            false,
        ),
        (
            "An integration test invokes orbit.auto_task to verify the result.",
            false,
        ),
        (
            "Tests run orbit.auto_task with an invalid action to verify the result.",
            false,
        ),
        (
            "After the unit test passes, run orbit.pipeline.invoke to verify the result.",
            true,
        ),
        (
            "A unit test passes and run orbit.auto_task to verify the result.",
            true,
        ),
        ("Run orbit.pipeline.invoke to verify the result.", true),
        (
            "`orbit.pipeline.invoke` must be invoked to verify the result.",
            true,
        ),
        ("A test runs orbit.auto_task and checks the result.", false),
        (
            "The regression tests call orbit.auto_task with a stale revision.",
            false,
        ),
        (
            "Tests pass and run orbit.auto_task to verify the result.",
            true,
        ),
        (
            "Test by calling orbit.auto_task to verify the result.",
            true,
        ),
        (
            "Run tests and invoke orbit.auto_task to verify the result.",
            true,
        ),
        (
            "The agent runs the test and calls orbit.auto_task to verify the result.",
            true,
        ),
        (
            "Run the unit test, then call orbit.auto_task to verify the result.",
            true,
        ),
    ] {
        let task = task::add_task(
            &workspace.runtime,
            TaskAddParams {
                title: "test subject".to_string(),
                description: "Check a test-subject criterion".to_string(),
                acceptance_criteria: vec![criterion.to_string()],
                plan: "Check the result".to_string(),
                status: Some(TaskStatus::Proposed),
                ..Default::default()
            },
        )
        .expect("add task");
        let path = workspace.repo.canonicalize().expect("canonicalize repo");
        let prepared = run(
            &workspace,
            "prepare_task_pilot",
            json!({"workspace_path": path, "task_ids": [task.id], "base_branch": "main"}),
        );
        let warnings = prepared["tasks"][0]["validation_tool_warnings"]
            .as_array()
            .expect("validation findings");
        assert_eq!(
            warnings
                .iter()
                .filter_map(Value::as_str)
                .any(|item| item.contains("allowlist does not grant")),
            warning,
            "{criterion}: {warnings:?}"
        );
    }
}

/// ORB-36273: a slash-delimited transport label (`over MCP/JSON-RPC`) still
/// names the MCP transport for a registered CLI-only tool, even when the
/// lane grants the tool. A crate path alone (`crates/orbit-mcp/...`) names
/// the crate, never the transport [ORB-36026].
/// ORB-36328: a relative path rooted at `mcp/` (`mcp/mod.rs`) names the
/// crate module, never the transport.
#[test]
fn slash_delimited_mcp_transport_warns_for_cli_only_tool_even_when_granted() {
    let workspace = workspace(None);
    let activities = workspace
        .runtime
        .base()
        .global_root()
        .join("resources/activities");
    std::fs::create_dir_all(&activities).expect("activity dir");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets/activities/agent_implement.yaml"),
        activities.join("agent_implement.yaml"),
    )
    .expect("seed agent_implement");
    // The original crate-path incident mentioned the internal docs, source,
    // and sync script together. Keep that exact criterion at the prepare
    // boundary so its path references cannot be mistaken for MCP transport.
    const PATH_AND_CLI_ONLY_TOOL: &str = concat!(
        "`crates/orbit-core/assets/skills/orbit/references/setup/distributed-drain-setup.md` ",
        "lists all six internal drain RPC operations (including `effort` / ",
        "`orbit.drain.claim.effort`) matching `crates/orbit-mcp/src/internal_drain.rs:10-24`, and ",
        "`scripts/plugins/sync-plugin-skills.sh` syncs ",
        "`plugin/skills/orbit/references/setup/distributed-drain-setup.md`.",
    );
    for (criterion, required_tools, wants_transport, wants_allowlist_warning) in [
        // The regression: an explicit public MCP call to a registered
        // CLI-only tool, granted yet still a transport contradiction.
        (
            "Call `orbit.drain.claim.effort` over MCP/JSON-RPC.",
            vec!["orbit.drain.claim.effort".to_string()],
            true,
            false,
        ),
        (
            "Call `orbit.drain.claim.effort` over MCP/JSON-RPC.",
            Vec::<String>::new(),
            true,
            false,
        ),
        // Preserved positive controls: explicit MCP labels and protocol
        // markers warn for a registered CLI-only tool.
        (
            "Call `orbit.drain.claim.effort` over MCP.",
            vec!["orbit.drain.claim.effort".to_string()],
            true,
            false,
        ),
        (
            "Call `orbit.drain.claim.effort` through tools/call.",
            vec!["orbit.drain.claim.effort".to_string()],
            true,
            false,
        ),
        (
            "Call `orbit.drain.claim.effort` via MCP.",
            vec!["orbit.drain.claim.effort".to_string()],
            true,
            false,
        ),
        (
            "Call `orbit.drain.claim.effort` through tools/list.",
            vec!["orbit.drain.claim.effort".to_string()],
            true,
            false,
        ),
        // Previously fixed ORB-36026 examples stay silent: a crate path and
        // provenance prose name no transport.
        (
            "The `crates/orbit-mcp/src/internal_drain.rs` module documents `orbit.drain.claim.effort` for operators.",
            Vec::<String>::new(),
            false,
            false,
        ),
        (PATH_AND_CLI_ONLY_TOOL, Vec::<String>::new(), false, false),
        // ORB-36328: a relative path rooted at `mcp/` is a module path,
        // not a transport, even though it starts with `mcp/`.
        (
            "The `mcp/mod.rs` module under orbit-tools/src shows why `orbit.drain.claim.effort` is absent from the public tool catalog.",
            Vec::<String>::new(),
            false,
            false,
        ),
        (
            "The `mcp/server/mod.rs` module documents `orbit.drain.claim.effort` for operators.",
            Vec::<String>::new(),
            false,
            false,
        ),
        // The GitHub run-parameter provenance criterion names tool schemas;
        // it neither invokes the tools nor depends on lane credentials.
        (
            "The `run` parameter description of `github.run.view` and `github.run.logs` states that it takes the `run_id` value returned by `github.run.list` or `github.run.view`, and that it is passed as `run`.",
            Vec::<String>::new(),
            false,
            false,
        ),
    ] {
        let task = task::add_task(
            &workspace.runtime,
            TaskAddParams {
                title: "mcp transport".to_string(),
                description: "Check an MCP transport criterion".to_string(),
                acceptance_criteria: vec![criterion.to_string()],
                required_tools: required_tools.clone(),
                plan: "Check the result".to_string(),
                status: Some(TaskStatus::Proposed),
                ..Default::default()
            },
        )
        .expect("add task");
        let path = workspace.repo.canonicalize().expect("canonicalize repo");
        let prepared = run(
            &workspace,
            "prepare_task_pilot",
            json!({"workspace_path": path, "task_ids": [task.id], "base_branch": "main"}),
        );
        let warnings = prepared["tasks"][0]["validation_tool_warnings"]
            .as_array()
            .expect("validation findings");
        let transport = warnings
            .iter()
            .filter_map(Value::as_str)
            .any(|item| item.contains("over MCP"));
        assert_eq!(transport, wants_transport, "{criterion}: {warnings:?}");
        let allowlist_warning = warnings
            .iter()
            .filter_map(Value::as_str)
            .any(|item| item.contains("allowlist does not grant"));
        assert_eq!(
            allowlist_warning, wants_allowlist_warning,
            "allowlist warning for {criterion}: {warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .filter_map(Value::as_str)
                .all(|item| !item.contains("GitHub authentication")),
            "unexpected GitHub authentication warning for {criterion}: {warnings:?}"
        );
    }
}
