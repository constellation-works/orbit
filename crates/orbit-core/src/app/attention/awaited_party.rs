//! Who each attention item waits for, from its kind and typed detail, never
//! from the words of a reason.
//!
//! An item waits for the operator when the act that settles it needs operator
//! authority, a decision for the operator is open on it, or a person must act
//! outside Orbit. It is held when someone holds it on purpose. Otherwise an
//! agent or Orbit settles it. What cannot be classified waits for the
//! operator: an item too many is seen, one too few is missed.
//!
//! Each kind has one rule, read for its items and for a gap in its source, so
//! a gap never names a narrower party than the items it could hide.

use orbit_common::governance::attention::host::host_unhealthy;
use orbit_tools::github_auth::refusal::{GithubRefusal, classify_github_refusal};
use orbit_types::record::NoticeKind;
use orbit_types::tool::{
    AttentionAwaits, AttentionDegraded, AttentionHealthCheck, AttentionItem, AttentionKind,
};
use orbit_types::workflow::DeliveryRefusal;
use serde_json::{Value, json};

use crate::app::run::ReviewHoldKind;
use crate::app::task::MergeSettlementRefusalCode;

/// The detail key set on an item carrying an open decision for the operator.
pub(super) const DECISION_AWAITS_OPERATOR: &str = "decision_awaits_operator";

/// The detail key naming the operator act a `settlement_refused` item waits on.
pub(super) const OPERATOR_ACT: &str = "operator_act";

/// How the items of one kind get their value.
enum Rule {
    /// Every item of the kind waits for this party.
    All(AttentionAwaits),
    /// The item's typed detail decides.
    ByDetail(fn(&Value) -> AttentionAwaits),
}

/// Whether a failing host check is a genuine sign-in failure that only a
/// person signing in can clear.
///
/// `env-pass-dropped` and `claude-worker-token` are credential-configuration
/// edits, not login prompts. `github-auth` requires a sign-in only when its
/// diagnostic reports a missing or refused credential (never for unverified
/// write permissions, permission refusals, or transient probe failures).
/// `provider-auth:<account>` rows report an active drain login failure; the
/// bare `provider-auth` row reports an inspection error.
pub(super) fn is_sign_in_check(check: &AttentionHealthCheck) -> bool {
    if check.check.starts_with("provider-auth:") {
        return true;
    }
    if check.check == "github-auth" {
        return github_auth_needs_sign_in(&check.message);
    }
    false
}

/// Whether a `github-auth` message reports a missing or rejected credential.
fn github_auth_needs_sign_in(message: &str) -> bool {
    classify_github_refusal(message) == Some(GithubRefusal::Credential)
        || message.to_ascii_lowercase().contains("credential refused")
}

/// Whether a failing host check is a credential or auth configuration warning
/// for the operator that is distinct from a sign-in prompt.
pub(super) fn is_credential_config_check(check: &str) -> bool {
    matches!(
        check,
        "env-pass-dropped" | "claude-worker-token" | "github-auth" | "provider-auth"
    ) || check.starts_with("provider-auth:")
}

/// Whether a failing host check leaves work standing until someone acts: every
/// error, the pull drain that ended on a protocol skew, and pull settlements
/// no timer delivers.
pub(super) fn check_stops_work(check: &str, status: &str) -> bool {
    status == "error" || matches!(check, "pull-protocol" | "pull-settlements")
}

/// Who `item` waits for.
pub(super) fn attention_awaits(item: &AttentionItem) -> AttentionAwaits {
    if item.detail[DECISION_AWAITS_OPERATOR] == true {
        return AttentionAwaits::Operator;
    }
    match rule(item.kind) {
        Rule::All(party) => party,
        Rule::ByDetail(by_detail) => by_detail(&item.detail),
    }
}

/// Whose items the gap `entry` could hide: one party only when every item of
/// its kind waits for it. A cut list, a host and an unknown kind could hide an
/// operator item.
pub(super) fn gap_awaits(entry: &AttentionDegraded) -> AttentionAwaits {
    let cut = matches!(entry.code.as_str(), "item_cap" | "response_truncated");
    let kind = serde_json::from_value::<AttentionKind>(json!(entry.kind));
    match kind {
        Ok(kind) if !cut && !entry.scope.starts_with("host:") => match rule(kind) {
            Rule::All(party) => party,
            Rule::ByDetail(_) => AttentionAwaits::Operator,
        },
        _ => AttentionAwaits::Operator,
    }
}

fn rule(kind: AttentionKind) -> Rule {
    use AttentionAwaits::{Agent, Held, Operator};
    use AttentionKind as K;
    use Rule::{All, ByDetail};
    match kind {
        K::DecisionOpen
        | K::ActOpen
        | K::ActFailed
        | K::Blocked
        | K::DrainBreakerOpen
        | K::DeliveryStaleBase => All(Operator),
        K::RunFailed
        | K::RunStuck
        | K::ParkedLock
        | K::FrictionUntriaged
        | K::ProviderLimitWait
        | K::FinalRecoveryWait
        | K::RoutineTripped => All(Agent),
        K::HeldReady | K::DrainPaused => All(Held),
        K::PilotWarning => ByDetail(|detail| if detail["held"] == true { Held } else { Agent }),
        K::PilotHold => ByDetail(|detail| match detail["hold"].as_str() {
            Some(
                "pilot_duplicate"
                | "pilot_already_landed"
                | "pilot_assessment_stale"
                | "pilot_footprint_unresolved",
            ) => Agent,
            _ => Operator,
        }),
        K::ReviewWaiting => ByDetail(review_waiting),
        K::ReviewDeliveryStalled => ByDetail(|detail| match detail["blocker"].as_str() {
            // Retrying a stopped landing on a green base is the operator's.
            Some("landing_stopped") if detail["base_green"] == false => Agent,
            Some("conflict" | "failed_checks") => Agent,
            _ => Operator,
        }),
        K::MergeSettlementRefused => ByDetail(|detail| {
            match serde_json::from_value::<MergeSettlementRefusalCode>(detail["code"].clone()) {
                Ok(
                    MergeSettlementRefusalCode::SettlementRefused
                    | MergeSettlementRefusalCode::OpenOperatorDecision,
                ) if detail[OPERATOR_ACT].is_null() => Agent,
                Ok(
                    MergeSettlementRefusalCode::SettlementRefused
                    | MergeSettlementRefusalCode::UnmetCriteriaHeld
                    | MergeSettlementRefusalCode::UnverifiedMergedHead
                    | MergeSettlementRefusalCode::NotApproved
                    | MergeSettlementRefusalCode::ApprovalInsufficient
                    | MergeSettlementRefusalCode::OpenOperatorDecision,
                )
                | Err(_) => Operator,
            }
        }),
        // A claim whose run is still alive is inspected, not ended.
        K::ClaimStale => ByDetail(|detail| {
            if detail["run_alive"] == true {
                Agent
            } else {
                Operator
            }
        }),
        // A repair no serving host can run needs a host brought up.
        K::CiRed => ByDetail(|detail| {
            if detail["os_stranded_repair"].is_null() {
                Agent
            } else {
                Operator
            }
        }),
        K::HostUnhealthy => ByDetail(host_unhealthy),
        K::NoticeOpen => ByDetail(|detail| {
            match serde_json::from_value::<NoticeKind>(detail["notice_kind"].clone()) {
                Ok(NoticeKind::Incident | NoticeKind::Info) => Agent,
                Ok(NoticeKind::Maintenance) => Held,
                Ok(NoticeKind::Warn) | Err(_) => Operator,
            }
        }),
        K::ResidentStalled => ByDetail(|detail| {
            if detail["kind"] == "seat_unfilled" || detail["cycle_routine_disabled"] == true {
                Operator
            } else {
                Agent
            }
        }),
    }
}

/// Approvals, completion holds and review budgets are the operator's; a held
/// delivery depends on what refused it.
fn review_waiting(detail: &Value) -> AttentionAwaits {
    if detail["waiting_on"] != ReviewHoldKind::DeliveryHold.as_str() {
        return AttentionAwaits::Operator;
    }
    detail["code"]
        .as_str()
        .and_then(DeliveryRefusal::from_error_code)
        .map_or(AttentionAwaits::Operator, delivery_refusal)
}

/// Starting, resuming or retrying a delivery is an operator act. An agent or
/// Orbit settles a refusal only where a later pass or a repair does it.
fn delivery_refusal(refusal: DeliveryRefusal) -> AttentionAwaits {
    use DeliveryRefusal as R;
    match refusal {
        R::RepairDispatched
        | R::LandingConflict
        | R::BaseChecksPending
        | R::CandidateRerunPending
        | R::BaseChaseExhausted
        | R::CheckEvidenceInconclusive
        | R::RunnerOrNetwork
        | R::OriginUnavailable
        | R::DependencyNotDelivered
        | R::CheckRunsAbsent
        | R::LandingRepairRequeue => AttentionAwaits::Agent,
        R::HeadChanged
        | R::EvidenceStale
        | R::PullRequestDraft
        | R::PullRequestClosed
        | R::TaskNotPromotable
        | R::CompletionConflict
        | R::CompletionHeld
        | R::TaskHeld
        | R::RequirementsUnsatisfied
        | R::CompletionBudgetExpired
        | R::MergeInProgress
        | R::MergeQuotaUnsent
        | R::ForgeObservationUnavailable
        | R::CheckRepairActivityAbsent
        | R::ReviewBudgetExhausted
        | R::SourceRepairDecision
        | R::StaleBranch
        | R::NoDiffExpectedChanged
        | R::VisualNotEstablished
        | R::VisualReviewUnresolved => AttentionAwaits::Operator,
    }
}
