//! A call delivered to a remote owner inside a reserved call is a step of
//! that call, settled by the owner's answer. Only an answer lost after the
//! call was sent leaves it unknown, and a read-only call is no effect.

use orbit_common::{OrbitError, RemoteToolCode};
use orbit_store::Store;
use orbit_store::contract::{
    AUDIT_RESERVATION_NO_TARGET, AuditReservationParams, AuditStepOutcome,
};
use orbit_tools::{ToolExecutionKind, ToolRegistry};
use serde_json::{Value, json};

use crate::run::owner_call::deliver_to_owner;

#[test]
fn an_owner_call_is_a_step_settled_by_the_owners_answer() {
    let store = Store::open_in_memory().unwrap();
    store
        .write(|tx| {
            tx.audit_reservation().insert(&AuditReservationParams {
                execution_id: "call".to_string(),
                tool_name: "orbit.drain.run".to_string(),
                entry_point: "cli".to_string(),
                role: "operator".to_string(),
                workspace_id: None,
                task_id: None,
                job_run_id: None,
                activity_id: None,
                pid: std::process::id(),
                pid_start_time: None,
                peer_pid: None,
                host: None,
                target: Some(AUDIT_RESERVATION_NO_TARGET.to_string()),
                destination_workspace_id: None,
            })
        })
        .unwrap();
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    assert_eq!(
        registry.execution_kind("orbit.task.show"),
        Some(ToolExecutionKind::ReadOnly)
    );
    let _steps = orbit_store::AuditStepScope::record_for("call");
    let deliver = |name: &str, answer: Result<Value, OrbitError>| {
        let _ = deliver_to_owner(&store, &registry, "box/ws_owner", name, || answer);
    };

    deliver("orbit.task.show", Ok(json!({})));
    deliver("orbit.task.update", Ok(json!({})));
    deliver(
        "orbit.task.update",
        Err(OrbitError::RemoteTool {
            code: RemoteToolCode::InvalidInput,
            message: "no such field".to_string(),
            payload: Value::Null,
        }),
    );
    deliver(
        "orbit.task.update",
        Err(OrbitError::OwnerUnavailable("no route".to_string())),
    );
    deliver(
        "orbit.task.update",
        Err(OrbitError::OutcomeUnknown {
            mcp_call_id: "box/orbit.task.update#4".to_string(),
            message: "the session closed".to_string(),
        }),
    );

    let steps = store.read().unwrap().audit_step().list("call").unwrap();
    let recorded: Vec<_> = steps
        .iter()
        .map(|step| {
            (
                step.kind.as_str(),
                step.target.as_deref().unwrap_or_default(),
                step.outcome,
                step.receipt.as_deref(),
            )
        })
        .collect();
    let target = "orbit.task.update on box/ws_owner";
    assert_eq!(
        recorded,
        [
            (
                "remote_owner_call",
                target,
                AuditStepOutcome::Committed,
                Some("the owner replied"),
            ),
            (
                "remote_owner_call",
                target,
                AuditStepOutcome::Aborted,
                Some("the owner answered with an error: invalid_input"),
            ),
            (
                "remote_owner_call",
                target,
                AuditStepOutcome::Aborted,
                Some("not delivered: owner unavailable: no route"),
            ),
            (
                "remote_owner_call",
                target,
                AuditStepOutcome::Prepared,
                None
            ),
        ],
        "the read-only show is not recorded"
    );
}
