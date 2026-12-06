#[test]
fn audit_presence_and_partitioned_reads_require_string_envelope_ids() {
    let store = Store::open_in_memory().unwrap();
    let payloads = [
        ("number", r#"{"event_id":123,"body_kind":"step_started"}"#),
        ("boolean", r#"{"event_id":true,"body_kind":"step_started"}"#),
        ("array", r#"{"event_id":[],"body_kind":"step_started"}"#),
        ("object", r#"{"event_id":{},"body_kind":"step_started"}"#),
        ("null", r#"{"event_id":null,"body_kind":"step_started"}"#),
        ("missing", r#"{"body_kind":"step_started"}"#),
        ("malformed", "{"),
        ("valid", r#"{"event_id":"good","body_kind":"step_started"}"#),
        ("mixed", r#"{"event_id":false,"body_kind":"step_started"}"#),
        (
            "mixed",
            r#"{"event_id":"good-mixed","body_kind":"step_started"}"#,
        ),
    ];
    for (index, (run, payload)) in payloads.iter().enumerate() {
        store
            .write(|tx| {
                tx.v2_audit().insert(&V2AuditEventInsertParams {
                    workspace_id: "ws".into(),
                    event_id: format!("row-{index}"),
                    source: "v2_envelope".into(),
                    schema_version: 1,
                    event_type: "step_started".into(),
                    ts: chrono::Utc::now(),
                    run_id: (*run).into(),
                    agent_identity: "agent".into(),
                    parent_event_id: None,
                    workspace_path: None,
                    payload_json: (*payload).into(),
                })
            })
            .unwrap();
    }
    let runs = payloads
        .iter()
        .map(|(run, _)| (*run).to_string())
        .collect::<Vec<_>>();
    let present = store
        .read()
        .unwrap()
        .v2_audit()
        .run_ids_with_events("ws", &runs, Some("v2_envelope"))
        .unwrap();
    assert_eq!(present, HashSet::from(["valid".into(), "mixed".into()]));
    let rows = store
        .read()
        .unwrap()
        .v2_audit()
        .list_for_runs_partitioned("ws", &runs, Some("v2_envelope"), Some("step_started"), 10)
        .unwrap();
    assert_eq!(rows.len(), 2);
    let filter = V2AuditEventFilter {
        workspace_id: "ws".into(),
        body_kinds: vec!["step_started".into()],
        ..Default::default()
    };
    assert_eq!(store.read().unwrap().v2_audit().count(&filter).unwrap(), 2);
}

#[test]
fn audit_event_with_json_keyed_credentials_is_stored_redacted_and_valid() {
    let store = Store::open_in_memory().unwrap();
    let payload = r#"{"event_id":"keyed","body_kind":"step_failed","headers":{"authorization":"Basic dXNlcjpwYXNz"},"x-api-key":"bare-xapi-key-value-01","api_key":"12345678901234567890","my_api_key":"prefixed-api-key-value1","serviceApiKey":"camel-api-key-value-001","note":"visible-value","api_keyboard":"ordinarybuildvalue"}"#;
    store
        .write(|tx| {
            tx.v2_audit().insert(&V2AuditEventInsertParams {
                workspace_id: "ws".into(),
                event_id: "keyed-row".into(),
                source: "v2_envelope".into(),
                schema_version: 1,
                event_type: "step_failed".into(),
                ts: chrono::Utc::now(),
                run_id: "keyed".into(),
                agent_identity: "agent".into(),
                parent_event_id: None,
                workspace_path: None,
                payload_json: payload.into(),
            })
        })
        .unwrap();
    let rows = store
        .read()
        .unwrap()
        .v2_audit()
        .list(&V2AuditEventFilter {
            workspace_id: "ws".into(),
            run_id: Some("keyed".into()),
            source: Some("v2_envelope".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rows.len(), 1);
    let stored = &rows[0].payload_json;
    for secret in [
        "dXNlcjpwYXNz",
        "bare-xapi-key-value-01",
        "12345678901234567890",
        "prefixed-api-key-value1",
        "camel-api-key-value-001",
    ] {
        assert!(!stored.contains(secret), "secret leaked: {stored}");
    }
    let parsed: serde_json::Value = serde_json::from_str(stored)
        .unwrap_or_else(|err| panic!("stored payload is not valid JSON: {err}: {stored}"));
    assert_eq!(parsed["headers"]["authorization"], "[REDACTED_AUTH]");
    assert_eq!(parsed["x-api-key"], "[REDACTED_AUTH]");
    assert_eq!(parsed["api_key"], "[REDACTED_AUTH]");
    assert_eq!(parsed["my_api_key"], "[REDACTED_AUTH]");
    assert_eq!(parsed["serviceApiKey"], "[REDACTED_AUTH]");
    assert_eq!(parsed["note"], "visible-value");
    assert_eq!(parsed["api_keyboard"], "ordinarybuildvalue");
}

#[test]
fn audit_event_with_url_query_key_stays_valid_json_and_hides_the_key() {
    let store = Store::open_in_memory().unwrap();
    // Raw secret, and the already-redacted form a step produces before the
    // event is serialized: both place the URL at the end of the message, so
    // a whole-payload regex pass would consume the JSON terminators.
    let cases = [
        (
            "raw",
            "url-secret-123",
            r#"{"event_id":"raw","body_kind":"step_failed","message":"request failed https://example.test/?key=url-secret-123"}"#,
        ),
        (
            "pre-redacted",
            "[REDACTED_AUTH]",
            r#"{"event_id":"pre","body_kind":"step_failed","message":"request failed https://example.test/?key=[REDACTED_AUTH]"}"#,
        ),
    ];
    for (index, (run, _secret, payload)) in cases.iter().enumerate() {
        store
            .write(|tx| {
                tx.v2_audit().insert(&V2AuditEventInsertParams {
                    workspace_id: "ws".into(),
                    event_id: format!("url-row-{index}"),
                    source: "v2_envelope".into(),
                    schema_version: 1,
                    event_type: "step_failed".into(),
                    ts: chrono::Utc::now(),
                    run_id: (*run).into(),
                    agent_identity: "agent".into(),
                    parent_event_id: None,
                    workspace_path: None,
                    payload_json: (*payload).into(),
                })
            })
            .unwrap();
    }
    for (run, secret, _payload) in &cases {
        let rows = store
            .read()
            .unwrap()
            .v2_audit()
            .list(&V2AuditEventFilter {
                workspace_id: "ws".into(),
                run_id: Some((*run).into()),
                source: Some("v2_envelope".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(rows.len(), 1, "one stored row for {run}");
        let stored = &rows[0].payload_json;
        assert!(
            !stored.contains(secret) || *secret == "[REDACTED_AUTH]",
            "secret leaked for {run}: {stored}"
        );
        assert!(
            !stored.contains("url-secret-123"),
            "raw secret leaked for {run}: {stored}"
        );
        // The snapshot path (`serde_json::from_str` per row) must succeed.
        let parsed: serde_json::Value = serde_json::from_str(stored).unwrap_or_else(|err| {
            panic!("stored payload is not valid JSON for {run}: {err}: {stored}")
        });
        assert_eq!(
            parsed["body_kind"], "step_failed",
            "structure kept for {run}"
        );
        let message = parsed["message"].as_str().unwrap();
        assert!(
            message.contains("?key=[REDACTED_AUTH]"),
            "key hidden for {run}: {message}"
        );
        assert!(
            message.starts_with("request failed https://example.test/"),
            "message kept for {run}: {message}"
        );
    }
}

#[test]
fn list_for_body_kind_crew_is_not_crowded_out_by_other_crews() {
    let store = Store::open_in_memory().unwrap();
    let base = chrono::Utc::now();
    store
        .write(|tx| {
            for offset in 0..2 {
                tx.v2_audit().insert(&V2AuditEventInsertParams {
                    workspace_id: "ws".into(),
                    event_id: format!("target-miss-{offset}"),
                    source: "v2_envelope".into(),
                    schema_version: 1,
                    event_type: "activity.image_canary_checked".into(),
                    ts: base + chrono::Duration::seconds(offset),
                    run_id: format!("run-target-{offset}"),
                    agent_identity: "fixture".into(),
                    parent_event_id: None,
                    workspace_path: None,
                    payload_json: serde_json::json!({
                        "event_id": format!("target-miss-{offset}"),
                        "body_kind": "image_canary_checked",
                        "crew": "target_crew",
                        "seen": false,
                    })
                    .to_string(),
                })?;
            }
            for offset in 0..550 {
                tx.v2_audit().insert(&V2AuditEventInsertParams {
                    workspace_id: "ws".into(),
                    event_id: format!("other-{offset}"),
                    source: "v2_envelope".into(),
                    schema_version: 1,
                    event_type: "activity.image_canary_checked".into(),
                    ts: base + chrono::Duration::seconds(10 + offset),
                    run_id: format!("run-other-{offset}"),
                    agent_identity: "fixture".into(),
                    parent_event_id: None,
                    workspace_path: None,
                    payload_json: serde_json::json!({
                        "event_id": format!("other-{offset}"),
                        "body_kind": "image_canary_checked",
                        "crew": "other_crew",
                        "seen": true,
                    })
                    .to_string(),
                })?;
            }
            Ok(())
        })
        .unwrap();

    let rows = store
        .read()
        .unwrap()
        .v2_audit()
        .list_for_body_kind_crew("ws", "image_canary_checked", "target_crew", Some(500))
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].event_id, "target-miss-1");
    assert_eq!(rows[1].event_id, "target-miss-0");
}

fn seed_crew_canaries(store: &Store, crew: &str, first_second: i64, count: i64) {
    let base = chrono::Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();
    store
        .write(|tx| {
            for offset in 0..count {
                let event_id = format!("{crew}-{offset}");
                tx.v2_audit().insert(&V2AuditEventInsertParams {
                    workspace_id: "ws".into(),
                    event_id: event_id.clone(),
                    source: "v2_envelope".into(),
                    schema_version: 1,
                    event_type: "activity.image_canary_checked".into(),
                    ts: base + chrono::Duration::seconds(first_second + offset),
                    run_id: format!("run-{event_id}"),
                    agent_identity: "fixture".into(),
                    parent_event_id: None,
                    workspace_path: None,
                    payload_json: serde_json::json!({
                        "event_id": event_id,
                        "body_kind": "image_canary_checked",
                        "crew": crew,
                        "seen": true,
                    })
                    .to_string(),
                })?;
            }
            Ok(())
        })
        .unwrap();
}

/// Runs the crew lookup through the public repository and returns its rows,
/// the VDBE steps SQLite spent on the statement and that statement's plan.
fn crew_lookup_work(store: &Store, crew: &str) -> (Vec<String>, i32, String) {
    use std::sync::{Arc, Mutex};

    let steps = Arc::new(Mutex::new(Vec::<(String, i32)>::new()));
    {
        let sink = Arc::clone(&steps);
        let conn = store.connection();
        let mut conn = conn.lock().unwrap();
        conn.trace_v2(
            rusqlite::trace::TraceEventCodes::SQLITE_TRACE_PROFILE,
            Some(move |event: rusqlite::trace::TraceEvent<'_>| {
                if let rusqlite::trace::TraceEvent::Profile(stmt, _) = event {
                    sink.lock().unwrap().push((
                        stmt.sql().into_owned(),
                        stmt.get_status(rusqlite::StatementStatus::VmStep),
                    ));
                }
            }),
        )
        .unwrap();
    }
    let rows = store
        .read()
        .unwrap()
        .v2_audit()
        .list_for_body_kind_crew("ws", "image_canary_checked", crew, Some(500))
        .unwrap();
    let measured = {
        let conn = store.connection();
        let mut conn = conn.lock().unwrap();
        conn.trace_v2(
            rusqlite::trace::TraceEventCodes::empty(),
            None::<fn(rusqlite::trace::TraceEvent<'_>)>,
        )
        .unwrap();
        steps
            .lock()
            .unwrap()
            .iter()
            .find(|(sql, _)| sql.contains("json_extract"))
            .cloned()
            .expect("crew lookup statement profiled")
    };
    let conn = store.connection();
    let conn = conn.lock().unwrap();
    let mut stmt = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {}", measured.0))
        .unwrap();
    let plan = stmt
        .query_map(
            rusqlite::params!["ws", "image_canary_checked", crew, 500_i64],
            |row| row.get::<_, String>(3),
        )
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
        .join(" | ");
    (
        rows.into_iter().map(|row| row.event_id).collect(),
        measured.1,
        plan,
    )
}

/// One crew's lookup reads that crew's own index range: its plan names the
/// body-kind/crew index and its VDBE work stays put as other crews' history in
/// the workspace grows, while newest-first results and isolation hold past 500
/// unrelated checks.
#[test]
fn crew_canary_lookup_work_does_not_grow_with_unrelated_history() {
    let store = Store::open_in_memory().unwrap();
    seed_crew_canaries(&store, "sparse", 0, 3);
    seed_crew_canaries(&store, "busy", 10, 510);

    let (missing, missing_small, plan) = crew_lookup_work(&store, "missing");
    assert!(missing.is_empty());
    assert!(
        plan.contains("idx_v2_audit_events_ws_body_kind_crew_ts"),
        "crew lookup must use the body-kind/crew index: {plan}"
    );
    assert!(
        !plan.contains("SCAN "),
        "crew lookup must not scan the workspace's audit history: {plan}"
    );
    let (sparse, sparse_small, _) = crew_lookup_work(&store, "sparse");
    assert_eq!(sparse, ["sparse-2", "sparse-1", "sparse-0"]);

    seed_crew_canaries(&store, "busier", 1_000, 1_020);

    let (missing, missing_large, _) = crew_lookup_work(&store, "missing");
    assert!(missing.is_empty());
    let (sparse, sparse_large, _) = crew_lookup_work(&store, "sparse");
    assert_eq!(sparse, ["sparse-2", "sparse-1", "sparse-0"]);
    assert_eq!(
        missing_small, missing_large,
        "missing-crew lookup work grew with unrelated history"
    );
    assert_eq!(
        sparse_small, sparse_large,
        "sparse-crew lookup work grew with unrelated history"
    );
}

/// A payload that is not JSON never reaches the crew index or its lookup.
#[test]
fn crew_canary_lookup_ignores_malformed_payloads() {
    let store = Store::open_in_memory().unwrap();
    store
        .write(|tx| {
            tx.v2_audit().insert(&V2AuditEventInsertParams {
                workspace_id: "ws".into(),
                event_id: "garbled".into(),
                source: "v2_envelope".into(),
                schema_version: 1,
                event_type: "activity.image_canary_checked".into(),
                ts: chrono::Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap(),
                run_id: "run-garbled".into(),
                agent_identity: "fixture".into(),
                parent_event_id: None,
                workspace_path: None,
                payload_json: "{not json".into(),
            })
        })
        .unwrap();
    seed_crew_canaries(&store, "target", 1, 2);

    let (rows, _, _) = crew_lookup_work(&store, "target");
    assert_eq!(rows, ["target-1", "target-0"]);
}
