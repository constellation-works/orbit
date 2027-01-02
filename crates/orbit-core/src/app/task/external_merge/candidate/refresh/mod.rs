//! The settlement candidate a delivery refresh builds from a task, its history and its claims.

mod handoff;
mod model;
mod settlement;

pub(crate) use handoff::operator_approved;
pub(super) use handoff::released_claim_pull_requests_with_claims;
pub(in crate::app::task::external_merge) use handoff::revoked_handoff_with_claims;
pub(super) use model::BlockedRecoveryContext;
pub(crate) use model::delivery_target_branch;
pub(in crate::app::task::external_merge) use model::{
    Candidate, DeliveryLanding, Replacement, RevokedHandoff, SettlementStage,
    landing_checks_required, merged_evidence, proven_while_held, recorded_pre_merge,
    settlement_met,
};
pub(in crate::app::task::external_merge) use settlement::{
    refresh_candidate, settlement_candidate, settlement_candidate_with_claims,
};
