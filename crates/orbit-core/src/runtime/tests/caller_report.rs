//! A process beside a run's broker reports its audit rows to the run's host
//! through the reporter composition gives it; `orbit-runtime` alone cannot
//! reach the broker, so this needs a runtime composed by this crate.

use orbit_common::EnvSnapshot;
use orbit_store::contract::AuditEventInsertParams;

use crate::runtime::{StateAccess, Stored};

fn row(execution_id: &str) -> AuditEventInsertParams {
    AuditEventInsertParams {
        execution_id: execution_id.to_string(),
        command: "tool".to_string(),
        subcommand: Some("run".to_string()),
        tool_name: Some("orbit.task.show".to_string()),
        target_type: Some("tool".to_string()),
        target_id: Some("orbit.task.show".to_string()),
        role: "codex".to_string(),
        status: orbit_types::telemetry::AuditEventStatus::Success,
        exit_code: 0,
        duration_ms: 1,
        working_directory: ".".to_string(),
        arguments_json: None,
        stdout_truncated: None,
        stderr_truncated: None,
        error_message: None,
        host: None,
        pid: std::process::id(),
        session_id: None,
        workspace_id: None,
        caller_machine_id: None,
        caller_machine_name: None,
        process_machine_id: None,
        process_machine_name: None,
        transport: None,
        effective_capabilities: Default::default(),
        origin_session_id: None,
        mcp_call_id: None,
        lease_id: None,
        task_id: None,
        job_run_id: None,
        activity_id: None,
        step_index: None,
    }
}

/// Beside a run's broker this process writes nothing to its own audit
/// database: a stored layer opened without a reporter refuses the row, and a
/// reservation is refused, since what runs here is reported once it ends.
#[test]
fn beside_a_broker_no_row_or_reservation_is_written_here() {
    let root = tempfile::tempdir().expect("tempdir");
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).expect("global");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let runtime = crate::composition::from_roots(&global, &workspace).expect("runtime");
    let socket = root.path().join("broker.sock");
    let runtime = crate::test_support::with_runtime_env(
        runtime,
        EnvSnapshot::from_vars([("ORBIT_PLUGIN_BROKER", socket.as_os_str())]),
    );
    let store = runtime.stored().sqlite_store().expect("store");
    let stored = Stored::open(
        runtime.base().clone(),
        store.clone(),
        StateAccess::Write,
        None,
        Default::default(),
    )
    .expect("stored");
    assert!(stored.reports_to_host());

    let error = stored
        .record_audit_event_with_invocation(&row("unreported"), Default::default())
        .expect_err("a row with no way to its run's host is refused");

    assert!(
        error
            .to_string()
            .contains("opened without a way to reach it"),
        "{error}"
    );
    assert!(
        !store
            .read()
            .expect("read")
            .audit_event()
            .execution_exists("unreported")
            .expect("lookup"),
        "nothing was written locally"
    );

    let reservation = orbit_store::contract::AuditReservationParams {
        execution_id: "unreserved".to_string(),
        tool_name: "orbit.task.update".to_string(),
        entry_point: "mcp".to_string(),
        role: "codex".to_string(),
        workspace_id: None,
        task_id: None,
        job_run_id: None,
        activity_id: None,
        pid: std::process::id(),
        pid_start_time: None,
        peer_pid: None,
        host: None,
        target: None,
        destination_workspace_id: None,
    };
    for stored in [runtime.stored(), &stored] {
        let error = stored
            .reserve_audit_record(&reservation, None)
            .expect_err("a reservation beside a broker is refused");
        assert!(
            error.to_string().contains("holds no audit reservation"),
            "{error}"
        );
    }
    assert!(
        store
            .read()
            .expect("read")
            .audit_reservation()
            .list()
            .expect("list")
            .is_empty(),
        "no reservation was written"
    );
}
