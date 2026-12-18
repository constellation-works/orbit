//! Resident checkpoint, comment, and redaction refusal scenarios.

use chrono::{Duration, Utc};
use orbit_core::app::resident;
use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_types::workflow::ResidentLiveCycle;
use serde_json::{Value, json};

use super::support::{call, mandate, orchestrator, runtime_at, show};

pub(super) fn resident_stale_comment_is_refused_without_writes() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, _) = mandate(&runtime, "2030-01-01T00:00:00Z");
    let mut record = json!({"kind": "resident.checkpoint", "schema": 1, "mandate": id,
        "cycle": "rcy-dead", "run_id": "jrun-dead", "crew": "sol", "recovery_of": null,
        "wake": {"reasons": ["heartbeat"], "digest": format!("sha256:{}", "0".repeat(64))},
        "authority": {"rights": [], "observe_only": true, "narrowed_by": null},
        "actions": [], "decisions": [], "requests": [], "notes": "",
        "next_wake": {"reason": "heartbeat", "not_before": "2030-01-01T00:00:00Z"},
        "continuity": "off", "outcome": "idle", "probe": false});
    // The old public comment boundary accepted this dead cycle verbatim.
    // Compare all durable task state, not just the checkpoint read model.
    let snapshot = || {
        (
            task::get_task(runtime.stored(), &id).unwrap(),
            task::get_task_comments(runtime.stored(), &id).unwrap(),
            task::get_task_history(runtime.stored(), &id).unwrap(),
        )
    };
    let refuse = |tool: &str, payload: Value, reason: &str| {
        let before = snapshot();
        let error = call(&runtime, tool, payload, &orchestrator()).expect_err(reason);
        assert!(error.contains(reason), "{error}");
        assert_eq!(snapshot(), before, "refusal must write nothing");
    };
    refuse(
        "orbit.task.update",
        json!({"id": id, "comment": record.to_string(), "model": "codex"}),
        "resident_cycle_stale",
    );
    refuse(
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        "resident_cycle_stale",
    );
    assert_eq!(show(&runtime, &id)["latest_checkpoint"], Value::Null);

    let dead = ResidentLiveCycle {
        cycle: "rcy-dead".into(),
        run_id: "jrun-dead".into(),
        expires_at: Utc::now() + Duration::hours(1),
    };
    resident::set_resident_live_cycle(&runtime, &id, None, Some(&dead)).unwrap();
    let live = ResidentLiveCycle {
        cycle: "rcy-live".into(),
        run_id: "jrun-live".into(),
        ..dead
    };
    resident::set_resident_live_cycle(&runtime, &id, Some("rcy-dead"), Some(&live)).unwrap();
    refuse(
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        "resident_cycle_stale",
    );
    let before = snapshot();
    assert!(resident::set_resident_live_cycle(&runtime, &id, Some("rcy-dead"), None).is_err());
    assert_eq!(
        snapshot(),
        before,
        "a stale finalizer cannot clear the live cycle"
    );
    record["cycle"] = json!("rcy-live");
    // Correct cycle, wrong run must also fail without writes.
    refuse(
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        "resident_cycle_stale",
    );
    record["run_id"] = json!("jrun-live");
    let mut malformed = record.clone();
    malformed["schema"] = json!(2);
    refuse(
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": malformed, "model": "codex"}),
        "resident_record_invalid",
    );
    refuse(
        "orbit.task.update",
        json!({"id": id, "comment": malformed.to_string(), "model": "codex"}),
        "resident_record_invalid",
    );
    malformed = record.clone();
    malformed["authority"]["workspaces"] = json!(["other"]);
    refuse(
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": malformed, "model": "codex"}),
        "resident_record_invalid",
    );

    let request = json!({
        "kind": "resident.request", "schema": 1, "mandate": id,
        "cycle": "rcy-live", "id": "q1", "decision_request": "DR-example", "task": id,
        "class": "architecture", "question": "Which schema?",
        "recommended": "a", "blocking": false, "blocks": []
    });
    call(
        &runtime,
        "orbit.task.update",
        json!({"id": id, "comment": request.to_string(), "model": "codex"}),
        &orchestrator(),
    )
    .unwrap();
    let mut malformed_request = request.clone();
    malformed_request["class"] = json!("unknown");
    refuse(
        "orbit.task.update",
        json!({"id": id, "comment": malformed_request.to_string(), "model": "codex"}),
        "resident_record_invalid",
    );
    malformed_request = request.clone();
    malformed_request["cycle"] = json!("rcy-dead");
    refuse(
        "orbit.task.update",
        json!({"id": id, "comment": malformed_request.to_string(), "model": "codex"}),
        "resident_cycle_stale",
    );

    let answer = json!({
        "kind": "resident.answer", "schema": 1, "mandate": id,
        "request_id": "q1", "reverses": null,
        "quote": "  Keep the schema.\nWait until Monday.  ",
        "source": {
            "human": "daniel", "via": "manager-session",
            "session": "session-1", "said_at": "2026-11-02T09:58:00Z"
        },
        "relayed_by": {"crew": "sol", "model": "gpt-6.1-sol"}
    });
    let mut malformed_answer = answer.clone();
    malformed_answer["rights"] = json!(["merge"]);
    refuse(
        "orbit.task.update",
        json!({"id": id, "comment": malformed_answer.to_string(), "model": "codex"}),
        "resident_record_invalid",
    );
    malformed_answer = answer.clone();
    malformed_answer["relayed_by"] = Value::Null;
    refuse(
        "orbit.task.update",
        json!({"id": id, "comment": malformed_answer.to_string(), "model": "codex"}),
        "requires `relayed_by`",
    );
    call(
        &runtime,
        "orbit.task.update",
        json!({"id": id, "comment": answer.to_string(), "model": "codex"}),
        &orchestrator(),
    )
    .unwrap();
    let comments = task::get_task_comments(runtime.stored(), &id).unwrap();
    let stored_answer: Value = serde_json::from_str(&comments.last().unwrap().message).unwrap();
    assert_eq!(
        stored_answer, answer,
        "relay quote and provenance stay verbatim"
    );

    record["notes"] = json!("Recheck the schema next cycle");
    record["actions"] = json!([{
        "key": format!("resident:{id}:rcy-live:1"),
        "kind": "dispatch",
        "subject": id,
        "result": "ok",
        "ref": "jrun-leaf"
    }]);
    record["decisions"] = json!([{
        "id": "d1",
        "summary": "Wait for the schema",
        "class": "reversible",
        "reversible": true,
        "p_wrong": "low",
        "rework_units": 1,
        "precedent": null
    }]);
    record["requests"] =
        json!([{"id": "q1", "decision_request": "DR-example", "task": id, "blocking": false}]);
    let written = call(
        &runtime,
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(written["checkpoint"], record);
    assert_eq!(show(&runtime, &id)["latest_checkpoint"], record);
    assert_eq!(
        show(&runtime, &id)["authority"]["revision"],
        0,
        "checkpoint authority is only a report"
    );
    refuse(
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        "resident_checkpoint_exists",
    );
    refuse(
        "orbit.task.update",
        json!({"id": id, "comment": record.to_string(), "model": "codex"}),
        "resident_checkpoint_exists",
    );
    resident::set_resident_live_cycle(&runtime, &id, Some("rcy-live"), None).unwrap();
    refuse(
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        "resident_cycle_stale",
    );
    assert_eq!(show(&runtime, &id)["latest_checkpoint"], record);
}

pub(super) fn resident_sensitive_checkpoint_is_refused_without_writes() {
    let _env = orbit_common::test_env::scoped([(
        "RESIDENT_FIXTURE_API_TOKEN",
        Some("resident-fixture-sensitive-value"),
    )]);
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, _) = mandate(&runtime, "2030-01-01T00:00:00Z");
    let live = ResidentLiveCycle {
        cycle: "rcy-live".into(),
        run_id: "jrun-live".into(),
        expires_at: Utc::now() + Duration::hours(1),
    };
    resident::set_resident_live_cycle(&runtime, &id, None, Some(&live)).unwrap();
    let mut record = json!({"kind": "resident.checkpoint", "schema": 1, "mandate": id,
        "cycle": live.cycle, "run_id": live.run_id, "crew": "sol", "recovery_of": null,
        "wake": {"reasons": ["heartbeat"], "digest": format!("sha256:{}", "0".repeat(64))},
        "authority": {"rights": [], "observe_only": true, "narrowed_by": null},
        "actions": [], "decisions": [], "requests": [], "notes": "",
        "next_wake": {"reason": "heartbeat", "not_before": "2030-01-01T00:00:00Z"},
        "continuity": "off", "outcome": "idle", "probe": false});
    let snapshot = || {
        (
            task::get_task(runtime.stored(), &id).unwrap(),
            task::get_task_comments(runtime.stored(), &id).unwrap(),
            task::get_task_history(runtime.stored(), &id).unwrap(),
        )
    };
    let home = std::env::var("HOME").unwrap();
    for notes in [
        format!("Read {home}/private/checkpoint"),
        home,
        format!("credential glpat-{}", "c".repeat(20)),
        "resident-fixture-sensitive-value".into(),
    ] {
        record["notes"] = json!(notes);
        for surface in ["checkpoint", "comment", "core-comment", "core-checkpoint"] {
            let before = snapshot();
            let result = match surface {
                "checkpoint" => call(
                    &runtime,
                    "orbit.resident.checkpoint",
                    json!({"task_id": id, "record": record, "model": "codex"}),
                    &orchestrator(),
                )
                .map(|_| ()),
                "comment" => call(
                    &runtime,
                    "orbit.task.update",
                    json!({"id": id, "comment": record.to_string(), "model": "codex"}),
                    &orchestrator(),
                )
                .map(|_| ()),
                "core-comment" => task::update_task_with_identity(
                    &runtime,
                    &id,
                    TaskUpdateParams {
                        comment: Some(record.to_string()),
                        ..Default::default()
                    },
                    None,
                    Some("codex".into()),
                )
                .map(|_| ())
                .map_err(|error| error.to_string()),
                "core-checkpoint" => resident::append_resident_checkpoint(
                    &runtime,
                    &id,
                    record.clone(),
                    None,
                    Some("codex".into()),
                )
                .map(|_| ())
                .map_err(|error| error.to_string()),
                _ => unreachable!(),
            };
            let error = result.expect_err("sensitive resident record must be refused");
            assert!(
                error.contains(
                    "resident records must be supplied without sensitive text requiring redaction"
                ),
                "{surface}: {error}"
            );
            assert_eq!(snapshot(), before, "{surface}: refusal must write nothing");
        }
    }
    record["notes"] = json!("  Recheck the schema.\nWait until Monday.  ");
    let written = call(
        &runtime,
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(written["checkpoint"], record);
    let comments = task::get_task_comments(runtime.stored(), &id).unwrap();
    let stored: Value = serde_json::from_str(&comments.last().unwrap().message).unwrap();
    assert_eq!(stored, record, "safe checkpoint text stays verbatim");
}

/// Codex exports its native conversation identifier as `CODEX_SESSION_ID`, and
/// a resumed cycle copies that same value into `conversation_ref`. Session
/// metadata is not a credential, so the checkpoint is admitted, not refused.
pub(super) fn resident_checkpoint_admits_conversation_ref_exported_as_codex_session_id() {
    let conversation = "codex-conversation-7f3a9c21d4e8";
    let _env = orbit_common::test_env::scoped([("CODEX_SESSION_ID", Some(conversation))]);
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, _) = mandate(&runtime, "2030-01-01T00:00:00Z");
    let live = ResidentLiveCycle {
        cycle: "rcy-live".into(),
        run_id: "jrun-live".into(),
        expires_at: Utc::now() + Duration::hours(1),
    };
    resident::set_resident_live_cycle(&runtime, &id, None, Some(&live)).unwrap();
    let record = json!({"kind": "resident.checkpoint", "schema": 1, "mandate": id,
        "cycle": live.cycle, "run_id": live.run_id, "crew": "sol", "recovery_of": null,
        "wake": {"reasons": ["heartbeat"], "digest": format!("sha256:{}", "0".repeat(64))},
        "authority": {"rights": [], "observe_only": true, "narrowed_by": null},
        "actions": [], "decisions": [], "requests": [], "notes": "",
        "next_wake": {"reason": "heartbeat", "not_before": "2030-01-01T00:00:00Z"},
        "continuity": "resumed", "outcome": "idle", "probe": false,
        "conversation_ref": conversation});
    let written = call(
        &runtime,
        "orbit.resident.checkpoint",
        json!({"task_id": id, "record": record, "model": "codex"}),
        &orchestrator(),
    )
    .unwrap();
    // Core settles `continuity` on admission (no saved conversation here), so
    // assert the reference the checkpoint must carry rather than the whole record.
    assert_eq!(written["checkpoint"]["conversation_ref"], conversation);
}
