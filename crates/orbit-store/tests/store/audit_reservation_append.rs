//  The narrow append path reserves a mutating call's audit record and
//  completes it with its row in one transaction, as the store write path does.

fn reserved_call(execution_id: &str) -> orbit_store::contract::AuditReservationParams {
    orbit_store::contract::AuditReservationParams {
        execution_id: execution_id.to_string(),
        tool_name: "orbit.task.add".to_string(),
        entry_point: "run".to_string(),
        role: "codex".to_string(),
        workspace_id: Some("ws".to_string()),
        task_id: None,
        job_run_id: None,
        activity_id: None,
        pid: std::process::id(),
        pid_start_time: None,
        peer_pid: None,
        host: None,
        target: Some(orbit_store::contract::AUDIT_RESERVATION_NO_TARGET.to_string()),
        destination_workspace_id: None,
    }
}

fn completed_row(execution_id: &str) -> orbit_store::contract::AuditEventInsertParams {
    orbit_store::contract::AuditEventInsertParams {
        execution_id: execution_id.to_string(),
        command: "tool".to_string(),
        subcommand: Some("run".to_string()),
        tool_name: Some("orbit.task.add".to_string()),
        target_type: Some("tool".to_string()),
        target_id: Some("orbit.task.add".to_string()),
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
        workspace_id: Some("ws".to_string()),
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

#[test]
fn append_path_reserves_and_completes_an_audit_record() {
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let path = root.path().join("orbit.db");
    let store = Store::open(&path).unwrap();

    Store::reserve_audit_at_path(&path, &reserved_call("kept"), None).unwrap();
    Store::reserve_audit_at_path(&path, &reserved_call("completed"), None).unwrap();
    let held = store.read().unwrap().audit_reservation().list().unwrap();
    assert_eq!(held.len(), 2);
    assert!(held.iter().all(|held| held.unresolved_at.is_none()));

    // A completion that fails keeps the reservation and writes no row.
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER refuse_kept BEFORE INSERT ON audit_events
         WHEN NEW.execution_id = 'kept'
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .unwrap();
    drop(conn);
    Store::complete_reserved_audit_at_path(&path, &completed_row("kept"), Default::default())
        .expect_err("the refused completion fails");

    Store::complete_reserved_audit_at_path(&path, &completed_row("completed"), Default::default())
        .unwrap();

    // A completion whose reservation is not there deletes nothing, so its row
    // rolls back with it, on either write path.
    Store::complete_reserved_audit_at_path(&path, &completed_row("unreserved"), Default::default())
        .expect_err("a completion with no reservation fails");
    store
        .write(|tx| {
            tx.audit_event()
                .insert_with_invocation(&completed_row("unreserved-tx"), Default::default())?;
            tx.audit_reservation().consume("unreserved-tx")
        })
        .expect_err("a completion with no reservation fails");

    let snapshot = store.read().unwrap();
    let reservations = snapshot.audit_reservation();
    assert!(reservations.get("completed").unwrap().is_none());
    assert!(reservations.get("kept").unwrap().is_some());
    let rows = snapshot.audit_event();
    assert!(rows.execution_exists("completed").unwrap());
    assert!(!rows.execution_exists("kept").unwrap());
    assert!(!rows.execution_exists("unreserved").unwrap());
    assert!(!rows.execution_exists("unreserved-tx").unwrap());
}
