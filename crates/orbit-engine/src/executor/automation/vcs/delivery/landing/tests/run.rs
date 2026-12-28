//! An escaping completion deadline holds unless an intent or unknown write stands.

use orbit_common::OrbitError;
use orbit_types::workflow::DeliveryRefusal;
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::handoff::{
    HandoffCandidate, HandoffDelivery, LandingWaitGate, OwnerLandingRefusal,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Mutex;

use crate::context::{HandoffLandingContext, HandoffLandingStep, HandoffLandingUpdate};
use crate::executor::automation::vcs::delivery::landing::run::{LandingPass, settle_failure};
use crate::impl_test_host;

#[derive(Default)]
struct RecordingHost {
    updates: Mutex<Vec<HandoffLandingUpdate>>,
}

impl_test_host! {
    impl ReviewGate for RecordingHost {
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
}
