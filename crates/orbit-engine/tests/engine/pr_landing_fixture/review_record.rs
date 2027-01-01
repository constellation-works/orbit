//! Recorded review admissions and evidence holds the failure handoff reads.

use super::*;

/// A recorded admitted review gate's output for attempt `attempt_id` in lineage `lineage`, reviewed
/// by `codex / review-model`.
pub(super) fn admitted_review(attempt_id: &str, lineage: &str) -> Value {
    let zero = "0".repeat(40);
    serde_json::to_value(ReviewGateAdmissionOutput::Admitted(Box::new(
        ReviewGateAdmitted {
            decision: ReviewGateDecision::Admitted,
            held_attempt_id: None,
            first_task_id: TASK_ID.into(),
            attempt_id: attempt_id.into(),
            attempt_index: 1,
            lineage_key: lineage.into(),
            timing: ReviewTiming::BeforePr,
            timing_source: "workspace".into(),
            reviewer: ReviewGateReviewer {
                crew: "reviewers".into(),
                crew_source: "workspace".into(),
                provider: "codex".into(),
                model: "review-model".into(),
                reasoning_effort: None,
                eligible_pool: Vec::new(),
                auto_effort: None,
            },
            owed_evidence: Vec::new(),
            owner_owed_evidence: Vec::new(),
            host_validation: Vec::new(),
            base_sha: zero.clone(),
            base_tree: zero.clone(),
            head_sha: zero.clone(),
            head_tree: zero,
            implementation_commit_count: 1,
            task_meaning_digest: "digest".into(),
            task_selectors: BTreeMap::new(),
            evidence_carry: Value::Null,
            manifest_artifact: REVIEW_MANIFEST_ARTIFACT.into(),
            report_artifact: REVIEW_REPORT_ARTIFACT.into(),
            budget: ReviewBudget::default(),
            remaining: ReviewConsumption { seconds: 1800 },
            started_at: Utc::now(),
            selective_receipt: None,
        },
    )))
    .unwrap()
}

/// Seed the persisted evidence hold; provenance stays optional so the forged
/// agent-written artifact is still exercised independently of a system hold.
pub(super) fn write_evidence_hold(host: &DeliveryHost, hold: &Value) {
    let key = (TASK_ID.into(), "review-evidence-hold.json".into());
    locked(&host.artifacts).insert(key, serde_json::to_vec(hold).unwrap());
}

pub(super) fn seed_evidence_hold(
    fx: &Fixture,
    host: &DeliveryHost,
    attempt: &str,
    system: bool,
) -> Value {
    let hold = json!({
        "schema_version": 1, "attempt_id": attempt, "lineage_key": "lineage", "run_id": RUN_ID,
        "candidate": {"commit": fx.candidate, "tree": fx.git(&["rev-parse", "HEAD^{tree}"])},
        "task_meaning_digest": "meaning",
        "requirements": [{
            "kind": "native_os", "name": "macOS native",
            "command": "native run", "artifact": "macos.json",
        }],
    });
    write_evidence_hold(host, &hold);
    if system {
        let key = (TASK_ID.into(), "review-evidence-hold.json".into());
        locked(&host.artifact_creators).insert(key, "system".into());
    }
    hold
}

pub(super) fn awaiting_evidence_in(fx: &Fixture, msg: &str) -> Value {
    sync_handoff(
        fx,
        "review_gate_admit",
        ReviewGateRefusal::AwaitingEvidence.error_code(),
        msg,
    )
}
