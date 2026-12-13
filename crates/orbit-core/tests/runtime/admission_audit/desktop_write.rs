use orbit_core::app::task;
use orbit_types::desktop::*;
use orbit_types::task::{TASK_EVENTS_FILE_NAME, TaskDecision};
use serde_json::{Value, json};

use super::desktop_support::{create, session};
use super::task_support::test_runtime;

// Rewrite only receipt rows to model bytes persisted by an older process or
// notes edited independently of their typed authority. Read them back through
// the public runtime and store APIs below.
fn rewrite_receipt(
    runtime: &orbit_core::runtime::OrbitRuntime,
    id: &str,
    change: impl Fn(&mut Value),
) {
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    let registry = TaskRegistryStore::open(&task_registry_path(&runtime.global_root())).unwrap();
    let path = registry
        .find_task_binding(id)
        .unwrap()
        .unwrap()
        .canonical_path
        .join(TASK_EVENTS_FILE_NAME);
    let rows: String = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|line| {
            let mut row: Value = serde_json::from_str(line).unwrap();
            if row["type"] == "desktop_mutation" {
                change(&mut row);
            }
            format!("{row}\n")
        })
        .collect();
    std::fs::write(path, rows).unwrap();
}

fn desktop_redacts_before_receipt_and_preserves_retries() {
    let (_root, runtime) = test_runtime();
    let session = session(false);
    let snapshot = task::desktop_task_write(runtime.run(), create("create"), None, None, &session)
        .unwrap()
        .snapshot;
    let secret = "abc123def456ghi789SECRETTOKEN";
    let request = DesktopTaskRequest {
        request_id: "redacted".into(),
        operation: DesktopTaskOperation::Comment {
            id: snapshot.task.id.clone(),
            expected_revision: snapshot.revision,
            comment: format!("Authorization: Bearer {secret}"),
        },
    };
    let once =
        task::desktop_task_write(runtime.run(), request.clone(), None, None, &session).unwrap();
    let twice = task::desktop_task_write(runtime.run(), request, None, None, &session).unwrap();
    assert!(twice.replayed);
    assert_eq!(once.snapshot.revision, twice.snapshot.revision);
    assert!(
        !task::get_task_comments(runtime.stored(), &snapshot.task.id).unwrap()[0]
            .message
            .contains(secret)
    );
}

// Persist a pre-status-extension receipt directly: using today's serializer to
// make that receipt would not exercise compatibility with an old process.
fn desktop_legacy_edit_receipt_survives_status_contract_extension() {
    let (_root, runtime) = test_runtime();
    let agent = session(false);
    let snapshot =
        task::desktop_task_write(runtime.run(), create("legacy-create"), None, None, &agent)
            .unwrap()
            .snapshot;
    let old_payload = format!(
        r#"{{"request_id":"legacy-edit","operation":{{"kind":"edit","id":{},"expected_revision":{},"fields":{{"title":"Before upgrade","description":null,"acceptance_criteria":null,"priority":null,"crew":null}}}}}}"#,
        serde_json::to_string(&snapshot.task.id).unwrap(),
        serde_json::to_string(&snapshot.revision).unwrap()
    );
    let fields = DesktopTaskFields {
        title: Some("Before upgrade".into()),
        ..Default::default()
    };
    crate::admission_audit::store_support::tasks(&runtime)
        .apply_desktop_task_mutation(
            &snapshot.task.id,
            &orbit_store::contract::DesktopTaskMutationParams {
                write_provenance: None,
                actor: "codex".into(),
                request_id: "legacy-edit".into(),
                payload_digest: orbit_common::security::release::sha256_hex(old_payload.as_bytes()),
                expected_revision: snapshot.revision.clone(),
                fields: fields.clone(),
                crew_source: None,
                comment: None,
                status: None,
                append_history: Vec::new(),
            },
        )
        .unwrap();
    rewrite_receipt(&runtime, &snapshot.task.id, |row| {
        row.as_object_mut().unwrap().remove("decision");
    });
    let committed = task::desktop_task_snapshot(runtime.run(), &snapshot.task.id, &agent).unwrap();
    let result = task::desktop_task_write(
        runtime.run(),
        DesktopTaskRequest {
            request_id: "legacy-edit".into(),
            operation: DesktopTaskOperation::Edit {
                id: snapshot.task.id,
                expected_revision: snapshot.revision,
                fields,
            },
        },
        None,
        None,
        &agent,
    )
    .unwrap();
    assert!(
        result.replayed,
        "the persisted old payload remains the same request"
    );
    assert_eq!(result.snapshot.revision, committed.revision);
    assert_eq!(result.snapshot.task.title, "Before upgrade");
}

// A note rewrite must not invalidate a typed replay, and note text must never
// override a conflicting typed payload, identity or decision kind.
fn desktop_typed_receipts_control_runtime_and_store_replay() {
    let (_root, runtime) = test_runtime();
    let agent = session(false);
    let snapshot =
        task::desktop_task_write(runtime.run(), create("typed-create"), None, None, &agent)
            .unwrap()
            .snapshot;
    let request = DesktopTaskRequest {
        request_id: "typed-edit".into(),
        operation: DesktopTaskOperation::Edit {
            id: snapshot.task.id.clone(),
            expected_revision: snapshot.revision.clone(),
            fields: DesktopTaskFields {
                title: Some("Applied once".into()),
                ..Default::default()
            },
        },
    };
    let params = orbit_store::contract::DesktopTaskMutationParams {
        write_provenance: None,
        actor: "codex".into(),
        request_id: request.request_id.clone(),
        payload_digest: orbit_common::security::release::sha256_hex(
            serde_json::to_vec(&request).unwrap(),
        ),
        expected_revision: snapshot.revision,
        fields: match &request.operation {
            DesktopTaskOperation::Edit { fields, .. } => fields.clone(),
            _ => unreachable!(),
        },
        crew_source: None,
        comment: None,
        status: None,
        append_history: Vec::new(),
    };
    task::desktop_task_write(runtime.run(), request.clone(), None, None, &agent).unwrap();
    let history = task::get_task_history(runtime.stored(), &snapshot.task.id).unwrap();
    let entry = history
        .iter()
        .find(|h| h.event == "desktop_mutation")
        .unwrap();
    let Some(TaskDecision::DesktopMutation(receipt)) = &entry.decision else {
        panic!("store must persist a typed receipt")
    };
    assert_eq!(receipt.request_id, params.request_id);
    assert_eq!(receipt.payload_digest, params.payload_digest);
    assert_eq!(
        entry.note.as_deref(),
        Some(
            format!(
                "desktop_request={} digest={}",
                params.request_id, params.payload_digest
            )
            .as_str()
        )
    );
    let original_decision = serde_json::to_value(entry.decision.as_ref().unwrap()).unwrap();
    let original_note = entry.note.clone().unwrap();
    let store = super::store_support::tasks(&runtime);
    for shape in [
        "typed",
        "wrong-digest",
        "foreign-decision",
        "foreign-request",
        "legacy",
        "legacy-malformed",
    ] {
        rewrite_receipt(&runtime, &snapshot.task.id, |row| {
            row["decision"] = original_decision.clone();
            row["note"] = json!(original_note);
            match shape {
                "typed" => row["note"] = json!("A person rewrote this diagnostic note."),
                "wrong-digest" => row["decision"]["payload_digest"] = json!("b".repeat(64)),
                "foreign-decision" => {
                    row["decision"] =
                        json!({"kind":"drain_approval_held", "classification":"fixture"})
                }
                "foreign-request" => row["decision"]["request_id"] = json!("another-request"),
                "legacy" | "legacy-malformed" => {
                    row.as_object_mut().unwrap().remove("decision");
                    if shape == "legacy-malformed" {
                        row["note"] = json!("desktop_request=typed-edit missing-digest");
                    }
                }
                _ => unreachable!(),
            }
        });
        let before = task::desktop_task_snapshot(runtime.run(), &snapshot.task.id, &agent).unwrap();
        let core_result =
            task::desktop_task_write(runtime.run(), request.clone(), None, None, &agent);
        let store_result = store.apply_desktop_task_mutation(&snapshot.task.id, &params);
        match shape {
            "typed" | "legacy" => {
                assert!(core_result.unwrap().replayed, "{shape}");
                assert_eq!(
                    store_result.unwrap(),
                    orbit_store::contract::AtomicTaskMutationOutcome::AlreadyApplied,
                    "{shape}"
                );
            }
            "foreign-request" => {
                assert!(
                    matches!(
                        core_result,
                        Err(orbit_common::OrbitError::TaskRevisionConflict { .. })
                    ),
                    "{core_result:?}"
                );
                assert_eq!(
                    store_result.unwrap(),
                    orbit_store::contract::AtomicTaskMutationOutcome::Stale
                );
            }
            _ => {
                let reason = if shape == "foreign-decision" {
                    "mismatched decision"
                } else {
                    "request identity reused with a different payload"
                };
                assert!(
                    core_result.unwrap_err().to_string().contains(reason),
                    "{shape}"
                );
                assert!(
                    store_result.unwrap_err().to_string().contains(reason),
                    "{shape}"
                );
            }
        }
        assert_eq!(
            task::desktop_task_snapshot(runtime.run(), &snapshot.task.id, &agent)
                .unwrap()
                .revision,
            before.revision,
            "{shape} must not mutate"
        );
    }
}

// A resident record is refused rather than redacted: its verbatim quote is the
// record itself, so a secret inside it must stop the guarded write before any
// comment or receipt persists.
fn desktop_refuses_resident_records_that_need_redaction() {
    let (_root, runtime) = test_runtime();
    let session = session(false);
    let snapshot = task::desktop_task_write(
        runtime.run(),
        create("resident-redaction-create"),
        None,
        None,
        &session,
    )
    .unwrap()
    .snapshot;
    let id = snapshot.task.id.clone();
    let comments_before = task::get_task_comments(runtime.stored(), &id)
        .unwrap()
        .len();
    let secret = "abc123def456ghi789SECRETTOKEN";
    // The bearer shape is one redact_all recognizes, as in the plain-comment case above.
    let quote = format!("Authorization: Bearer {secret}");
    let record = json!({"kind": "resident.answer", "quote": quote}).to_string();
    let error = match task::desktop_task_write(
        runtime.run(),
        DesktopTaskRequest {
            request_id: "resident-redaction".into(),
            operation: DesktopTaskOperation::Comment {
                id: id.clone(),
                expected_revision: snapshot.revision.clone(),
                comment: record,
            },
        },
        None,
        None,
        &session,
    ) {
        Ok(_) => panic!("a resident record needing redaction must be refused"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("sensitive text"),
        "refused by the redaction check, not by a later rewrite: {error}"
    );
    assert_eq!(
        task::get_task_comments(runtime.stored(), &id)
            .unwrap()
            .len(),
        comments_before
    );
    assert_eq!(
        task::desktop_task_snapshot(runtime.run(), &id, &session)
            .unwrap()
            .revision,
        snapshot.revision,
        "a refused resident record must not mutate"
    );
}

fn desktop_replays_pre_upgrade_redacted_resident_comment() {
    let (_root, runtime) = test_runtime();
    let agent = session(false);
    let snapshot = task::desktop_task_write(
        runtime.run(),
        create("legacy-resident-create"),
        None,
        None,
        &agent,
    )
    .unwrap()
    .snapshot;
    let id = snapshot.task.id.clone();
    let secret = "abc123def456ghi789SECRETTOKEN";
    let comment =
        json!({"kind": "resident.answer", "quote": format!("Authorization: Bearer {secret}")})
            .to_string();
    let request = DesktopTaskRequest {
        request_id: "legacy-resident".into(),
        operation: DesktopTaskOperation::Comment {
            id: id.clone(),
            expected_revision: snapshot.revision.clone(),
            comment: comment.clone(),
        },
    };
    let safe_comment = orbit_common::security::redaction::redact_all(&comment);
    assert_ne!(safe_comment, comment);
    let mut old_request = request.clone();
    if let DesktopTaskOperation::Comment { comment, .. } = &mut old_request.operation {
        *comment = safe_comment.clone();
    }
    super::store_support::tasks(&runtime)
        .apply_desktop_task_mutation(
            &id,
            &orbit_store::contract::DesktopTaskMutationParams {
                write_provenance: None,
                actor: "codex".into(),
                request_id: request.request_id.clone(),
                payload_digest: orbit_common::security::release::sha256_hex(
                    serde_json::to_vec(&old_request).unwrap(),
                ),
                expected_revision: snapshot.revision.clone(),
                fields: DesktopTaskFields::default(),
                crew_source: None,
                comment: Some(safe_comment.clone()),
                status: None,
                append_history: Vec::new(),
            },
        )
        .unwrap();
    let comments = task::get_task_comments(runtime.stored(), &id).unwrap();
    let history = task::get_task_history(runtime.stored(), &id).unwrap();
    let committed = task::desktop_task_snapshot(runtime.run(), &id, &agent).unwrap();
    let replay =
        task::desktop_task_write(runtime.run(), request.clone(), None, None, &agent).unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.snapshot.revision, committed.revision);
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].message, safe_comment);
    assert!(!format!("{replay:?} {history:?}").contains(secret));

    let mut conflict = request.clone();
    if let DesktopTaskOperation::Comment { comment, .. } = &mut conflict.operation {
        *comment = json!({"kind": "resident.answer", "quote": format!("different Authorization: Bearer {secret}")}).to_string();
    }
    assert!(
        task::desktop_task_write(runtime.run(), conflict, None, None, &agent)
            .unwrap_err()
            .to_string()
            .contains("different payload")
    );
    let mut fresh = request;
    fresh.request_id = "fresh-resident".into();
    assert!(
        task::desktop_task_write(runtime.run(), fresh, None, None, &agent)
            .unwrap_err()
            .to_string()
            .contains("sensitive text")
    );
    assert_eq!(
        task::get_task_comments(runtime.stored(), &id)
            .unwrap()
            .len(),
        comments.len()
    );
    assert_eq!(
        task::get_task_history(runtime.stored(), &id).unwrap().len(),
        history.len()
    );
    assert_eq!(
        task::desktop_task_snapshot(runtime.run(), &id, &agent)
            .unwrap()
            .revision,
        committed.revision
    );
}

// A session's guarded task write owes a `task.mutation` row naming the task it
// wrote. An applied write records success; a lost revision race or a
// pre-mutation refusal answers normally but records an unapplied outcome.
fn desktop_tool_write_audit_records_target_task() {
    use orbit_engine::HostEnvironment;
    use orbit_tools::ToolContext;
    use orbit_types::task::TaskWriteSurface;
    use orbit_types::telemetry::AuditEventStatus;
    use orbit_types::tool::{McpCapability, ToolSessionContext};

    let (_root, runtime) = test_runtime();
    let workspace = runtime.paths().repo_root.display().to_string();
    let call = |name: &str, input: Value| {
        orbit_core::test_support::EngineHost::new(runtime.run()).run_tool_with_context(
            name,
            input,
            ToolContext {
                session_context: ToolSessionContext {
                    effective_capabilities: [McpCapability::Operator].into(),
                    write_surface: Some(TaskWriteSurface::Mcp),
                    ..ToolSessionContext::default()
                },
                ..ToolContext::default()
            },
        )
    };
    let created = call(
        "orbit.task.add",
        json!({"workspace": workspace, "model": "codex", "request_id": "audit-create",
            "title": "Audit target", "description": "bounded",
            "acceptance_criteria": ["verified behavior"]}),
    )
    .unwrap();
    let id = created["snapshot"]["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let applied = call(
        "orbit.task.update",
        json!({"workspace": workspace, "model": "codex", "request_id": "audit-applied",
            "id": id, "expected_revision": created["snapshot"]["revision"],
            "comment": "applied guarded comment"}),
    )
    .unwrap();
    assert_eq!(applied["snapshot"]["task"]["id"], id, "{applied}");
    assert_ne!(
        applied["snapshot"]["revision"], created["snapshot"]["revision"],
        "{applied}"
    );
    let stale = call(
        "orbit.task.update",
        json!({"workspace": workspace, "model": "codex", "request_id": "audit-stale",
            "id": id, "expected_revision": "stale-revision", "comment": "lost the race"}),
    )
    .unwrap();
    assert_eq!(stale["conflict"]["code"], "revision_conflict", "{stale}");
    let refused = call(
        "orbit.task.update",
        json!({"workspace": workspace, "model": "codex", "request_id": "audit-refused",
            "id": id, "expected_revision": applied["snapshot"]["revision"], "comment": ""}),
    )
    .unwrap();
    assert_eq!(refused["mutation_applied"], false, "{refused}");
    let missing_id = "ZZZZ-99999";
    let task_mutation_rows = || {
        orbit_core::app::audit::list_audit_events(
            runtime.stored(),
            None,
            Some("task.mutation".to_string()),
            None,
            None,
            20,
        )
        .unwrap()
    };
    // Rows are told apart by the order the writes ran in, never by their
    // message text: everything past this mark belongs to the missing request.
    let rows_before_missing = task_mutation_rows()
        .iter()
        .map(|row| row.id)
        .max()
        .expect("earlier guarded writes were audited");
    let missing = call(
        "orbit.task.update",
        json!({"workspace": workspace, "model": "codex", "request_id": "audit-missing",
            "id": missing_id, "expected_revision": "missing-task-revision",
            "comment": "comment on missing task"}),
    )
    .unwrap_err();
    assert!(
        matches!(
            &missing,
            orbit_common::OrbitError::NotFound {
                kind: orbit_common::NotFoundKind::Task,
                id,
                ..
            } if id == missing_id
        ),
        "{missing:?}"
    );

    let rows = task_mutation_rows();
    let desktop: Vec<_> = rows
        .iter()
        .filter(|row| row.subcommand.as_deref() == Some("desktop_write"))
        .collect();
    assert_eq!(desktop.len(), 5, "{rows:?}");
    let (after_missing, earlier): (Vec<_>, Vec<_>) = desktop
        .iter()
        .copied()
        .partition(|row| row.id > rows_before_missing);
    assert_eq!(
        after_missing.len(),
        1,
        "exactly one row is written by the missing-target request: {rows:?}"
    );
    let missing_row = after_missing[0];
    assert_eq!(
        missing_row.target_id.as_deref(),
        Some(missing_id),
        "{missing_row:?}"
    );
    assert_eq!(
        missing_row.status,
        AuditEventStatus::Failure,
        "{missing_row:?}"
    );
    assert_ne!(missing_row.exit_code, 0, "{missing_row:?}");
    assert_eq!(earlier.len(), 4, "{rows:?}");
    for row in earlier {
        assert_eq!(row.target_id.as_deref(), Some(id.as_str()), "{row:?}");
    }
    let statuses: Vec<_> = desktop.iter().map(|row| row.status).collect();
    assert_eq!(
        statuses
            .iter()
            .filter(|s| **s == AuditEventStatus::Success)
            .count(),
        2,
        "{rows:?}"
    );
    for row in desktop
        .iter()
        .filter(|row| row.status != AuditEventStatus::Success)
    {
        assert_ne!(row.exit_code, 0, "{row:?}");
        assert!(row.error_message.is_some(), "{row:?}");
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    desktop_redacts_before_receipt_and_preserves_retries_scenarios,
    desktop_redacts_before_receipt_and_preserves_retries,
    desktop_legacy_edit_receipt_survives_status_contract_extension,
    desktop_typed_receipts_control_runtime_and_store_replay,
    desktop_refuses_resident_records_that_need_redaction,
    desktop_replays_pre_upgrade_redacted_resident_comment,
    desktop_tool_write_audit_records_target_task
);
