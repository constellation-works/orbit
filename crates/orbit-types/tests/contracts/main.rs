//! Pure domain contracts exercised through the exported types API.
//!
//! Plugin, task, tool and workflow cases share one binary to pay one link cost;
//! workspace publication, digest and deferred-sandbox cases are included below.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod plugin;
mod run_binding;
mod session;
mod task;
mod tool;
mod workflow;

// Workspace publication, digest and deferred-sandbox cases join this
// binary. Their test paths are unchanged; only the Cargo target name is.
use orbit_types::identity::lower_hex;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::telemetry::incident::{FailureClass, classify_failure};
use orbit_types::workflow::BUBBLEWRAP_DEFERRAL_PREFIX;
use orbit_types::workflow::BUBBLEWRAP_NAMESPACE_PROBE;
use orbit_types::workflow::BUBBLEWRAP_NAMESPACE_REFUSAL;
use orbit_types::workflow::DeferralLane;
use orbit_types::workflow::DeferredSandboxValidation;
use orbit_types::workflow::EvidenceHostOs;
use orbit_types::workflow::HostValidationGates;
use orbit_types::workflow::NamespaceProbe;
use orbit_types::workflow::PS_DENIED_DEFERRAL_PREFIX;
use orbit_types::workflow::PS_EXEC_PROBE;
use orbit_types::workflow::SEATBELT_APPLY_PROBE;
use orbit_types::workflow::SEATBELT_DEFERRAL_PREFIX;
use orbit_types::workflow::ValidationGateSource;
use orbit_types::workflow::ValidationGates;
use orbit_types::workflow::deferral_handoff;
use orbit_types::workspace::WorkspacePublicationBinding;
use orbit_types::workspace::git_remote_identity;
use orbit_types::workspace::git_remote_network_host;
use orbit_types::workspace::redact_git_remote;
use orbit_types::workspace::validate_publication_remote;
use orbit_types::workspace::validate_source_repository_fingerprint;
use serde_json::Value;
use serde_json::json;
use sha2::Digest;
use sha2::Sha256;

include!("deferred_sandbox.rs");

include!("digest.rs");

include!("workspace.rs");

#[test]
fn conformance_case_names_do_not_classify_failures() {
    for label in [
        "ordinary",
        "missing input returns not found",
        "permission denied",
        "[provider_limit]",
    ] {
        let message = format!("1 of 1 conformance test(s) failed against Orbit 1.0: {label}");
        assert_eq!(
            classify_failure("plugin test", AuditEventStatus::Failure, Some(&message)),
            FailureClass::Unexpected
        );
    }
    assert_eq!(
        classify_failure(
            "plugin test",
            AuditEventStatus::Failure,
            Some("plugin not found")
        ),
        FailureClass::Expected
    );
    assert_eq!(
        classify_failure(
            "plugin test",
            AuditEventStatus::Failure,
            Some("[provider_limit] retry later")
        ),
        FailureClass::Deferred
    );
}

#[test]
fn delivery_decisions_are_expected_but_faults_remain_unexpected() {
    let expected = [
        "deterministic action `review_gate_settle` refused: review_gate_blocked: verdict reject (findings); 1 finding(s) recorded",
        "deterministic action review_gate_settle refused: review_gate_blocked: verdict incomplete (missing evidence)",
        "deterministic action `pr_complete` refused: pr_complete: timed out after 3600s waiting for pull request #11877 to merge (budget 3600s); the task stays in review",
        "deterministic action `pr_complete` refused: delivery_evidence_stale: pull request #42 reports headRefOid 'reported' but this run published 'candidate'; completion delivers only the candidate it published, so the task stays in review",
        "deterministic action `pr_complete` refused: pr_complete: pull request #42 cannot be merged (the branch has merge conflicts); no authorized conflict repair is admitted, so the task stays in review",
        "deterministic action `pr_complete` refused: pr_complete: pull request #42 was closed without being merged; the task stays in review",
        "deterministic action `pr_complete` refused: pr_complete: pull request #42 head abc has no workflow run and no run of any required check 300s after its one check re-trigger; the task stays in review",
    ];
    let unexpected = [
        "deterministic action `pr_complete` refused: delivery_forge_observation_unavailable: forge read failed; the task stays in review",
        "deterministic action `pr_complete` refused: delivery_evidence_stale: pull request #42 did not report headRefOid; the task stays in review",
        "deterministic action `pr_complete` refused: delivery_evidence_stale: pull request #42 reports a contradictory merge state (merged and closed); completion needs an unambiguous merged state, so the task stays in review",
        "deterministic action `pr_complete` refused: delivery_evidence_stale: pull request #42 reports headRefOid 'reported' but this run published 'candidate'; completion could not verify whether this task stays in review",
        "deterministic action `pr_complete` refused: quota exhausted; the task stays in review",
        "deterministic action `pr_complete` failed: merge API returned 500; the task stays in review",
        "deterministic action `pr_complete` failed: executor crashed",
        "deterministic action `review_gate_settle` refused: review_gate_blocked: verdict rejected_by_executor",
        "deterministic action `other` refused: review_gate_blocked: verdict reject",
        "deterministic action `other` refused: delivery_evidence_stale: failed",
    ];
    for (messages, class) in [
        (expected.as_slice(), FailureClass::Expected),
        (unexpected.as_slice(), FailureClass::Unexpected),
    ] {
        for message in messages {
            assert_eq!(
                classify_failure(
                    "job run-pipeline-worker",
                    AuditEventStatus::Failure,
                    Some(message)
                ),
                class,
                "{message}"
            );
        }
    }
}

#[test]
fn historical_room_and_seat_still_deserialize_and_render() {
    let stored = json!({
        "actor_kind": "agent_session",
        "label": "claude",
        "session_id": "historical-session-1",
        "formation_room": "planning",
        "seat": "release-owner",
        "provider": "anthropic",
        "model": "claude-sonnet-5-5",
    });
    let actor: orbit_types::identity::RecordActor =
        serde_json::from_value(stored).expect("historical record stays readable");
    assert_eq!(actor.formation_room.as_deref(), Some("planning"));
    assert_eq!(actor.seat.as_deref(), Some("release-owner"));
    assert_eq!(actor.provider.as_deref(), Some("anthropic"));
    let rendered = actor.to_string();
    assert!(
        rendered.starts_with("planning / release-owner"),
        "historical room and seat render as `room / seat`: {rendered}"
    );
}
