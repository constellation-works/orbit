//! [ORB-10971] Child-dispatch bookkeeping on a run's pipeline state.

use chrono::Utc;
use orbit_types::workflow::{
    ChildCancellation, ChildCancellationPolicy, ChildDispatch, FailureHandoffDecision,
    FinalRecoveryCheckpoint, FinalRecoveryCheckpointOutcome, FinalRecoveryKey, PipelineState,
    PullDrainState,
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
