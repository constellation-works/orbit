//! Policy denial counts through the public audit repository.

use orbit_store::Store;
use orbit_store::contract::{AuditEventInsertParams, AuditInvocationFields};
use orbit_types::telemetry::AuditEventStatus;

#[test]
fn denied_calls_can_share_a_trace_without_changing_legacy_counts() {
    let store = Store::open_in_memory().unwrap();
    let seed = |execution_id: &str,
                command: &str,
                operation: &str,
                trace_id: Option<&str>,
                mcp_call_id: Option<&str>,
                arguments: Option<&str>| {
        let params = AuditEventInsertParams {
            arguments_json: arguments.map(str::to_owned),
            mcp_call_id: mcp_call_id.map(str::to_owned),
            session_id: Some("fixture-session".into()),
            status: AuditEventStatus::Denied,
            target_id: Some(operation.into()),
            tool_name: (command == "tool").then(|| operation.into()),
            ..AuditEventInsertParams::unattributed(execution_id.into(), command)
        };
        store
            .write(|tx| {
                tx.audit_event().insert_with_invocation(
                    &params,
                    AuditInvocationFields {
                        trace_id,
                        ..Default::default()
                    },
                )
            })
            .unwrap();
    };
    let counts = || {
        store
            .read()
            .unwrap()
            .audit_event()
            .denials_by_operation(None, &[])
            .unwrap()
    };

    for (auth_id, tool_id, operation, trace_id, request_id) in [
        (
            "old-auth-1",
            "old-tool-1",
            "legacy.trace",
            Some("old-trace"),
            None,
        ),
        (
            "old-auth-2",
            "old-tool-2",
            "legacy.mcp",
            None,
            Some("old-request"),
        ),
    ] {
        seed(
            auth_id,
            "authorization",
            operation,
            trace_id,
            request_id,
            None,
        );
        seed(tool_id, "tool", operation, trace_id, request_id, None);
    }
    seed(
        "old-tool-3",
        "tool",
        "legacy.execution",
        None,
        None,
        Some("malformed"),
    );
    let legacy_counts = vec![
        ("legacy.execution".into(), 1),
        ("legacy.mcp".into(), 1),
        ("legacy.trace".into(), 1),
    ];
    assert_eq!(counts(), legacy_counts);

    let trace_id = Some("shared-trace");
    let correlation = Some(r#"{"denial_correlation_version":1}"#);
    seed("call-1", "tool", "fs.read", trace_id, None, correlation);
    for id in ["check-1", "check-2"] {
        seed(
            id,
            "authorization",
            "fs.read",
            trace_id,
            None,
            Some(r#"{"dispatch_execution_id":"call-1"}"#),
        );
    }
    seed("call-2", "tool", "fs.read", trace_id, None, correlation);
    seed(
        "call-3",
        "authorization",
        "fs.read",
        trace_id,
        None,
        correlation,
    );
    seed("call-4", "tool", "fs.write", trace_id, None, correlation);
    seed("", "tool", "proc.spawn", trace_id, None, correlation);

    let mut expected = vec![("fs.read".into(), 3), ("fs.write".into(), 1)];
    expected.extend(legacy_counts);
    expected.push(("proc.spawn".into(), 1));
    assert_eq!(counts(), expected);
}
