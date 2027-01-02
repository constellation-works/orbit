//! Adversarial public admission checks for the supported completion retry history.

use orbit_engine::RunLifecycle;
use orbit_types::workflow::JobRun;

use super::inline_publication::{refused_without_effects, rework, supported_incident};
use super::published_owner::save_run;
use super::*;

pub(super) fn audit_started(f: &Fixture, run: &JobRun, step: &str) {
    use orbit_types::workflow::activity_job::{V2AuditEnvelope, V2AuditEvent, V2AuditEventKind};
    let kind = V2AuditEventKind::StepStarted {
        step_id: step.into(),
    };
    let event = V2AuditEvent {
        envelope: V2AuditEnvelope {
            schema_version: 1,
            event_type: kind.event_type().into(),
            event_id: format!("{}-{step}-started", run.run_id),
            ts: run.created_at,
            run_id: run.run_id.clone(),
            agent_identity: "system".into(),
            parent_event_id: None,
            workspace_path: None,
        },
        kind,
    };
    f.runtime
        .stored()
        .insert_v2_audit_event(&orbit_core::test_support::V2AuditEventInsertParams {
            workspace_id: f.runtime.base().workspace_id().unwrap(),
            event_id: event.envelope.event_id.clone(),
            source: "v2_envelope".into(),
            schema_version: 1,
            event_type: event.envelope.event_type.clone(),
            ts: event.envelope.ts,
            run_id: run.run_id.clone(),
            agent_identity: "system".into(),
            parent_event_id: None,
            workspace_path: None,
            payload_json: serde_json::to_string(&event).unwrap(),
        })
        .unwrap();
}

fn supported_retry_refuses_unbound_grants_receipts_and_checkpoints() {
    let (f, retry, held) = supported_incident();
    let stale = rework(&f);
    for member in [&retry, &held] {
        for key in [
            "task_id",
            "source_run_id",
            "pr_number",
            "head_sha",
            "drain_run_id",
            "blocker",
        ] {
            let mut changed = member.clone();
            changed.input.as_mut().unwrap()["out_of_run_auto_fix"][key] = json!("foreign");
            save_run(&f, &changed);
            refused_without_effects(&f, f.request("inspect"), key);
            refused_without_effects(&f, stale.clone(), key);
            save_run(&f, member);
        }
        for case in [
            "missing grant",
            "null grant",
            "incomplete parent",
            "cyclic parent",
            "ambiguous ordering",
        ] {
            let mut changed = member.clone();
            match case {
                "missing grant" => {
                    changed
                        .input
                        .as_mut()
                        .unwrap()
                        .as_object_mut()
                        .unwrap()
                        .remove("out_of_run_auto_fix");
                }
                "null grant" => {
                    changed.input.as_mut().unwrap()["out_of_run_auto_fix"] = Value::Null
                }
                "incomplete parent" => changed.retry_source_run_id = Some("missing".into()),
                "cyclic parent" => changed.retry_source_run_id = Some(held.run_id.clone()),
                "ambiguous ordering" => changed.created_at = f.source.created_at,
                _ => unreachable!(),
            }
            save_run(&f, &changed);
            refused_without_effects(&f, f.request("inspect"), case);
            save_run(&f, member);
        }
        let original = orbit_core::app::run::read_run_state(f.runtime.stored(), &member.run_id)
            .unwrap()
            .unwrap();
        for case in [
            "unrelated deadline",
            "old unrenewed deadline",
            "changed push",
            "extra source output",
            "final recovery",
            "rebase recovery",
        ] {
            let mut changed = original.clone();
            match case {
                "unrelated deadline" => {
                    changed.completion_deadlines.insert("18".into(), u64::MAX);
                }
                "old unrenewed deadline" => {
                    changed.completion_deadlines.insert("17".into(), 1);
                }
                "changed push" => changed.pipeline["push"]["local_sha"] = json!(f.base),
                // Outputs without a corresponding step-state entry must also refuse.
                "extra source output" => {
                    changed.step_outputs.insert(99, json!({"head":f.base}));
                }
                "final recovery" => changed.final_recovery = Some(serde_json::from_value(json!({"key":{"run_id":member.run_id,"attempt":1}, "task_id":f.task,"failed_step_id":"complete_pr","admitted_at":Utc::now()})).unwrap()),
                "rebase recovery" => {
                    changed
                        .rebase_recovery_checkpoints
                        .insert("complete_pr".into(), json!({"head":f.base}));
                }
                _ => unreachable!(),
            }
            assert_ne!(changed, original, "{case} must change the host proof");
            orbit_core::app::run::write_run_state(f.runtime.stored(), &member.run_id, &changed)
                .unwrap();
            refused_without_effects(&f, f.request("inspect"), case);
            orbit_core::app::run::write_run_state(f.runtime.stored(), &member.run_id, &original)
                .unwrap();
        }
        for key in [
            "handoff_run_id",
            "task_id",
            "task_spec_digest",
            "pr_number",
            "pr_url",
            "failed_step_id",
            "candidate_preserved",
        ] {
            let mut changed = original.clone();
            changed.failure_activity_checkpoint.as_mut().unwrap().output[key] = json!("foreign");
            orbit_core::app::run::write_run_state(f.runtime.stored(), &member.run_id, &changed)
                .unwrap();
            refused_without_effects(&f, f.request("inspect"), key);
            orbit_core::app::run::write_run_state(f.runtime.stored(), &member.run_id, &original)
                .unwrap();
        }
        // A changed host record must invalidate the previously inspected binding
        // even when it still proves that this retry had no source effects.
        let stored_member =
            orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &member.run_id)
                .unwrap();
        let mut changed = stored_member.clone();
        changed.duration_ms = Some(
            stored_member
                .duration_ms
                .map_or(1, |duration| duration.wrapping_add(1)),
        );
        assert_ne!(
            changed, stored_member,
            "host proof mutation must change the record"
        );
        save_run(&f, &changed);
        let error = refused_without_effects(&f, stale.clone(), "stale inspected lineage");
        assert!(error.contains("binding"), "{error}");
        save_run(&f, &stored_member);
    }
    f.inspect();
    let checkout = PathBuf::from(
        f.state.pipeline["worktree"]["workspace_path"]
            .as_str()
            .unwrap(),
    );
    let dirty = checkout.join("unfinished-repair.txt");
    std::fs::write(&dirty, "unfinished repair").unwrap();
    refused_without_effects(&f, f.request("inspect"), "dirty shared candidate");
    std::fs::remove_file(dirty).unwrap();
    git(
        &checkout,
        &[
            "commit",
            "--allow-empty",
            "-qm",
            "divergent unpublished head",
        ],
    );
    refused_without_effects(&f, f.request("inspect"), "divergent shared candidate");
}

fn supported_retry_refuses_source_audits_and_mutation_history() {
    for case in [
        "source audit",
        "pr_auto_fix_admitted",
        "pr_auto_fix_pushed",
        "pr_completion_mutation_started",
    ] {
        let (f, retry, _) = supported_incident();
        let request = rework(&f);
        if case == "source audit" {
            audit_started(&f, &retry, "implement");
        } else {
            orbit_core::test_support::EngineHost::new(&f.runtime)
                .apply_task_automation_update(
                    &f.task,
                    TaskAutomationUpdate {
                        append_history: vec![orbit_types::task::TaskHistoryEntry {
                            actor: None,
                            at: retry.created_at,
                            by: "system".into(),
                            event: case.into(),
                            // Even an incomplete reservation cannot prove no agent effects.
                            note: Some("{}".into()),
                            from_status: None,
                            to_status: None,
                            operation_id: None,
                            decision: None,
                            surface: None,
                            caller: None,
                        }],
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        refused_without_effects(&f, f.request("inspect"), case);
        refused_without_effects(&f, request, case);
    }
}

fn supported_retry_requires_unique_complete_host_grant_history() {
    let (f, _, held) = supported_incident();
    let events = f
        .runtime
        .base()
        .global_root()
        .join("tasks/workspaces")
        .join(f.runtime.base().workspace_id().unwrap())
        .join(&f.task)
        .join(orbit_types::task::TASK_EVENTS_FILE_NAME);
    let original = std::fs::read_to_string(&events).unwrap();
    let rows = original
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let index = rows
        .iter()
        .position(|row| row["type"] == "pr_auto_fix_out_of_run")
        .unwrap();
    let mut legacy = rows.clone();
    let decision = legacy[index].as_object_mut().unwrap().remove("decision");
    assert_eq!(decision.unwrap()["kind"], "pr_auto_fix_out_of_run_start");
    let write = |rows: &[Value]| {
        let raw = rows
            .iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>();
        std::fs::write(&events, raw).unwrap();
    };
    // A grant recorded with its decision, and one recorded before the decision
    // existed as its note alone, authenticate and refuse alike.
    for (shape, rows) in [("typed", &rows), ("legacy", &legacy)] {
        write(rows);
        f.inspect();
        for (case, reason) in [
            ("missing grant", "missing or ambiguous"),
            ("duplicate grant", "missing or ambiguous"),
            ("malformed grant", "history unreadable"),
            ("incomplete grant", "history unreadable"),
            ("foreign author", "ownership disagrees"),
            ("foreign drain", "ownership disagrees"),
            ("foreign source", "ownership disagrees"),
            ("foreign head", "ownership disagrees"),
            ("foreign blocker", "ownership disagrees"),
            ("foreign hold", "ownership disagrees"),
            ("foreign origin", "missing or ambiguous"),
        ] {
            // Corrupt only this fixture's host store to verify each authentication
            // term independently. Production admission never rewrites history.
            let mut changed = rows.clone();
            let row = &mut changed[index];
            // Edits the record the reader decodes: the decision, else the note.
            let edit = |row: &mut Value, key: &str, value: Option<Value>| {
                let typed = row.get("decision").is_some();
                let mut record: Value = if typed {
                    row["decision"].clone()
                } else {
                    serde_json::from_str(row["note"].as_str().unwrap()).unwrap()
                };
                let fields = record.as_object_mut().unwrap();
                match value {
                    Some(value) => fields.insert(key.into(), value),
                    None => fields.remove(key),
                };
                if typed {
                    row["decision"] = record;
                } else {
                    row["note"] = json!(record.to_string());
                }
            };
            match case {
                "missing grant" => {
                    changed.remove(index);
                }
                "duplicate grant" => changed.push(rows[index].clone()),
                // A decision of another kind never yields to the valid note.
                "malformed grant" if shape == "typed" => {
                    row["decision"] = json!({"kind": "run_transition", "run_id": "foreign"});
                }
                "malformed grant" => row["note"] = json!("{"),
                // The store refuses a known kind that lacks a field, so only a
                // note can reach the reader incomplete.
                "incomplete grant" if shape == "typed" => continue,
                "incomplete grant" => edit(row, "source_run_id", None),
                "foreign author" => row["by"] = json!("agent"),
                "foreign drain" => edit(row, "drain_run_id", Some(json!("foreign"))),
                "foreign source" => edit(row, "source_run_id", Some(json!("foreign"))),
                "foreign head" => edit(row, "head_sha", Some(json!("foreign"))),
                "foreign blocker" => edit(row, "blocker", Some(json!("landing_review"))),
                "foreign hold" => edit(row, "hold_code", Some(json!("foreign"))),
                "foreign origin" => edit(row, "resumed_run_id", Some(json!("foreign"))),
                _ => unreachable!(),
            }
            write(&changed);
            let error = refused_without_effects(&f, f.request("inspect"), case);
            assert!(error.contains(reason), "{shape} {case}: {error}");
        }
    }
    std::fs::write(&events, &original).unwrap();
    f.inspect();
    f.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .with_transaction(|tx| {
            tx.connection()
                .execute(
                    "DELETE FROM v2_audit_events WHERE run_id = ?1",
                    [&held.run_id],
                )
                .unwrap();
            Ok(())
        })
        .unwrap();
    let error = refused_without_effects(&f, f.request("inspect"), "incomplete audit");
    assert!(error.contains("audit evidence missing"), "{error}");
}

crate::scenario_table!(
    inline_completion_retry_scenarios,
    supported_retry_refuses_unbound_grants_receipts_and_checkpoints,
    supported_retry_refuses_source_audits_and_mutation_history,
    supported_retry_requires_unique_complete_host_grant_history
);
