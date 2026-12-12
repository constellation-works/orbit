//! A requeue that preserved an owner-local publication keeps the task from
//! every claim: a claimed leaf carries only candidates claims kept, so it
//! would implement the task again and open a second pull request. The
//! owner's own next run adopts the published branch and pull request.

use orbit_engine::HostEnvironment;
use orbit_tools::ToolContext;
use orbit_types::tool::{McpCapability, McpTransport, ToolSessionContext};
use std::collections::BTreeSet;

use super::published_owner::{next, publication, requeue};
use super::*;

/// `name` called as a follower machine reaching the owner over SSH.
fn as_follower(f: &Fixture, name: &str, input: Value) -> Value {
    let session = ToolSessionContext {
        caller_machine_id: Some("hm_follower".into()),
        process_machine_id: Some("hm_owner".into()),
        transport: Some(McpTransport::SshMcp),
        effective_capabilities: BTreeSet::from([McpCapability::Agent]),
        ..ToolSessionContext::default()
    };
    orbit_core::test_support::EngineHost::new(f.runtime.run())
        .run_tool_with_context(
            name,
            input,
            ToolContext {
                session_context: session,
                ..ToolContext::default()
            },
        )
        .unwrap_or_else(|error| panic!("{name}: {error}"))
}

pub(super) fn a_preserved_publication_is_held_from_claims_for_the_owner_run() {
    let mut f = Fixture::new();
    publication(&mut f);
    requeue(&mut f);
    let probe = as_follower(&f, "orbit.drain.probe", json!({}));
    let pulled = as_follower(
        &f,
        "orbit.task.pull",
        json!({
            "request_id": "published-pull-hold",
            "caller_version": probe["binary_version"],
            "caller_schema": probe["protocol_schema"],
            "caller_fingerprint": probe["protocol_fingerprint"],
            "review_gate": true,
            "ship": probe["ship"],
            "run_context": {"run_id": "follower-drain", "job_name": "workspace_pull_pipeline"},
            "os": "linux",
        }),
    );
    let receipt = &pulled["receipt"];
    assert!(receipt["task"].is_null(), "{pulled}");
    assert!(receipt["claim"].is_null(), "{pulled}");
    let held = receipt["deferred_conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|conflict| conflict["task_id"] == f.task.as_str())
        .unwrap_or_else(|| panic!("the task is held: {pulled}"));
    let reason = held["reason"].as_str().unwrap();
    assert!(reason.starts_with("published_resume:"), "{reason}");
    assert!(reason.contains("pull request #17"), "{reason}");

    // The owner's own next run carries the publication into the same PR.
    let (run, setup) = next(&f);
    let resumed = f.action(
        "candidate_resume",
        json!({
            "job_run_id": run.run_id,
            "task_ids": [f.task],
            "workspace_path": setup["workspace_path"],
            "base_sha": setup["base_sha"],
        }),
    );
    assert_eq!(resumed["outcome"], "resumed_carried", "{resumed}");
    assert_eq!(resumed["implement"], false, "{resumed}");
    assert_eq!(resumed["reused_branch"], f.branch, "{resumed}");
    assert_eq!(resumed["prior_pull_request"], "17", "{resumed}");
}
