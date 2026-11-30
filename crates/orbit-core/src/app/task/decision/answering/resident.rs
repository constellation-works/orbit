//! Which final-recovery triage requests a resident cycle may answer.
//!
//! A mandate granted `answer_triage` may answer a block-triage request that
//! final recovery raised when it carries no human action, it and every answer
//! are low risk, no answer archives, rejects or lands the task, and the cycle
//! picks the request's recommended answer. The answer goes through the same
//! apply step as a human's, under the task's write lock, and its record names
//! the resident: the run's agent identity answers, and the provenance is the
//! cycle's ledger key.

use orbit_types::task::{DecisionAction, DecisionGate, DecisionRequest, DecisionRiskTier};

/// The mechanism final recovery raises its triage requests under.
const FINAL_RECOVERY_RAISER: &str = "final_recovery";

fn low_risk(risk: DecisionRiskTier) -> bool {
    matches!(
        risk,
        DecisionRiskTier::Routine | DecisionRiskTier::Reversible
    )
}

/// Why a resident may not settle `request` without the operator, or `None`
/// when it is a final-recovery triage request with no human action whose
/// every answer is low risk and none archives, rejects or lands the task.
/// Resident delivery recovery also proceeds past exactly these requests.
pub(crate) fn resident_triage_refusal(request: &DecisionRequest) -> Option<&'static str> {
    if request.gate != DecisionGate::BlockTriage || request.raised_by != FINAL_RECOVERY_RAISER {
        return Some("was not raised by final recovery");
    }
    if request.human_action.is_some() {
        return Some("asks for a human action");
    }
    if request.answers.is_empty() {
        return Some("offers no answer");
    }
    if !low_risk(request.risk_tier)
        || !request
            .answers
            .iter()
            .all(|answer| low_risk(answer.risk_tier))
    {
        return Some("carries an answer that is not low risk and reversible");
    }
    if request.answers.iter().any(|answer| {
        matches!(
            answer
                .option
                .as_ref()
                .and_then(|option| option.action.as_ref()),
            Some(DecisionAction::Archive | DecisionAction::Reject | DecisionAction::Land)
        )
    }) {
        return Some("offers an answer that archives, rejects or lands the task");
    }
    None
}
