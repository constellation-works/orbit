use orbit_core::app::resident;
use orbit_core::app::task;
use orbit_types::workflow::{RESIDENT_CYCLE_CHANGED_EVENT, ResidentLiveCycle};

use super::*;

/// Seeds one cycle-change row at `at` with its note taken verbatim, as an
/// earlier build or a damaged row wrote it.
fn seed_cycle_change(fx: &Fixture, mandate: &str, at: DateTime<Utc>, note: &str) {
    fx.runtime
        .stored()
        .stores()
        .task_history()
        .update_task_history(
            mandate,
            orbit_store::contract::TaskHistoryUpdateParams {
                actor: "fixture".into(),
                append_history: vec![TaskHistoryEntry {
                    actor: None,
                    at,
                    by: "system".into(),
                    event: RESIDENT_CYCLE_CHANGED_EVENT.into(),
                    note: Some(note.into()),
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

/// The note of the newest cycle-change row.
fn latest_cycle_note(fx: &Fixture, mandate: &str) -> String {
    task::get_task_history(fx.runtime.stored(), mandate)
        .unwrap()
        .iter()
        .rev()
        .find(|entry| entry.event == RESIDENT_CYCLE_CHANGED_EVENT)
        .and_then(|entry| entry.note.clone())
        .unwrap()
}

#[test]
fn legacy_checkpoint_costs_are_accepted_but_not_serialized() {
    let legacy = json!({
        "kind": "resident.checkpoint",
        "schema": 1,
        "mandate": "ORB-12345",
        "cycle": "cycle-1",
        "run_id": "run-1",
        "crew": "sol",
        "recovery_of": null,
        "wake": {
            "reasons": ["heartbeat"],
            "digest": format!("sha256:{}", "0".repeat(64))
        },
        "authority": {
            "rights": [],
            "observe_only": true,
            "narrowed_by": null
        },
        "actions": [],
        "decisions": [],
        "requests": [],
        "costs": [{
            "kind": "manual_step",
            "what": "Checked the checkpoint schema",
            "minutes": 1
        }],
        "notes": "",
        "next_wake": {
            "reason": "heartbeat",
            "not_before": "2030-01-01T00:00:00Z"
        },
        "continuity": "off",
        "outcome": "idle",
        "probe": false
    });

    let parsed = ResidentComment::parse(&legacy.to_string()).unwrap();
    let checkpoint = match &parsed {
        ResidentComment::Checkpoint(checkpoint) => checkpoint,
        _ => panic!("legacy checkpoint parsed as another comment kind"),
    };
    assert_eq!(checkpoint.costs.len(), 1);

    let serialized = serde_json::to_value(parsed).unwrap();
    assert!(serialized.get("costs").is_none());
}

#[test]
fn live_cycle_history_keeps_its_encoding_and_reads_fail_closed_or_tolerant() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::checkpoint_history::live_cycle_history_keeps_its_encoding_and_reads_fail_closed_or_tolerant",
    ) {
        return;
    }
    let fx = fixture();
    let (_watched, mandate) = fx.watched_mandate("Typed live cycle history");
    let now = Utc::now();
    let lease = |cycle: &str| ResidentLiveCycle {
        cycle: cycle.into(),
        run_id: format!("run-{cycle}"),
        expires_at: now + Duration::hours(1),
    };

    // The previous start object, 84 hours ago: the earliest readable start.
    let old = lease("cycle-old");
    seed_cycle_change(
        &fx,
        &mandate,
        now - Duration::hours(84),
        &serde_json::to_string(&old).unwrap(),
    );

    // The previous start is the live cycle: a stale expectation is refused and
    // the matching one clears it, leaving the clear as JSON `null`.
    let stale = resident::set_resident_live_cycle(&fx.runtime, &mandate, None, None)
        .unwrap_err()
        .to_string();
    assert!(stale.contains("resident_cycle_stale"), "{stale}");
    resident::set_resident_live_cycle(&fx.runtime, &mandate, Some("cycle-old"), None).unwrap();
    assert_eq!(latest_cycle_note(&fx, &mandate), "null");

    // A publication stores the lease object as its note; a reused id is refused
    // across the clear.
    let fresh = lease("cycle-fresh");
    resident::set_resident_live_cycle(&fx.runtime, &mandate, None, Some(&fresh)).unwrap();
    assert_eq!(
        latest_cycle_note(&fx, &mandate),
        serde_json::to_string(&fresh).unwrap()
    );
    resident::set_resident_live_cycle(&fx.runtime, &mandate, Some("cycle-fresh"), None).unwrap();
    let reused = resident::set_resident_live_cycle(&fx.runtime, &mandate, None, Some(&old))
        .unwrap_err()
        .to_string();
    assert!(reused.contains("cannot be reused"), "{reused}");

    // A malformed latest change fails closed: neither the current-live read
    // nor a publication may proceed past it.
    seed_cycle_change(&fx, &mandate, now - Duration::hours(23), "{\"cycle\":");
    for next in [None, Some(&lease("cycle-blocked"))] {
        let unreadable = resident::set_resident_live_cycle(&fx.runtime, &mandate, None, next)
            .unwrap_err()
            .to_string();
        assert!(
            unreadable.contains("resident cycle state is unreadable"),
            "{unreadable}"
        );
    }

    // Behind a valid clear the malformed row is skipped: the reuse scan still
    // refuses the old id and admits a fresh one.
    seed_cycle_change(&fx, &mandate, now - Duration::hours(22), "null");
    let reused = resident::set_resident_live_cycle(&fx.runtime, &mandate, None, Some(&old))
        .unwrap_err()
        .to_string();
    assert!(reused.contains("cannot be reused"), "{reused}");
    let next = lease("cycle-next");
    resident::set_resident_live_cycle(&fx.runtime, &mandate, None, Some(&next)).unwrap();
    assert_eq!(
        latest_cycle_note(&fx, &mandate),
        serde_json::to_string(&next).unwrap()
    );

    // Activation is the earliest readable start, so the mandate has been active
    // for 84 hours (4 whole days), not since the latest start.
    resident::set_resident_live_cycle(&fx.runtime, &mandate, Some("cycle-next"), None).unwrap();
    let report = resident::resident_metrics(&fx.runtime, Some(&mandate), None, None).unwrap();
    let entry = report["mandates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == mandate.as_str())
        .unwrap_or_else(|| panic!("mandate missing from report: {report}"));
    assert_eq!(entry["active_days"], 4.0, "{report}");
}

#[test]
fn checkpoint_notes_refuse_non_delta_length_without_losing_legacy_history() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::checkpoint_history::checkpoint_notes_refuse_non_delta_length_without_losing_legacy_history",
    ) {
        return;
    }
    let fx = fixture();
    let (watched, mandate) = fx.watched_mandate("Bound checkpoint memory");
    let now = Utc::now();
    let run = fx.cycle_run(&mandate, "resident-notes");
    let brief = fx.begin_cycle(&run, now);
    let written = fx.write_checkpoint(&brief, &run, json!({"notes": "é".repeat(600)}));
    fx.finish_cycle(&run);

    fx.update_task(
        &watched,
        TaskUpdateParams {
            comment: Some("Cycle delta arrived".into()),
            ..Default::default()
        },
    );
    let run = fx.cycle_run(&mandate, "resident-notes-next");
    let brief = fx.begin_cycle(&run, now + Duration::minutes(15));
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    let mut record = written["checkpoint"].clone();
    record["cycle"] = brief["cycle"].clone();
    record["run_id"] = json!(run);
    let before = task::get_task_comments(fx.runtime.stored(), &mandate)
        .unwrap()
        .len();
    for length in [601, 2001] {
        record["notes"] = json!("é".repeat(length));
        for tool in ["orbit.resident.checkpoint", "orbit.task.update"] {
            let input = if tool == "orbit.resident.checkpoint" {
                json!({"task_id": mandate, "record": record})
            } else {
                json!({"id": mandate, "comment": record.to_string()})
            };
            let error = call(&fx.runtime, tool, input, McpCapability::Agent).unwrap_err();
            assert!(
                error.contains("600") && error.contains("delta"),
                "{tool}: {error}"
            );
            assert_eq!(
                task::get_task_comments(fx.runtime.stored(), &mandate)
                    .unwrap()
                    .len(),
                before
            );
        }
    }
    fx.write_checkpoint(&brief, &run, json!({"notes": "é".repeat(600)}));
    fx.finish_cycle(&run);

    // Seed records accepted by older versions, bypassing current write admission.
    let legacy_notes = "古".repeat(2000);
    let mut legacy = written["checkpoint"].clone();
    legacy["notes"] = json!(legacy_notes);
    legacy["conversation_ref"] = json!("legacy-conversation");
    for index in 0..30 {
        legacy["cycle"] = json!(format!("legacy-cycle-{index}"));
        legacy["run_id"] = json!(format!("legacy-run-{index}"));
        fx.runtime
            .stored()
            .stores()
            .task_history()
            .update_task_history(
                &mandate,
                orbit_store::contract::TaskHistoryUpdateParams {
                    actor: "fixture".into(),
                    append_comments: vec![orbit_types::task::TaskComment {
                        actor: None,
                        at: now,
                        by: "fixture".into(),
                        message: legacy.to_string(),
                        operation_id: None,
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
    }
    fx.update_task(
        &watched,
        TaskUpdateParams {
            comment: Some("Read historical memory".into()),
            ..Default::default()
        },
    );
    let run = fx.cycle_run(&mandate, "resident-legacy-history");
    let brief = fx.begin_cycle(&run, now + Duration::minutes(30));
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    assert_eq!(brief["checkpoints"].as_array().unwrap().len(), 1);
    assert_eq!(brief["checkpoints"][0]["notes"], legacy_notes);
    assert_eq!(brief["checkpoints"][0]["cycle"], "legacy-cycle-29");
    assert_eq!(brief["checkpoints"][0]["conversation_ref"], Value::Null);
    let summaries = brief["earlier_checkpoint_summaries"].as_array().unwrap();
    assert_eq!(
        summaries.len(),
        orbit_types::workflow::RESIDENT_BRIEF_CHECKPOINTS - 1
    );
    for (index, summary) in summaries.iter().enumerate() {
        assert_eq!(summary["cycle"], format!("legacy-cycle-{}", 28 - index));
        assert_eq!(summary["notes"].as_str().unwrap().chars().count(), 600);
        assert!(summary.get("conversation_ref").is_none());
    }
    assert!(brief.get("older_checkpoint_notes").is_none());
    assert!(
        brief["comments_since_last_cycle"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn agent_checkpoint_refuses_the_system_heartbeat_skip_outcome() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::checkpoint_history::agent_checkpoint_refuses_the_system_heartbeat_skip_outcome",
    ) {
        return;
    }
    let fx = fixture();
    let (watched, mandate) = fx.watched_mandate("Reserve the heartbeat skip");
    let now = Utc::now();
    let run = fx.cycle_run(&mandate, "resident-reserved-outcome");
    let brief = fx.begin_cycle(&run, now);
    let written = fx.write_checkpoint(&brief, &run, json!({"outcome": "idle"}));
    fx.finish_cycle(&run);

    fx.update_task(
        &watched,
        TaskUpdateParams {
            comment: Some("Cycle delta arrived".into()),
            ..Default::default()
        },
    );
    let run = fx.cycle_run(&mandate, "resident-reserved-outcome-next");
    let brief = fx.begin_cycle(&run, now + Duration::minutes(15));
    let mut record = written["checkpoint"].clone();
    record["cycle"] = brief["cycle"].clone();
    record["run_id"] = json!(run);
    record["outcome"] = json!("unchanged");
    let before = task::get_task_comments(fx.runtime.stored(), &mandate)
        .unwrap()
        .len();
    for tool in ["orbit.resident.checkpoint", "orbit.task.update"] {
        let input = if tool == "orbit.resident.checkpoint" {
            json!({"task_id": mandate, "record": record})
        } else {
            json!({"id": mandate, "comment": record.to_string()})
        };
        let error = call(&fx.runtime, tool, input, McpCapability::Agent).unwrap_err();
        assert!(error.contains("reserved"), "{tool}: {error}");
        assert_eq!(
            task::get_task_comments(fx.runtime.stored(), &mandate)
                .unwrap()
                .len(),
            before
        );
    }
    // The same cycle still writes its one real checkpoint.
    fx.write_checkpoint(&brief, &run, json!({"outcome": "idle"}));
}

#[test]
fn invalid_checkpoint_can_be_corrected_before_single_accepted_write() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::checkpoint_history::invalid_checkpoint_can_be_corrected_before_single_accepted_write",
    ) {
        return;
    }
    let fx = fixture();
    let (_watched, mandate) = fx.watched_mandate("Repair a refused checkpoint");
    let run = fx.cycle_run(&mandate, "resident-checkpoint-retry");
    let brief = fx.begin_cycle(&run, Utc::now());
    let cycle = brief["cycle"].as_str().unwrap().to_owned();
    let mut record = json!({
        "kind": "resident.checkpoint",
        "schema": 1,
        "mandate": mandate,
        "cycle": cycle,
        "run_id": run,
        "crew": "sol",
        "recovery_of": brief["recovery_of"],
        "wake": brief["wake"],
        "authority": {
            "rights": brief["authority"]["rights"],
            "observe_only": brief["authority"]["observe_only"],
            "narrowed_by": brief["authority"]["narrowed_by"]
        },
        "actions": [],
        "decisions": [{
            "id": "d1",
            "summary": "Choose the next step",
            "class": "routine",
            "reversible": false,
            "p_wrong": "certain",
            "rework_units": 0,
            "precedent": null
        }],
        "requests": [],
        "notes": "Correct the rejected decision and record the cycle.",
        "next_wake": {
            "reason": "heartbeat",
            "not_before": Utc::now() + Duration::hours(2)
        },
        "continuity": "rebuilt",
        "outcome": "progress",
        "probe": false
    });
    let comments_before = task::get_task_comments(fx.runtime.stored(), &mandate)
        .unwrap()
        .len();
    let accepted_for_cycle = || {
        task::get_task_comments(fx.runtime.stored(), &mandate)
            .unwrap()
            .iter()
            .filter_map(|comment| ResidentComment::parse(&comment.message).ok())
            .filter(|record| {
                matches!(record, ResidentComment::Checkpoint(checkpoint) if checkpoint.cycle == cycle)
            })
            .count()
    };

    let error = call(
        &fx.runtime,
        "orbit.resident.checkpoint",
        json!({"task_id": mandate, "record": record}),
        McpCapability::Agent,
    )
    .unwrap_err();
    assert!(
        error.contains("resident_record_invalid") && error.contains("decisions.p_wrong"),
        "unexpected refusal: {error}"
    );
    assert_eq!(
        task::get_task_comments(fx.runtime.stored(), &mandate)
            .unwrap()
            .len(),
        comments_before
    );
    assert_eq!(
        accepted_for_cycle(),
        0,
        "validation refusal wrote no checkpoint"
    );

    record["decisions"][0]["p_wrong"] = json!("low");
    let accepted = call(
        &fx.runtime,
        "orbit.resident.checkpoint",
        json!({"task_id": mandate, "record": record.clone()}),
        McpCapability::Agent,
    )
    .unwrap();
    // Core records why the first cycle of a `prefer` mandate rebuilt.
    record["continuity_reason"] = json!("no_saved_conversation");
    assert_eq!(accepted["checkpoint"], record);
    assert_eq!(
        accepted_for_cycle(),
        1,
        "corrected checkpoint was accepted once"
    );

    let duplicate = call(
        &fx.runtime,
        "orbit.resident.checkpoint",
        json!({"task_id": mandate, "record": record}),
        McpCapability::Agent,
    )
    .unwrap_err();
    assert!(
        duplicate.contains("resident_checkpoint_exists"),
        "{duplicate}"
    );
    assert_eq!(
        accepted_for_cycle(),
        1,
        "duplicate refusal added no checkpoint"
    );
    fx.finish_cycle(&run);
}

#[test]
fn rejected_checkpoint_surfaces_cause_and_field_on_exited_and_unknown_cycles() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::checkpoint_history::rejected_checkpoint_surfaces_cause_and_field_on_exited_and_unknown_cycles",
    ) {
        return;
    }
    let fx = fixture();
    let (watched, mandate) = fx.watched_mandate("Preserve rejected checkpoint cause");
    let now = Utc::now();

    let checkpoints_for_cycle = |cycle: &str| -> Vec<orbit_types::workflow::ResidentCheckpoint> {
        task::get_task_comments(fx.runtime.stored(), &mandate)
            .unwrap()
            .iter()
            .filter_map(
                |comment| match ResidentComment::parse(&comment.message).ok()? {
                    ResidentComment::Checkpoint(checkpoint) if checkpoint.cycle == cycle => {
                        Some(*checkpoint)
                    }
                    _ => None,
                },
            )
            .collect()
    };

    // Case 1: Live cycle performs an action, hits `resident_record_invalid` on
    // `decisions.p_wrong`, then exits without retrying and is recovered by the next
    // cycle's `observe`. The synthesized incomplete checkpoint surfaces the
    // validation cause and field, preserves the earlier action receipt, and the
    // recovery cycle replays the action as `already_done` without repeating it.
    let dead_run = fx.cycle_run(&mandate, "resident-exited-invalid-checkpoint");
    let dead_brief = fx.begin_cycle(&dead_run, now);
    let dead_cycle = dead_brief["cycle"].as_str().unwrap().to_owned();
    let comment_input = json!({"id": watched, "comment": "Checked CI.", "model": "codex"});
    let action_key = fx.as_cycle_agent(&dead_run, || {
        fx.agent_call("orbit.task.update", comment_input.clone())
            .unwrap()["resident_action_key"]
            .as_str()
            .unwrap()
            .to_owned()
    });
    let watched_comments_after_action = task::get_task_comments(fx.runtime.stored(), &watched)
        .unwrap()
        .len();
    let invalid_record = json!({
        "kind": "resident.checkpoint",
        "schema": 1,
        "mandate": mandate,
        "cycle": dead_cycle,
        "run_id": dead_run,
        "crew": "sol",
        "recovery_of": dead_brief["recovery_of"],
        "wake": dead_brief["wake"],
        "authority": {
            "rights": dead_brief["authority"]["rights"],
            "observe_only": dead_brief["authority"]["observe_only"],
            "narrowed_by": dead_brief["authority"]["narrowed_by"]
        },
        "actions": [{
            "key": action_key,
            "kind": "orbit.task.update",
            "subject": watched,
            "result": "ok",
            "ref": watched
        }],
        "decisions": [{
            "id": "d1",
            "summary": "Choose the next step",
            "class": "routine",
            "reversible": false,
            "p_wrong": "certain",
            "rework_units": 0,
            "precedent": null
        }],
        "requests": [],
        "notes": "Action recorded before checkpoint failed validation.",
        "next_wake": {
            "reason": "heartbeat",
            "not_before": now + Duration::hours(2)
        },
        "continuity": "rebuilt",
        "outcome": "progress",
        "probe": false
    });
    let refusal = fx.as_cycle_agent(&dead_run, || {
        call(
            &fx.runtime,
            "orbit.resident.checkpoint",
            json!({"task_id": mandate, "record": invalid_record}),
            McpCapability::Agent,
        )
        .unwrap_err()
    });
    assert!(
        refusal.contains("resident_record_invalid") && refusal.contains("decisions.p_wrong"),
        "{refusal}"
    );
    assert!(
        checkpoints_for_cycle(&dead_cycle).is_empty(),
        "validation refusal wrote no checkpoint"
    );
    let run_state = orbit_core::app::run::read_run_state(fx.runtime.stored(), &dead_run)
        .unwrap()
        .unwrap();
    let recorded_refusal = run_state.resident_checkpoint_refusal.unwrap();
    assert_eq!(recorded_refusal.cycle, dead_cycle);
    assert_eq!(
        recorded_refusal.code,
        orbit_types::workflow::ResidentCheckpointRefusalCode::ResidentRecordInvalid
    );
    assert_eq!(
        serde_json::to_value(&recorded_refusal).unwrap()["code"],
        "resident_record_invalid"
    );
    assert_eq!(recorded_refusal.field.as_deref(), Some("decisions.p_wrong"));

    // Exited before finalize (step failure); next observe synthesizes incomplete.
    fx.stop_run(&dead_run, JobRunState::Failed);
    let recovery_run = fx.cycle_run(&mandate, "resident-recovery-after-invalid");
    let recovery_brief = fx.begin_cycle(&recovery_run, now + Duration::minutes(11));
    assert_eq!(recovery_brief["cycle_count"], 1, "{recovery_brief}");
    assert_eq!(recovery_brief["recovery_of"], dead_cycle);

    let dead_checkpoints = checkpoints_for_cycle(&dead_cycle);
    assert_eq!(
        dead_checkpoints.len(),
        1,
        "exactly one synthesized checkpoint"
    );
    let synthesized = &dead_checkpoints[0];
    assert_eq!(synthesized.outcome, "incomplete");
    let error = synthesized.error.as_deref().unwrap();
    assert!(
        error.contains("resident_record_invalid") && error.contains("decisions.p_wrong"),
        "synthesized error must preserve cause and field: {error}"
    );
    assert!(
        !error.contains("process killed") && !error.contains("unknown"),
        "known validation refusal must not report unknown or guessed kill: {error}"
    );
    assert_eq!(synthesized.actions.len(), 1);
    assert_eq!(synthesized.actions[0].key, action_key);
    assert_eq!(synthesized.actions[0].result, "ok");

    let replayed = fx.as_cycle_agent(&recovery_run, || {
        fx.agent_call("orbit.task.update", comment_input).unwrap()
    });
    assert_eq!(replayed["resident_action"], "already_done", "{replayed}");
    assert_eq!(replayed["key"], action_key);
    assert_eq!(
        task::get_task_comments(fx.runtime.stored(), &watched)
            .unwrap()
            .len(),
        watched_comments_after_action,
        "recovery must not repeat the completed action"
    );
    fx.write_checkpoint(
        &recovery_brief,
        &recovery_run,
        json!({
            "actions": [{
                "key": action_key,
                "kind": "orbit.task.update",
                "subject": watched,
                "result": "already_done",
                "ref": watched
            }],
            "outcome": "progress"
        }),
    );
    let finished = resident::finish_resident_cycle(&fx.runtime, &recovery_run).unwrap();
    assert_eq!(finished["synthesized"], false, "{finished}");
    assert_eq!(
        checkpoints_for_cycle(recovery_brief["cycle"].as_str().unwrap()).len(),
        1
    );
    fx.stop_run(&recovery_run, JobRunState::Success);

    // Case 2: Agent exits after `resident_record_invalid` and `resident_finalize`
    // runs directly (`finish_resident_cycle`), surfacing the cause and field.
    fx.update_task(
        &watched,
        TaskUpdateParams {
            comment: Some("Trigger finalize case".into()),
            ..Default::default()
        },
    );
    let finalize_run = fx.cycle_run(&mandate, "resident-finalize-invalid-checkpoint");
    let finalize_brief = fx.begin_cycle(&finalize_run, now + Duration::minutes(25));
    let finalize_cycle = finalize_brief["cycle"].as_str().unwrap().to_owned();
    let bad_notes_record = json!({
        "kind": "resident.checkpoint",
        "schema": 1,
        "mandate": mandate,
        "cycle": finalize_cycle,
        "run_id": finalize_run,
        "crew": "sol",
        "recovery_of": finalize_brief["recovery_of"],
        "wake": finalize_brief["wake"],
        "authority": {
            "rights": finalize_brief["authority"]["rights"],
            "observe_only": finalize_brief["authority"]["observe_only"],
            "narrowed_by": finalize_brief["authority"]["narrowed_by"]
        },
        "actions": [],
        "decisions": [],
        "requests": [],
        "notes": "x".repeat(601),
        "next_wake": {
            "reason": "heartbeat",
            "not_before": now + Duration::hours(2)
        },
        "continuity": "rebuilt",
        "outcome": "idle",
        "probe": false
    });
    let notes_refusal = call(
        &fx.runtime,
        "orbit.resident.checkpoint",
        json!({"task_id": mandate, "record": bad_notes_record}),
        McpCapability::Agent,
    )
    .unwrap_err();
    assert!(notes_refusal.contains("`notes`"), "{notes_refusal}");
    let finalize_result = resident::finish_resident_cycle(&fx.runtime, &finalize_run).unwrap();
    assert_eq!(finalize_result["synthesized"], true, "{finalize_result}");
    let finalize_checkpoints = checkpoints_for_cycle(&finalize_cycle);
    assert_eq!(finalize_checkpoints.len(), 1);
    let finalize_error = finalize_checkpoints[0].error.as_deref().unwrap();
    assert!(
        finalize_error.contains("resident_record_invalid") && finalize_error.contains("notes"),
        "finalize synthesis must preserve cause and field: {finalize_error}"
    );
    fx.stop_run(&finalize_run, JobRunState::Success);

    // Case 3: A genuinely unknown termination (process killed / silent exit with
    // no checkpoint validation refusal) stays labeled `unknown`.
    fx.update_task(
        &watched,
        TaskUpdateParams {
            comment: Some("Trigger unknown kill case".into()),
            ..Default::default()
        },
    );
    let unknown_dead_run = fx.cycle_run(&mandate, "resident-unknown-kill");
    let unknown_dead_brief = fx.begin_cycle(&unknown_dead_run, now + Duration::minutes(40));
    let unknown_dead_cycle = unknown_dead_brief["cycle"].as_str().unwrap().to_owned();
    fx.stop_run(&unknown_dead_run, JobRunState::Failed);

    let after_unknown_run = fx.cycle_run(&mandate, "resident-after-unknown-kill");
    let after_unknown_brief = fx.begin_cycle(&after_unknown_run, now + Duration::minutes(51));
    assert_eq!(after_unknown_brief["recovery_of"], unknown_dead_cycle);
    let unknown_checkpoints = checkpoints_for_cycle(&unknown_dead_cycle);
    assert_eq!(unknown_checkpoints.len(), 1);
    assert!(
        unknown_checkpoints[0]
            .error
            .as_deref()
            .is_some_and(|err| err.contains("unknown") && !err.contains("resident_record_invalid")),
        "genuinely unknown termination must remain labeled unknown: {:?}",
        unknown_checkpoints[0].error
    );
    fx.write_checkpoint(
        &after_unknown_brief,
        &after_unknown_run,
        json!({"outcome": "idle"}),
    );
    fx.finish_cycle(&after_unknown_run);

    // Case 4: If PipelineState carries no refusal diagnostic, a failed checkpoint
    // tool call recorded in `audit_events` for the run still surfaces its cause
    // and field on the synthesized incomplete checkpoint.
    fx.update_task(
        &watched,
        TaskUpdateParams {
            comment: Some("Trigger audit fallback case".into()),
            ..Default::default()
        },
    );
    let audit_dead_run = fx.cycle_run(&mandate, "resident-audit-fallback");
    let audit_dead_brief = fx.begin_cycle(&audit_dead_run, now + Duration::minutes(65));
    let audit_dead_cycle = audit_dead_brief["cycle"].as_str().unwrap().to_owned();
    orbit_core::app::audit::record_audit_event(
        fx.runtime.stored(),
        &orbit_store::contract::AuditEventInsertParams {
            execution_id: format!("exec-{audit_dead_run}"),
            command: "tool".into(),
            subcommand: Some("run".into()),
            tool_name: Some("orbit.resident.checkpoint".into()),
            target_type: Some("task".into()),
            target_id: Some(mandate.clone()),
            role: "agent".into(),
            status: orbit_types::telemetry::AuditEventStatus::Failure,
            exit_code: 1,
            duration_ms: 12,
            working_directory: fx.runtime.base().paths().repo_root.to_string_lossy().into_owned(),
            arguments_json: None,
            stdout_truncated: None,
            stderr_truncated: None,
            error_message: Some(
                "resident_record_invalid: invalid checkpoint field `decisions.p_wrong`: unsupported value unknown"
                    .into(),
            ),
            host: None,
            pid: std::process::id(),
            session_id: None,
            workspace_id: Some(fx.runtime.base().workspace_id().unwrap()),
            caller_machine_id: None,
            caller_machine_name: None,
            process_machine_id: None,
            process_machine_name: None,
            transport: None,
            effective_capabilities: Default::default(),
            origin_session_id: None,
            mcp_call_id: None,
            lease_id: None,
            task_id: Some(mandate.clone()),
            job_run_id: Some(audit_dead_run.clone()),
            activity_id: None,
            step_index: None,
        },
    )
    .unwrap();
    let audit_finalize = resident::finish_resident_cycle(&fx.runtime, &audit_dead_run).unwrap();
    assert_eq!(audit_finalize["synthesized"], true, "{audit_finalize}");
    let audit_checkpoints = checkpoints_for_cycle(&audit_dead_cycle);
    assert_eq!(audit_checkpoints.len(), 1);
    let audit_error = audit_checkpoints[0].error.as_deref().unwrap();
    assert!(
        audit_error.contains("resident_record_invalid")
            && audit_error.contains("decisions.p_wrong"),
        "audit fallback must preserve cause and field: {audit_error}"
    );
    fx.stop_run(&audit_dead_run, JobRunState::Success);

    // Case 5: Legacy audit-log fallback ignores non-validation refusals
    // (`resident_cycle_stale` / `resident_checkpoint_exists`) and falls back to `unknown`.
    fx.update_task(
        &watched,
        TaskUpdateParams {
            comment: Some("Trigger stale audit fallback case".into()),
            ..Default::default()
        },
    );
    let stale_audit_run = fx.cycle_run(&mandate, "resident-stale-audit-fallback");
    let stale_audit_brief = fx.begin_cycle(&stale_audit_run, now + Duration::minutes(80));
    let stale_audit_cycle = stale_audit_brief["cycle"].as_str().unwrap().to_owned();
    orbit_core::app::audit::record_audit_event(
        fx.runtime.stored(),
        &orbit_store::contract::AuditEventInsertParams {
            execution_id: format!("exec-{stale_audit_run}"),
            command: "tool".into(),
            subcommand: Some("run".into()),
            tool_name: Some("orbit.resident.checkpoint".into()),
            target_type: Some("task".into()),
            target_id: Some(mandate.clone()),
            role: "agent".into(),
            status: orbit_types::telemetry::AuditEventStatus::Denied,
            exit_code: 1,
            duration_ms: 5,
            working_directory: fx
                .runtime
                .base()
                .paths()
                .repo_root
                .to_string_lossy()
                .into_owned(),
            arguments_json: None,
            stdout_truncated: None,
            stderr_truncated: None,
            error_message: Some(
                "policy denied: resident_cycle_stale: record is not for the mandate's live cycle"
                    .into(),
            ),
            host: None,
            pid: std::process::id(),
            session_id: None,
            workspace_id: Some(fx.runtime.base().workspace_id().unwrap()),
            caller_machine_id: None,
            caller_machine_name: None,
            process_machine_id: None,
            process_machine_name: None,
            transport: None,
            effective_capabilities: Default::default(),
            origin_session_id: None,
            mcp_call_id: None,
            lease_id: None,
            task_id: Some(mandate.clone()),
            job_run_id: Some(stale_audit_run.clone()),
            activity_id: None,
            step_index: None,
        },
    )
    .unwrap();
    let stale_finalize = resident::finish_resident_cycle(&fx.runtime, &stale_audit_run).unwrap();
    assert_eq!(stale_finalize["synthesized"], true, "{stale_finalize}");
    let stale_checkpoints = checkpoints_for_cycle(&stale_audit_cycle);
    assert_eq!(stale_checkpoints.len(), 1);
    let stale_error = stale_checkpoints[0].error.as_deref().unwrap();
    assert!(
        stale_error.contains("unknown") && !stale_error.contains("resident_cycle_stale"),
        "stale audit row must not classify as checkpoint validation refusal: {stale_error}"
    );
    fx.stop_run(&stale_audit_run, JobRunState::Success);

    // Case 6: Live non-checkpoint kind refusal carries typed `ResidentCheckpointInvalid`
    // and `field: Some("kind")`, while stale-cycle refusal does not record a refusal.
    fx.update_task(
        &watched,
        TaskUpdateParams {
            comment: Some("Trigger kind and stale refusal case".into()),
            ..Default::default()
        },
    );
    let typed_run = fx.cycle_run(&mandate, "resident-typed-kind-refusal");
    let typed_brief = fx.begin_cycle(&typed_run, now + Duration::minutes(95));
    let typed_cycle = typed_brief["cycle"].as_str().unwrap().to_owned();
    let stale_record = json!({
        "kind": "resident.checkpoint",
        "schema": 1,
        "mandate": mandate,
        "cycle": "stale-other-cycle",
        "run_id": typed_run,
        "crew": "sol",
        "recovery_of": null,
        "wake": typed_brief["wake"],
        "authority": {
            "rights": typed_brief["authority"]["rights"],
            "observe_only": typed_brief["authority"]["observe_only"],
            "narrowed_by": typed_brief["authority"]["narrowed_by"]
        },
        "actions": [],
        "decisions": [],
        "requests": [],
        "notes": "stale cycle attempt",
        "next_wake": {
            "reason": "heartbeat",
            "not_before": now + Duration::hours(2)
        },
        "continuity": "rebuilt",
        "outcome": "idle",
        "probe": false
    });
    let stale_err = fx.as_cycle_agent(&typed_run, || {
        call(
            &fx.runtime,
            "orbit.resident.checkpoint",
            json!({"task_id": mandate, "record": stale_record}),
            McpCapability::Agent,
        )
        .unwrap_err()
    });
    assert!(stale_err.contains("resident_cycle_stale"), "{stale_err}");
    assert!(
        orbit_core::app::run::read_run_state(fx.runtime.stored(), &typed_run)
            .unwrap()
            .and_then(|state| state.resident_checkpoint_refusal)
            .is_none(),
        "stale cycle refusal must never record a checkpoint validation refusal"
    );

    let wrong_kind_record = json!({
        "kind": "resident.request",
        "schema": 1,
        "mandate": mandate,
        "cycle": typed_cycle,
        "id": "req-1",
        "decision_request": "dreq-1",
        "task": watched,
        "class": "product_scope",
        "question": "Proceed?",
        "recommended": "Yes",
        "blocking": false,
        "blocks": []
    });
    let kind_err = fx.as_cycle_agent(&typed_run, || {
        call(
            &fx.runtime,
            "orbit.resident.checkpoint",
            json!({"task_id": mandate, "record": wrong_kind_record}),
            McpCapability::Agent,
        )
        .unwrap_err()
    });
    assert!(
        kind_err.contains("checkpoint requires a resident.checkpoint record"),
        "{kind_err}"
    );
    let kind_refusal = orbit_core::app::run::read_run_state(fx.runtime.stored(), &typed_run)
        .unwrap()
        .unwrap()
        .resident_checkpoint_refusal
        .unwrap();
    assert_eq!(kind_refusal.cycle, typed_cycle);
    assert_eq!(
        kind_refusal.code,
        orbit_types::workflow::ResidentCheckpointRefusalCode::ResidentCheckpointInvalid
    );
    assert_eq!(kind_refusal.field.as_deref(), Some("kind"));
    fx.write_checkpoint(&typed_brief, &typed_run, json!({"outcome": "idle"}));
    fx.finish_cycle(&typed_run);
}

#[test]
fn still_live_invalid_checkpoint_correction_preserves_prior_actions_once() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::checkpoint_history::still_live_invalid_checkpoint_correction_preserves_prior_actions_once",
    ) {
        return;
    }
    let fx = fixture();
    let (watched, mandate) = fx.watched_mandate("Correct live invalid checkpoint with action");
    let run = fx.cycle_run(&mandate, "resident-live-repair-with-action");
    let brief = fx.begin_cycle(&run, Utc::now());
    let cycle = brief["cycle"].as_str().unwrap().to_owned();

    let key = fx.as_cycle_agent(&run, || {
        fx.agent_call(
            "orbit.task.update",
            json!({"id": watched, "comment": "Inspected backlog.", "model": "codex"}),
        )
        .unwrap()["resident_action_key"]
            .as_str()
            .unwrap()
            .to_owned()
    });
    let comments_after_action = task::get_task_comments(fx.runtime.stored(), &watched)
        .unwrap()
        .len();

    let mut record = json!({
        "kind": "resident.checkpoint",
        "schema": 1,
        "mandate": mandate,
        "cycle": cycle,
        "run_id": run,
        "crew": "sol",
        "recovery_of": brief["recovery_of"],
        "wake": brief["wake"],
        "authority": {
            "rights": brief["authority"]["rights"],
            "observe_only": brief["authority"]["observe_only"],
            "narrowed_by": brief["authority"]["narrowed_by"]
        },
        "actions": [{
            "key": key,
            "kind": "orbit.task.update",
            "subject": watched,
            "result": "ok",
            "ref": watched
        }],
        "decisions": [{
            "id": "d1",
            "summary": "Choose the next step",
            "class": "routine",
            "reversible": false,
            "p_wrong": "certain",
            "rework_units": 0,
            "precedent": null
        }],
        "requests": [],
        "notes": "Retry after correcting the decision.",
        "next_wake": {
            "reason": "heartbeat",
            "not_before": Utc::now() + Duration::hours(2)
        },
        "continuity": "rebuilt",
        "outcome": "progress",
        "probe": false
    });

    let err = fx.as_cycle_agent(&run, || {
        call(
            &fx.runtime,
            "orbit.resident.checkpoint",
            json!({"task_id": mandate, "record": record}),
            McpCapability::Agent,
        )
        .unwrap_err()
    });
    assert!(
        err.contains("resident_record_invalid") && err.contains("decisions.p_wrong"),
        "{err}"
    );

    record["decisions"][0]["p_wrong"] = json!("low");
    let accepted = fx.as_cycle_agent(&run, || {
        call(
            &fx.runtime,
            "orbit.resident.checkpoint",
            json!({"task_id": mandate, "record": record.clone()}),
            McpCapability::Agent,
        )
        .unwrap()
    });
    assert_eq!(accepted["checkpoint"]["actions"][0]["key"], key);
    assert_eq!(
        task::get_task_comments(fx.runtime.stored(), &watched)
            .unwrap()
            .len(),
        comments_after_action,
        "correcting the checkpoint must not repeat the earlier action"
    );
    let run_state = orbit_core::app::run::read_run_state(fx.runtime.stored(), &run)
        .unwrap()
        .unwrap();
    assert!(
        run_state.resident_checkpoint_refusal.is_none(),
        "accepted retry clears the pending refusal"
    );
    let finished = resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    assert_eq!(finished["synthesized"], false, "{finished}");
}

#[test]
fn resident_cycle_activity_aligns_with_single_accepted_checkpoint_retry_rule() {
    let activity = include_str!("../../../assets/activities/resident_cycle.yaml");
    assert!(
        activity.contains("exactly one accepted checkpoint"),
        "resident_cycle.yaml description must require one accepted checkpoint"
    );
    assert!(
        activity.contains(
            "End the cycle with exactly one accepted `orbit.resident.checkpoint` record:"
        ),
        "resident_cycle.yaml instruction must align with one accepted checkpoint"
    );
    assert!(
        !activity.contains("End the cycle with exactly one `orbit.resident.checkpoint` call:"),
        "resident_cycle.yaml must not tell the resident to make only one call before validation"
    );
    assert!(
        activity.contains("resident_record_invalid")
            && activity.contains("resident_cycle_stale")
            && activity.contains("resident_checkpoint_exists"),
        "resident_cycle.yaml must distinguish write-free validation refusals from stale or already-accepted refusals"
    );
}

#[test]
fn resident_cycle_open_request_cap_retry_uses_checkpoint_actions() {
    let activity = include_str!("../../../assets/activities/resident_cycle.yaml");
    let prompt = activity.split_whitespace().collect::<Vec<_>>().join(" ");
    let checkpoint = prompt
        .split_once("End the cycle with exactly one accepted `orbit.resident.checkpoint` record:")
        .map(|(_, checkpoint)| checkpoint)
        .expect("resident_cycle.yaml must include its checkpoint instructions");

    for instruction in [
        "every `open-request-cap` entry in `actions[]`",
        "until a raise on that same human task returns an id",
        "The task id stays in `subject`",
        "retry the raise on that task even when no request id appears in the brief or `requests[]`",
    ] {
        assert!(
            checkpoint.contains(instruction),
            "resident_cycle.yaml checkpoint instructions must keep the open-request-cap retry state: {instruction}"
        );
    }
    for retired_instruction in [
        "`wait` cost naming the call and its code",
        "`open-request-cap` wait cost",
        "that cost's `what`",
        "Cost `kind` is only",
    ] {
        assert!(
            !activity.contains(retired_instruction),
            "resident_cycle.yaml must not tell the resident to persist retired checkpoint costs: {retired_instruction}"
        );
    }
}

#[test]
fn resident_cycle_activity_names_the_final_recovery_triage_case_that_permits_recovery() {
    let activity = include_str!("../../../assets/activities/resident_cycle.yaml");
    let reference =
        include_str!("../../../assets/skills/orbit/references/resident-cycle-authority.md");
    // Wrapped lines read as one sentence, so match on joined words.
    let prompt = activity.split_whitespace().collect::<Vec<_>>().join(" ");
    let reference = reference.split_whitespace().collect::<Vec<_>>().join(" ");
    // The instruction gates recovery on the reference section that holds the
    // one copy of the exception, and keeps the two bans itself.
    for needle in [
        "as its Delivery recovery section says",
        "An open decision on the task stops recovery.",
        "final-recovery `block_triage` request that section qualifies",
        "the ban on answering, reversing or setting `auto` on a decision still holds",
        "never answer, reverse, or set `auto` on a decision",
    ] {
        assert!(
            prompt.contains(needle),
            "resident_cycle.yaml must gate recovery past an open decision: {needle}"
        );
    }
    for needle in [
        "### Delivery recovery",
        "`block_triage` request that final recovery raised",
        "its request risk tier (the highest risk across all offered answers) and its recommended answer's risk tier are `routine` or `reversible`",
        "its recommended answer does not archive, reject or land the task",
        "Such a request permits `resume_delivery`",
        "Recovery does not answer that request.",
        "do not call recovery past it",
    ] {
        assert!(
            reference.contains(needle),
            "resident-cycle-authority.md must name the request that permits recovery: {needle}"
        );
    }
}

#[test]
fn resident_cycle_activity_distinguishes_quota_held_continuation_from_source_repair() {
    let activity = include_str!("../../../assets/activities/resident_cycle.yaml");
    let reference =
        include_str!("../../../assets/skills/orbit/references/resident-cycle-authority.md");
    // Wrapped lines read as one sentence, so match on joined words.
    let prompt = activity.split_whitespace().collect::<Vec<_>>().join(" ");
    let reference = reference.split_whitespace().collect::<Vec<_>>().join(" ");
    // The instruction names the route and its two limits; the reference
    // section it gates on holds the conditions.
    for needle in [
        "a `review` task whose run stopped held on a GitHub core quota",
        "one attempt per cycle",
        "for a source repair and never for a quota-held continuation",
        "A quota-held continuation ends at `done`: the cycle makes no `land` call.",
    ] {
        assert!(
            prompt.contains(needle),
            "resident_cycle.yaml must keep the quota-held continuation limits: {needle}"
        );
    }
    for needle in [
        "needs no source repair",
        "the exact held `run_id`",
        "once the quota has verifiably reset and the original account has fresh capacity",
        "with the reviewed publication unchanged and completes it at `done`; no `land` call follows",
        "with no open decision, including a `block_triage` request",
        "The once-per-cycle limit covers this route too.",
        "The handoff remains at review.",
    ] {
        assert!(
            reference.contains(needle),
            "resident-cycle-authority.md must keep the quota-held continuation and source-repair guidance: {needle}"
        );
    }
}

#[test]
fn resident_quota_continuation_guidance_matches_in_shipped_references() {
    let core = include_str!("../../../assets/skills/orbit/references/resident-cycle-authority.md");
    let plugin =
        include_str!("../../../../../plugin/skills/orbit/references/resident-cycle-authority.md");
    let site =
        include_str!("../../../../../website/src/content/docs/reference/resident-mandates.md");
    assert_eq!(core, plugin, "the plugin copy must match the shipped copy");
    for (name, text) in [("core reference", core), ("website", site)] {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        for needle in [
            "already in `review` whose delivery run is held on a GitHub core quota",
            "`resume_delivery`",
            "the exact held",
            "verifiably reset",
            "fresh capacity",
            "reviewed publication unchanged",
            "no open decision",
            "source-repair decision exception does not apply",
            "once-per-cycle limit covers this route too",
        ] {
            assert!(text.contains(needle), "{name} must contain: {needle}");
        }
    }
}

#[test]
fn resident_consensus_instructions_raise_decisions_through_the_family_action() {
    let activity = include_str!("../../../assets/activities/resident_cycle.yaml");
    let reference =
        include_str!("../../../assets/skills/orbit/references/tool-surface-decisions.md");
    for (name, text) in [
        ("resident_cycle.yaml", activity),
        ("tool-surface-decisions.md", reference),
    ] {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            text.contains("`orbit.decision` action `raise`"),
            "{name} must raise a decision with `orbit.decision` action `raise`"
        );
        assert!(
            !text.contains("orbit.decision.raise"),
            "{name} must not call `orbit.decision.raise`; the tool is not callable by that name"
        );
    }
}

#[test]
fn resident_cycle_escalate_states_blocked_by_holds_admission() {
    let core = include_str!("../../../assets/skills/orbit/references/resident-cycle-escalate.md");
    let plugin =
        include_str!("../../../../../plugin/skills/orbit/references/resident-cycle-escalate.md");
    assert_eq!(core, plugin, "the plugin copy must match the shipped copy");
    // Wrapped lines read as one sentence, so match on joined words.
    let text = core.split_whitespace().collect::<Vec<_>>().join(" ");
    // `dependencies` and `blocked_by` are the same prerequisite edge
    // (`Task::dependencies` reads `BlockedBy` relations) and both hold drain
    // admission, so the reference must never call `blocked_by` non-blocking.
    assert!(
        !text.contains("does not hold admission"),
        "resident-cycle-escalate.md must not claim `blocked_by` does not hold admission"
    );
    for needle in [
        "`dependencies` and a `blocked_by` entry in `relations` represent the same admission-holding prerequisite edge",
        "supply each prerequisite once, in one of the two fields, not both",
        "Link anything else that does not gate admission with `related_to`",
    ] {
        assert!(
            text.contains(needle),
            "resident-cycle-escalate.md must state that `blocked_by` holds admission: {needle}"
        );
    }
}

#[test]
fn task_fields_relations_does_not_list_blocked_by_as_inert() {
    let core = include_str!("../../../assets/skills/orbit/references/task-fields-relations.md");
    let plugin =
        include_str!("../../../../../plugin/skills/orbit/references/task-fields-relations.md");
    assert_eq!(core, plugin, "the plugin copy must match the shipped copy");
    // Wrapped lines read as one sentence, so match on joined words.
    let text = core.split_whitespace().collect::<Vec<_>>().join(" ");
    // `blocked_by` is the same prerequisite edge a `dependencies` entry writes
    // (`Task::dependencies` reads `BlockedBy` relations), so the tracked-but-inert
    // list must not name it; the dedicated `blocked_by` bullet keeps covering it.
    assert!(
        !text.contains("`produces`, `blocked_by`"),
        "task-fields-relations.md must not list `blocked_by` among the inert relation types"
    );
    assert!(
        text.contains("Other types (`produces`, `child_of`"),
        "task-fields-relations.md must keep the inert list without `blocked_by`"
    );
    assert!(
        text.contains("A `blocked_by` entry is the same prerequisite edge"),
        "task-fields-relations.md must keep the `blocked_by` same-edge guidance"
    );
}
