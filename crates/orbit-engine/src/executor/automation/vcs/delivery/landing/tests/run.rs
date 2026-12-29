//! An escaping completion deadline holds unless an intent or unknown write stands.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::handoff::{
    HandoffCandidate, HandoffDelivery, LandingWaitGate, OwnerLandingRefusal,
};
use orbit_types::workflow::{
    DeliveryRefusal, PR_BASE_UPDATE_RESERVED_EVENT, PrBaseUpdateReservation,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::context::{HandoffLandingContext, HandoffLandingStep, HandoffLandingUpdate};
use crate::executor::automation::vcs::delivery::landing::run::{
    LandingPass, handoff_land, settle_failure,
};
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::operations::completion_deadline::with_prerequisite_clock;
use crate::impl_test_host;

#[derive(Default)]
struct RecordingHost {
    updates: Mutex<Vec<HandoffLandingUpdate>>,
    history: Vec<TaskHistoryEntry>,
    /// A clock to move forward when the history is read.
    clock_on_history: Option<(Arc<AtomicU64>, u64)>,
}

impl_test_host! {
    impl HostEnvironment for RecordingHost {
        fn run_private_vcs_operation(
            &self,
            operation: &str,
            _input: Value,
        ) -> Result<Value, OrbitError> {
            assert_eq!(operation, operations::PR_STATUS);
            Ok(json!({
                "pull_request": {
                    "number": 42,
                    "state": "OPEN",
                    "headRefOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "headRefName": "task/example",
                    "baseRefName": "agent-main",
                    "mergeStateStatus": "CLEAN",
                    "reviewDecision": "APPROVED",
                    "statusCheckRollup": []
                }
            }))
        }
    }
}

impl_test_host! { impl RuntimeHostRunSettings for RecordingHost {} }

impl_test_host! {
    impl RunLifecycle for RecordingHost {
        fn get_task_history(&self, _task_id: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
            if let Some((clock, to)) = &self.clock_on_history {
                clock.store(*to, Ordering::SeqCst);
            }
            Ok(self.history.clone())
        }
    }
}

impl_test_host! {
    impl ReviewGate for RecordingHost {
        fn handoff_landing_context(
            &self,
            _handoff_id: &str,
        ) -> Result<HandoffLandingContext, OrbitError> {
            Ok(context(None))
        }

        fn record_handoff_landing(
            &self,
            update: &HandoffLandingUpdate,
        ) -> Result<(), OrbitError> {
            self.updates
                .lock()
                .expect("updates lock")
                .push(update.clone());
            Ok(())
        }
    }
}

fn context(unresolved_merge_intent: Option<String>) -> HandoffLandingContext {
    HandoffLandingContext {
        operator_approved: false,
        handoff_id: "handoff-1".into(),
        task_id: "ORB-1".into(),
        claim_id: "claim-1".into(),
        producing_run_id: "run-1".into(),
        candidate: HandoffCandidate {
            repository: "owner/repo".into(),
            source_branch: "task/example".into(),
            base_branch: "agent-main".into(),
            landing_branch: "agent-main".into(),
            candidate: SourceRevision {
                commit: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                tree: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
            },
            base: SourceRevision {
                commit: "cccccccccccccccccccccccccccccccccccccccc".into(),
                tree: "dddddddddddddddddddddddddddddddddddddddd".into(),
            },
            delivery: HandoffDelivery::PullRequest { number: 42 },
        },
        security_state_review_required: false,
        unresolved_merge_intent,
        workspace_path: PathBuf::from("/not-a-checkout"),
        owed_hosted_checks: Vec::new(),
        automatic_repair_spent: false,
        automatic_retries_spent: false,
        owner_distributed_completion_done: false,
        earlier_recorded_pull_requests: Vec::new(),
    }
}

fn expired() -> OrbitError {
    OrbitError::DeliveryRefused {
        cause: None,
        refusal: DeliveryRefusal::CompletionBudgetExpired,
        message: "workflow prerequisite evidence is unavailable (completion deadline expired)"
            .into(),
    }
}

#[test]
fn completion_budget_expired_holds_without_intent_and_keeps_failure_with_intent_or_unknown_write() {
    let clean_host = RecordingHost::default();
    let clean_pass = LandingPass::new(context(None), json!({}));
    let held = settle_failure(&clean_host, &clean_pass, 1, expired());
    assert!(
        matches!(
            held,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                ..
            }
        ),
        "expected ForgeObservationUnavailable hold, got {held:?}"
    );
    assert!(clean_pass.settled.get());
    let updates = clean_host.updates.lock().expect("updates lock");
    assert_eq!(updates.len(), 1);
    assert_eq!(
        updates[0].step,
        HandoffLandingStep::Stop { repairable: false }
    );
    let refusal: OwnerLandingRefusal =
        serde_json::from_str(&updates[0].evidence).expect("decode landing refusal");
    assert_eq!(
        refusal.waiting_gate,
        Some(LandingWaitGate::ForgeObservationUnavailable)
    );
    assert_eq!(refusal.observation["completion_budget_expired"], true);

    let intent_host = RecordingHost::default();
    let intent_pass = LandingPass::new(context(Some("intent-1".into())), json!({}));
    let untouched = settle_failure(&intent_host, &intent_pass, 1, expired());
    assert!(
        matches!(
            untouched,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::CompletionBudgetExpired,
                ..
            }
        ),
        "open intent must keep original error, got {untouched:?}"
    );
    assert!(!intent_pass.settled.get());
    assert!(intent_host.updates.lock().expect("updates lock").is_empty());

    let unknown_host = RecordingHost::default();
    let unknown_pass = LandingPass::new(context(None), json!({}));
    unknown_pass.record_unknown_write();
    let stopped = settle_failure(&unknown_host, &unknown_pass, 1, expired());
    assert!(
        matches!(stopped, OrbitError::Execution(_)),
        "unknown write must keep record_stop failure path, got {stopped:?}"
    );
    assert!(unknown_pass.settled.get());
    let unknown_updates = unknown_host.updates.lock().expect("updates lock");
    assert_eq!(unknown_updates.len(), 1);
    assert_eq!(
        unknown_updates[0].step,
        HandoffLandingStep::Stop { repairable: false }
    );
    assert!(
        serde_json::from_str::<Value>(&unknown_updates[0].evidence)
            .expect("decode stop evidence")
            .is_string(),
        "record_stop stores plain string evidence"
    );

    // Through `handoff_land` -> `LandingPoll::refresh_base`: an expired
    // non-skipped base-update reservation holds as `CompletionBudgetExpired`
    // with no waiting gate, naming the expired reservation instead of waking
    // the owner waiting-gate sweep.
    let reservation = PrBaseUpdateReservation {
        execution: "handoff-0".into(),
        repository: "owner/repo".into(),
        pr_number: "42".into(),
        head_sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        head_branch: "task/example".into(),
        base_branch: "agent-main".into(),
        base_sha: "cccccccccccccccccccccccccccccccccccccccc".into(),
        deadline_ms: 1,
        evidence: json!({ "cause": "absent_emission" }),
    };
    let refresh_host = RecordingHost {
        updates: Mutex::default(),
        history: vec![TaskHistoryEntry {
            actor: None,
            at: Utc::now(),
            by: "system".into(),
            event: PR_BASE_UPDATE_RESERVED_EVENT.into(),
            note: Some(serde_json::to_string(&reservation).expect("serialize reservation")),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: None,
            surface: None,
            caller: None,
        }],
        ..RecordingHost::default()
    };
    let propagated = handoff_land(
        &refresh_host,
        &json!({
            "handoff_id": "handoff-1",
            "max_wait_seconds": 30,
            "poll_interval_seconds": 5,
        }),
    )
    .expect_err("refresh_base expired reservation holds");
    assert!(
        matches!(
            propagated,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::CompletionBudgetExpired,
                ..
            }
        ),
        "refresh_base expired reservation must hold as CompletionBudgetExpired, got {propagated:?}"
    );
    let refresh_updates = refresh_host.updates.lock().expect("updates lock");
    assert_eq!(refresh_updates.len(), 1);
    assert_eq!(
        refresh_updates[0].step,
        HandoffLandingStep::Stop { repairable: false }
    );
    let refresh_refusal: OwnerLandingRefusal =
        serde_json::from_str(&refresh_updates[0].evidence).expect("decode landing refusal");
    assert_eq!(refresh_refusal.waiting_gate, None);
    assert_eq!(
        refresh_refusal.observation["base_update_reservation_expired"],
        true
    );
    assert_eq!(refresh_refusal.observation["reservation_deadline_ms"], 1);
    assert_eq!(
        refresh_refusal.observation["reservation_cause"],
        "absent_emission"
    );
    assert!(
        refresh_refusal
            .reason
            .value
            .contains("persisted base-update reservation")
            && refresh_refusal
                .reason
                .value
                .contains("will not retry automatically"),
        "expected expired-reservation guidance, got: {}",
        refresh_refusal.reason.value
    );
}

/// A reservation that is still running does not turn a spent attempt into an
/// expired reservation: the stop stays behind the forge gate and is retried.
#[test]
fn a_spent_attempt_with_a_live_reservation_stays_retryable() {
    const NOW_MS: u64 = 1_800_000_000_000;
    let reservation = PrBaseUpdateReservation {
        execution: "handoff-0".into(),
        repository: "owner/repo".into(),
        pr_number: "42".into(),
        head_sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        head_branch: "task/example".into(),
        base_branch: "agent-main".into(),
        base_sha: "cccccccccccccccccccccccccccccccccccccccc".into(),
        deadline_ms: NOW_MS + 3_600_000,
        evidence: json!({ "cause": "absent_emission" }),
    };
    let clock = Arc::new(AtomicU64::new(NOW_MS));
    let host = RecordingHost {
        history: vec![TaskHistoryEntry {
            actor: None,
            at: Utc::now(),
            by: "system".into(),
            event: PR_BASE_UPDATE_RESERVED_EVENT.into(),
            note: Some(serde_json::to_string(&reservation).expect("serialize reservation")),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: None,
            surface: None,
            caller: None,
        }],
        // Past the attempt's 30 seconds, well inside the reservation.
        clock_on_history: Some((Arc::clone(&clock), NOW_MS + 60_000)),
        ..RecordingHost::default()
    };
    let input = json!({
        "handoff_id": "handoff-1",
        "max_wait_seconds": 30,
        "poll_interval_seconds": 5,
    });
    let held = with_prerequisite_clock(
        move || clock.load(Ordering::SeqCst),
        |_, _| {},
        || handoff_land(&host, &input),
    )
    .expect_err("a spent attempt holds");
    assert!(
        matches!(
            held,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                ..
            }
        ),
        "{held:?}"
    );
    let updates = host.updates.lock().expect("updates lock");
    let refusal: OwnerLandingRefusal =
        serde_json::from_str(&updates[0].evidence).expect("decode landing refusal");
    assert_eq!(
        refusal.waiting_gate,
        Some(LandingWaitGate::ForgeObservationUnavailable)
    );
    assert_eq!(refusal.observation["completion_budget_expired"], true);
}
