//! Shared fixtures and tool-boundary helpers for resident authority scenarios.

use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_types::task::TaskArtifact;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde_json::{Value, json};
use std::path::Path;

pub(super) const CONFIG: &str =
    "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n";

pub(super) const QUOTE: &str = "you may dispatch in this workspace, not merge";

pub(super) fn runtime_at(root: &Path) -> Run {
    crate::scenarios::require_isolated_mutable_fixture("resident_authority::support::runtime_at");
    let global = root.join("home/.orbit");
    let orbit = root.join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    orbit_core::composition::from_roots(&global, &orbit).unwrap()
}

pub(super) fn operator() -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    }
}

pub(super) fn orchestrator() -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: [McpCapability::Agent].into(),
        origin_session_id: Some("mcp-session-1".into()),
        ..Default::default()
    }
}

pub(super) fn call(
    runtime: &Run,
    tool: &str,
    input: Value,
    session: &ToolSessionContext,
) -> Result<Value, String> {
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        runtime,
        tool,
        input,
        None,
        None,
        ToolEntryPoint::Mcp,
        session.clone(),
    )
    .map(|outcome| outcome.value)
    .map_err(|error| error.to_string())
}

/// A tagged assignment with a mandate covering this workspace.
pub(super) fn mandate(runtime: &Run, deadline: &str) -> (String, String) {
    let workspace = runtime.base().workspace_id().unwrap();
    let id = task::add_task(
        runtime,
        TaskAddParams {
            title: "[orchestration]: scribe v2 - opus".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Deliver the remaining scribe v2 slices",
        "exit_criteria": ["Every scribe-v2 task is done or rejected"],
        "deadline": deadline,
        "workspaces": [workspace],
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        runtime,
        &id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    (id, workspace)
}

pub(super) fn show(runtime: &Run, id: &str) -> Value {
    call(
        runtime,
        "orbit.resident.show",
        json!({"task_id": id}),
        &operator(),
    )
    .unwrap()
}
