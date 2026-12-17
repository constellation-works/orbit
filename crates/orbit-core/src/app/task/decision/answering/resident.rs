//! Which final-recovery triage requests a resident cycle may answer.
//!
//! A mandate granted `answer_triage` may answer a block-triage request that
//! final recovery raised when it carries no human action, its request-wide
//! risk tier and recommended answer's risk are `routine` or `reversible`, its
//! recommended answer does not archive, reject or land the task, and the cycle picks that
//! recommended answer. The request risk tier is the highest across offered
//! answers: a non-recommended archive option is reversible and may be offered,
//! but any higher-risk option keeps the request above the allowed tier. The
//! answer goes through the same apply step as a human's, under the task's write
//! lock, and its record names the resident: the run's agent identity answers,
//! and the provenance is the cycle's ledger key.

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
/// request risk tier and recommended answer's risk are `routine` or
/// `reversible`, and whose recommended answer does not archive, reject or land
/// the task. Resident delivery recovery also proceeds past exactly these
/// requests. The request risk tier is the highest risk across offered answers:
/// a non-recommended archive option is reversible and does not block either
/// path, while a higher-risk option does. The recommended answer still has to
/// pass its own action and risk guards.
pub(crate) fn resident_triage_refusal(request: &DecisionRequest) -> Option<String> {
    if request.gate != DecisionGate::BlockTriage || request.raised_by != FINAL_RECOVERY_RAISER {
        return Some("was not raised by final recovery".to_string());
    }
    if request.human_action.is_some() {
        return Some("asks for a human action".to_string());
    }
    if request.answers.is_empty() {
        return Some("offers no answer".to_string());
    }
    let Some(recommended_id) = request.recommended.as_deref() else {
        return Some("offers no recommended answer".to_string());
    };
    let Some(recommended) = request
        .answers
        .iter()
        .find(|answer| answer.id == recommended_id)
    else {
        return Some(format!(
            "recommended answer `{recommended_id}` names no offered answer"
        ));
    };
    if matches!(
        recommended
            .option
            .as_ref()
            .and_then(|option| option.action.as_ref()),
        Some(DecisionAction::Archive | DecisionAction::Reject | DecisionAction::Land)
    ) {
        return Some(format!(
            "recommended answer `{recommended_id}` archives, rejects or lands the task"
        ));
    }
    if !low_risk(request.risk_tier) {
        return Some("carries an answer that is not low risk and reversible".to_string());
    }
    if !low_risk(recommended.risk_tier) {
        return Some(format!(
            "recommended answer `{recommended_id}` is not low risk and reversible"
        ));
    }
    None
}
