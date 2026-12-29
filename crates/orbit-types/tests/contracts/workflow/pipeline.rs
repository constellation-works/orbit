//! [ORB-10971] Child-dispatch bookkeeping on a run's pipeline state.

use chrono::Utc;
use orbit_types::workflow::{
    ChildCancellation, ChildCancellationPolicy, ChildDispatch, FailureHandoffDecision,
    FinalRecoveryCheckpoint, FinalRecoveryCheckpointOutcome, FinalRecoveryKey, JobRunState,
    PipelineState, PullDrainState, ResidentCheckpointRefusal, ResidentCheckpointRefusalCode,
    ResidentComment, SHORTFALL_DEFERRAL_ACTION_KIND,
};

fn state() -> PipelineState {
    PipelineState::new(
        "jrun-parent".to_string(),
        "workspace_auto_pipeline".to_string(),
        serde_json::json!({}),
    )
}

fn dispatch(child_run_id: &str, blocking: bool) -> ChildDispatch {
    ChildDispatch::submitted(
        child_run_id.to_string(),
        "task_auto_pipeline".to_string(),
        "invoke_and_wait".to_string(),
        blocking,
        false,
        Utc::now(),
    )
}

fn cancelled() -> ChildCancellation {
    ChildCancellation {
        policy: ChildCancellationPolicy::Cascade,
        outcome: "cancelled".to_string(),
        error: None,
        at: Utc::now(),
    }
}

/// A parent cancelled mid-dispatch: the child was linked, cancellation closed
/// the link, and the parent's own step has not yet written its late
/// checkpoints.
fn cancelled_mid_dispatch() -> (PipelineState, ChildDispatch) {
    let mut state = state();
    let mut first = dispatch("jrun-child", true);
    first.child_status = Some("running".to_string());
    first.error = Some("slow start".to_string());
    state.record_child_dispatch(first);
    assert!(state.terminalize_child_dispatch("jrun-child", cancelled()));
    let closed = state.child_dispatches[0].clone();
    (state, closed)
}

#[test]
fn a_late_re_record_cannot_reopen_a_cancelled_child() {
    let (mut state, closed) = cancelled_mid_dispatch();

    let mut late = dispatch("jrun-child", true);
    late.queued = true;
    late.submitted_at = Utc::now();
    state.record_child_dispatch(late);

    assert_eq!(state.open_child_dispatches().count(), 0);
    assert_eq!(state.child_dispatches.len(), 1);
    assert_eq!(
        state.child_dispatches[0], closed,
        "phase, status, error, cancellation, and submitted_at must all survive"
    );
}

/// A persisted run state written before the checkpoint outcome was typed
/// holds it as the string `resume`, `settled: …` or `escalated: …`. Loading
/// that old shape through `PipelineState` (the persisted run-state boundary)
/// yields the enum, its display text reproduces the legacy string, new
/// writes use the tagged form, and an unknown legacy string is refused.
#[test]
fn legacy_string_checkpoint_outcomes_load_as_the_typed_enum() {
    for (legacy, expected) in [
        ("resume", FinalRecoveryCheckpointOutcome::Resume),
        (
            "settled: archived",
            FinalRecoveryCheckpointOutcome::Settled {
                detail: "archived".to_string(),
            },
        ),
        (
            "escalated: blocked for a human: grant access",
            FinalRecoveryCheckpointOutcome::Escalated {
                detail: "blocked for a human: grant access".to_string(),
            },
        ),
    ] {
        let mut state = state();
        state.final_recovery = Some(FinalRecoveryCheckpoint {
            key: FinalRecoveryKey {
                run_id: "jrun-parent".to_string(),
                attempt: 1,
            },
            failed_step_id: "implement".to_string(),
            task_id: "T-1".to_string(),
            observed: None,
            base_ref: Some("main".to_string()),
            admitted_at: Utc::now(),
            decision: None,
            fault: Default::default(),
            repair_commit: None,
            resume_context: None,
            outcome: Some(expected.clone()),
        });
        let mut stored = serde_json::to_value(&state).unwrap();
        assert!(
            stored["final_recovery"]["outcome"].is_object(),
            "{legacy}: new writes use the tagged form"
        );
        stored["final_recovery"]["outcome"] = serde_json::json!(legacy);

        let loaded: PipelineState = serde_json::from_value(stored).unwrap();
        let outcome = loaded.final_recovery.unwrap().outcome.unwrap();
        assert_eq!(outcome, expected, "{legacy}");
        assert_eq!(outcome.to_string(), legacy, "{legacy}");
    }

    let mut state = state();
    state.final_recovery = Some(FinalRecoveryCheckpoint {
        key: FinalRecoveryKey {
            run_id: "jrun-parent".to_string(),
            attempt: 1,
        },
        failed_step_id: "implement".to_string(),
        task_id: "T-1".to_string(),
        observed: None,
        base_ref: None,
        admitted_at: Utc::now(),
        decision: None,
        fault: Default::default(),
        repair_commit: None,
        resume_context: None,
        outcome: Some(FinalRecoveryCheckpointOutcome::Resume),
    });
    let mut stored = serde_json::to_value(&state).unwrap();
    stored["final_recovery"]["outcome"] = serde_json::json!("requeued");
    assert!(
        serde_json::from_value::<PipelineState>(stored).is_err(),
        "a legacy outcome in none of the three forms is refused, not defaulted"
    );
}

/// Captured with PipelineState's derived serializer before the fields were
/// grouped. This guards the persisted file contract, including key order and
/// omission of empty records, through the public type boundary.
#[test]
fn pre_grouping_state_files_keep_their_exact_bytes() {
    for (name, bytes) in [
        (
            "sparse",
            include_str!("fixtures/pipeline-sparse-before-grouping.json"),
        ),
        (
            "populated",
            include_str!("fixtures/pipeline-populated-before-grouping.json"),
        ),
        (
            "populated-with-forecast",
            include_str!("fixtures/pipeline-populated-with-forecast.json"),
        ),
    ] {
        let state: PipelineState = serde_json::from_str(bytes).unwrap();
        assert!(
            state.steering_watermarks.is_empty(),
            "{name}: a state written before mid-run steering holds no watermark"
        );
        if name == "sparse" {
            assert_eq!(state.pull_drain, PullDrainState::default());
        } else {
            assert_eq!(state.effective_max_active_leaf_runs(2), 3);
            assert_eq!(state.drain_worker_limit_revision(), 1);
            assert!(state.admissions_stopped());
            assert!(state.drain_cancelling());
            assert_eq!(state.pull_drain.pull_auth_recovery.len(), 1);
            assert_eq!(state.pull_drain.forge_hold.as_ref().unwrap().attempts, 2);
            assert!(state.pull_drain.forge_hold_expired_at.is_some());
        }
        if name == "populated-with-forecast" {
            assert!(
                state
                    .pull_drain
                    .drain_last_forecast
                    .as_ref()
                    .unwrap()
                    .forecast_at
                    .is_some()
            );
        }
        assert_eq!(
            serde_json::to_string_pretty(&state).unwrap().as_bytes(),
            bytes.as_bytes(),
            "{name}: persisted names, order, values and omission rules must survive grouping"
        );
    }
}

#[test]
fn resident_checkpoint_refusal_fixture_keeps_exact_bytes_and_typed_code() {
    let bytes = include_str!("fixtures/pipeline-with-resident-checkpoint-refusal.json");
    let state: PipelineState = serde_json::from_str(bytes).unwrap();
    let refusal = state
        .resident_checkpoint_refusal
        .as_ref()
        .expect("fixture must carry resident_checkpoint_refusal");
    assert_eq!(refusal.cycle, "cycle-2026-12-11-01");
    assert_eq!(
        refusal.code,
        ResidentCheckpointRefusalCode::ResidentRecordInvalid
    );
    assert_eq!(refusal.code.as_str(), "resident_record_invalid");
    assert_eq!(refusal.code.to_string(), "resident_record_invalid");
    assert_eq!(refusal.field.as_deref(), Some("decisions.p_wrong"));
    assert_eq!(
        refusal.message,
        "resident_record_invalid: unsupported `decisions.p_wrong`: certain"
    );
    assert_eq!(
        serde_json::to_string_pretty(&state).unwrap().as_bytes(),
        bytes.as_bytes(),
        "persisted PipelineState JSON for ResidentCheckpointRefusal must be byte-identical"
    );

    for (code, wire) in [
        (
            ResidentCheckpointRefusalCode::ResidentRecordInvalid,
            "resident_record_invalid",
        ),
        (
            ResidentCheckpointRefusalCode::ResidentRecordRedactionRefused,
            "resident_record_redaction_refused",
        ),
        (
            ResidentCheckpointRefusalCode::ResidentCheckpointInvalid,
            "resident_checkpoint_invalid",
        ),
    ] {
        assert_eq!(code.as_str(), wire);
        assert_eq!(code.to_string(), wire);
        let mut s = state.clone();
        s.resident_checkpoint_refusal = Some(ResidentCheckpointRefusal {
            cycle: "cycle-2".into(),
            code,
            field: None,
            message: "refused".into(),
        });
        let value = serde_json::to_value(&s).unwrap();
        assert_eq!(value["resident_checkpoint_refusal"]["code"], wire);
        assert!(value["resident_checkpoint_refusal"].get("field").is_none());
        let round_trip: PipelineState = serde_json::from_value(value).unwrap();
        assert_eq!(round_trip.resident_checkpoint_refusal.unwrap().code, code);
    }

    let mut bad = serde_json::to_value(&state).unwrap();
    bad["resident_checkpoint_refusal"]["code"] = serde_json::json!("unknown_refusal_code");
    assert!(
        serde_json::from_value::<PipelineState>(bad).is_err(),
        "unknown refusal code must fail deserialization"
    );
}

#[test]
fn resident_comment_error_carries_structured_field_metadata() {
    let base_checkpoint = || {
        serde_json::json!({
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
            "notes": "short delta",
            "next_wake": {
                "reason": "heartbeat",
                "not_before": "2030-01-01T00:00:00Z"
            },
            "continuity": "off",
            "outcome": "idle",
            "probe": false
        })
    };

    // parse_for_write checks
    let mut bad_notes = base_checkpoint();
    bad_notes["notes"] = serde_json::json!("x".repeat(601));
    let err = ResidentComment::parse_for_write(&bad_notes.to_string()).unwrap_err();
    assert_eq!(err.field(), Some("notes"));
    assert!(err.to_string().starts_with("resident_record_invalid: "));

    let mut reserved_outcome = base_checkpoint();
    reserved_outcome["outcome"] = serde_json::json!("unchanged");
    let err = ResidentComment::parse_for_write(&reserved_outcome.to_string()).unwrap_err();
    assert_eq!(err.field(), Some("outcome"));

    // size bound
    let oversized = " ".repeat(64 * 1024 + 1);
    let err = ResidentComment::parse_for_write(&oversized).unwrap_err();
    assert_eq!(err.field(), Some("record"));
    assert_eq!(
        err.to_string(),
        "resident_record_invalid: record exceeds 64 KiB"
    );

    // schema and mandate
    let mut bad_schema = base_checkpoint();
    bad_schema["schema"] = serde_json::json!(2);
    assert_eq!(
        ResidentComment::parse(&bad_schema.to_string())
            .unwrap_err()
            .field(),
        Some("schema")
    );

    let mut bad_mandate = base_checkpoint();
    bad_mandate["mandate"] = serde_json::json!("not-a-task");
    assert_eq!(
        ResidentComment::parse(&bad_mandate.to_string())
            .unwrap_err()
            .field(),
        Some("mandate")
    );

    // wake, recovery_of, actions, decisions
    let mut empty_reasons = base_checkpoint();
    empty_reasons["wake"]["reasons"] = serde_json::json!([]);
    assert_eq!(
        ResidentComment::parse(&empty_reasons.to_string())
            .unwrap_err()
            .field(),
        Some("wake.reasons")
    );

    let mut bad_digest = base_checkpoint();
    bad_digest["wake"]["digest"] = serde_json::json!("sha256:nothex");
    assert_eq!(
        ResidentComment::parse(&bad_digest.to_string())
            .unwrap_err()
            .field(),
        Some("wake.digest")
    );

    let mut self_recovery = base_checkpoint();
    self_recovery["recovery_of"] = serde_json::json!("cycle-1");
    assert_eq!(
        ResidentComment::parse(&self_recovery.to_string())
            .unwrap_err()
            .field(),
        Some("recovery_of")
    );

    let mut bad_action_key = base_checkpoint();
    bad_action_key["actions"] = serde_json::json!([{
        "key": "bad-key",
        "kind": "orbit.task.update",
        "subject": "ORB-12345",
        "result": "ok",
        "ref": null
    }]);
    assert_eq!(
        ResidentComment::parse(&bad_action_key.to_string())
            .unwrap_err()
            .field(),
        Some("actions")
    );

    let mut dup_deferral = base_checkpoint();
    dup_deferral["actions"] = serde_json::json!([
        {
            "key": "resident:ORB-12345:cycle-1:1",
            "kind": SHORTFALL_DEFERRAL_ACTION_KIND,
            "subject": "ORB-99999",
            "result": "ok",
            "ref": "waiting"
        },
        {
            "key": "resident:ORB-12345:cycle-1:2",
            "kind": SHORTFALL_DEFERRAL_ACTION_KIND,
            "subject": "ORB-99999",
            "result": "ok",
            "ref": "still waiting"
        }
    ]);
    assert_eq!(
        ResidentComment::parse(&dup_deferral.to_string())
            .unwrap_err()
            .field(),
        Some("actions.subject")
    );

    let mut dup_decision = base_checkpoint();
    dup_decision["decisions"] = serde_json::json!([
        {
            "id": "d1",
            "summary": "one",
            "class": "routine",
            "reversible": true,
            "p_wrong": "low",
            "rework_units": 0,
            "precedent": null
        },
        {
            "id": "d1",
            "summary": "two",
            "class": "routine",
            "reversible": true,
            "p_wrong": "low",
            "rework_units": 0,
            "precedent": null
        }
    ]);
    assert_eq!(
        ResidentComment::parse(&dup_decision.to_string())
            .unwrap_err()
            .field(),
        Some("decisions")
    );

    let mut bad_p_wrong = base_checkpoint();
    bad_p_wrong["decisions"] = serde_json::json!([{
        "id": "d1",
        "summary": "one",
        "class": "routine",
        "reversible": true,
        "p_wrong": "certain",
        "rework_units": 0,
        "precedent": null
    }]);
    assert_eq!(
        ResidentComment::parse(&bad_p_wrong.to_string())
            .unwrap_err()
            .field(),
        Some("decisions.p_wrong")
    );
}

#[test]
fn published_through_pipeline_checks_push_and_pr_open_only() {
    let mut empty = state();
    assert!(!empty.published_through_pipeline());

    empty.pipeline = serde_json::json!({
        "commit": { "head_sha": "abc" },
        "landing_push": { "phase": "push" },
        "push": null,
        "pr_open": null
    });
    assert!(!empty.published_through_pipeline());

    let mut pushed = state();
    pushed.record_pipeline_output("push", serde_json::json!({ "phase": "push" }));
    assert!(pushed.published_through_pipeline());

    let mut opened = state();
    opened.record_pipeline_output("pr_open", serde_json::json!({ "pr_number": "17" }));
    assert!(opened.published_through_pipeline());
}

#[test]
fn failure_handoff_decision_predicates_partition_kept_and_blocked_pr_outcomes() {
    let all = [
        FailureHandoffDecision::BlockedByAgent,
        FailureHandoffDecision::HeldOwnerSignoff,
        FailureHandoffDecision::BlockedValidationEnvironment,
        FailureHandoffDecision::HeldProviderFailure,
        FailureHandoffDecision::HeldUpgradePending,
        FailureHandoffDecision::HeldChildTimeout,
        FailureHandoffDecision::HeldBaselineRed,
        FailureHandoffDecision::LandingReviewFailure,
        FailureHandoffDecision::ReviewCompletionFailure,
        FailureHandoffDecision::ForeignRebaseRefused,
        FailureHandoffDecision::AwaitingReviewEvidence,
        FailureHandoffDecision::BlockedReviewGate,
        FailureHandoffDecision::IncompleteReviewTimeout,
        FailureHandoffDecision::ReviewRepairAfterMerge,
        FailureHandoffDecision::NoCandidate,
        FailureHandoffDecision::BlockedConflictPr,
        FailureHandoffDecision::BlockedFailurePr,
        FailureHandoffDecision::BlockedPrRefused,
        FailureHandoffDecision::BlockedAdoptionConflict,
    ];
    for decision in all {
        let output = serde_json::json!({ "decision": decision.as_str() });
        assert_eq!(FailureHandoffDecision::from_output(&output), Some(decision));
        assert_eq!(
            decision.keeps_pipeline_publication(),
            matches!(
                decision,
                FailureHandoffDecision::ReviewCompletionFailure
                    | FailureHandoffDecision::LandingReviewFailure
            )
        );
        assert_eq!(
            decision.is_blocked_pull_request(),
            matches!(
                decision,
                FailureHandoffDecision::BlockedFailurePr
                    | FailureHandoffDecision::BlockedConflictPr
            )
        );
    }
    assert_eq!(
        FailureHandoffDecision::from_output(&serde_json::json!({})),
        None
    );
    assert_eq!(
        FailureHandoffDecision::from_output(&serde_json::json!({ "decision": "unknown" })),
        None
    );
}

/// A state with all seven step collections and a `pipeline` entry filled for
/// steps 0 to 3, named `s0` to `s3`.
fn four_recorded_steps() -> PipelineState {
    let mut state = state();
    for index in 0..4u32 {
        let entry = serde_json::json!({ "step": index });
        state.step_states.insert(index, JobRunState::Success);
        state.step_outputs.insert(index, entry.clone());
        state.skipped_steps.insert(index);
        state
            .compound_outputs
            .insert(index, [("nested".to_string(), entry.clone())].into());
        state.script_output_sets.insert(index, Default::default());
        state.pipeline_patches.insert(index, entry.clone());
        state
            .step_output_pointers
            .insert(index, format!("/s{index}"));
        state.pipeline[format!("s{index}")] = entry;
    }
    state
}

/// The step indices left in each collection, in declaration order: states,
/// outputs, skip marks, nested outputs, script outputs, patches, pointers and
/// `pipeline` entries.
fn remaining_steps(state: &PipelineState) -> [Vec<u32>; 8] {
    [
        state.step_states.keys().copied().collect(),
        state.step_outputs.keys().copied().collect(),
        state.skipped_steps.iter().copied().collect(),
        state.compound_outputs.keys().copied().collect(),
        state.script_output_sets.keys().copied().collect(),
        state.pipeline_patches.keys().copied().collect(),
        state.step_output_pointers.keys().copied().collect(),
        (0..4)
            .filter(|index| state.pipeline.get(format!("s{index}")).is_some())
            .collect(),
    ]
}

#[test]
fn each_rewind_drops_exactly_its_own_collections() {
    let all = vec![0, 1, 2, 3];
    let before = vec![0];

    let mut recovered = four_recorded_steps();
    recovered.rewind_for_final_recovery(1, &[2]);
    let kept = vec![0, 2];
    assert_eq!(
        remaining_steps(&recovered),
        [
            kept.clone(),
            kept.clone(),
            kept,
            before.clone(),
            before.clone(),
            all.clone(),
            all.clone(),
            all,
        ],
        "a preserved step keeps its state, output and skip mark only"
    );

    let mut repaired = four_recorded_steps();
    repaired.rewind_for_completion_repair(1, &["s0", "s1", "s2", "s3"]);
    assert_eq!(remaining_steps(&repaired), [(); 8].map(|()| before.clone()));
}

#[test]
fn pr_open_graphql_quota_hold_round_trips_and_computes_reset_at() {
    use orbit_types::workflow::PrOpenGraphqlQuotaHold;

    let held_at = chrono::DateTime::parse_from_rfc3339("2026-12-28T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let hold = PrOpenGraphqlQuotaHold {
        reset_epoch_seconds: 1_798_462_800,
        held_at,
        delivery_task_ids: vec!["ORB-1".to_string()],
    };
    assert_eq!(
        hold.reset_at(),
        chrono::DateTime::from_timestamp(1_798_462_800, 0)
    );

    let mut pipeline = state();
    pipeline.pull_drain.pr_open_graphql_quota_hold = Some(hold.clone());
    let serialized = serde_json::to_value(&pipeline).unwrap();
    assert_eq!(
        serialized["pr_open_graphql_quota_hold"]["reset_epoch_seconds"],
        1_798_462_800u64
    );
    assert_eq!(
        serialized["pr_open_graphql_quota_hold"]["delivery_task_ids"],
        serde_json::json!(["ORB-1"])
    );
    let round_trip: PipelineState = serde_json::from_value(serialized).unwrap();
    assert_eq!(
        round_trip.pull_drain.pr_open_graphql_quota_hold.as_ref(),
        Some(&hold)
    );

    let out_of_range = PrOpenGraphqlQuotaHold {
        reset_epoch_seconds: u64::MAX,
        held_at,
        delivery_task_ids: Vec::new(),
    };
    assert_eq!(out_of_range.reset_at(), None);
}
