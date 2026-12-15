//! Claimed-leaf post-settlement reads: the failure and release settlements a
//! claim recorded, and the operator-only hydration of a settled leaf's run
//! evidence.

mod hydration;
mod settlement;

#[cfg_attr(
    not(feature = "test-support"),
    allow(unused_imports, reason = "exposed to test-support callers")
)]
pub use hydration::{DEFAULT_LEAF_HYDRATION_LIMIT, LeafHydrationRow, MAX_LEAF_HYDRATION_LIMIT};
pub use hydration::{
    FollowerRunObserver, LeafHydrationOutcome, LeafHydrationReport, LeafHydrationRequest,
    hydrate_leaf_run_evidence,
};
pub(crate) use settlement::{LateClaimAttribution, scorecard_claims};
#[cfg_attr(
    not(feature = "test-support"),
    allow(unused_imports, reason = "exposed to test-support callers")
)]
pub use settlement::{LeafRunEvidenceView, SettlementAccounting, SettlementOutcome};
pub use settlement::{LeafSettlement, leaf_settlements};
