//! Identify the interrupted reviewer from the stopped run's pipeline alone.

use orbit_types::workflow::ReviewGateAdmissionOutput;
use serde_json::Value;

/// Each review gate's admission, reviewer and settlement steps, in pipeline
/// order. A review is in flight between an admission that applied and its
/// settlement.
const REVIEW_GATES: [(&str, &str, &str); 4] = [
    ("review_gate_admit", "review", "review_gate_settle"),
    (
        "landing_review_gate_admit",
        "landing_review",
        "landing_review_gate_settle",
    ),
    ("re_review_gate_admit", "re_review", "re_review_gate_settle"),
    (
        "re_review_gate_admit_2",
        "re_review_2",
        "re_review_gate_settle_2",
    ),
];

/// A review gate a run stopped inside: admitted, not settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewInFlight {
    /// The reviewer step.
    pub step_id: String,
    /// The attempt its admission reserved.
    pub attempt_id: String,
    /// The admitted reviewer as `provider / model`, which authors the repair
    /// commit; Orbit authors it when the admission named none.
    pub reviewer_model: Option<String>,
}

impl ReviewInFlight {
    /// A malformed admission cannot authorize preservation. A settled
    /// gate never contributes a reviewer, even if it has an admission.
    pub(in crate::executor::automation::vcs) fn latest(pipeline: &Value) -> Option<Self> {
        let step = |id: &str| pipeline.get(id).filter(|output| !output.is_null());
        REVIEW_GATES
            .iter()
            .rev()
            .find_map(|(admit, review, settle)| {
                if step(settle).is_some() {
                    return None;
                }
                let output = ReviewGateAdmissionOutput::from_value(step(admit)?).ok()?;
                let admitted = output.admitted()?;
                let attempt_id = admitted.attempt_id.trim();
                (!attempt_id.is_empty()).then(|| Self {
                    step_id: (*review).to_string(),
                    attempt_id: attempt_id.to_string(),
                    reviewer_model: admitted.reviewer.model_label(),
                })
            })
    }
}
