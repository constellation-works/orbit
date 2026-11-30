//! What a follower's settle-only pass did with each pull admission
//! [ORB-13663], and the crews a pull drain's window can run [ORB-13941].
//!
//! Settlement no longer belongs to the drain that admitted a claim. The
//! admission record is the outbox: the leaf's own worker records and delivers
//! its settlement as it terminalizes, and any other follower process —
//! `orbit run cancel`, `orbit run auto --stop`, a new drain — delivers whatever
//! is still recorded. This is the report those surfaces print, one entry per
//! admission that still held a slot when the pass started.

mod crew_window;
mod entries;
mod runtime;

pub(crate) use crew_window::OWNER_BUSY_EPISODE_LIMIT;
pub use crew_window::{OwnerBusyBackoff, PullCrewWindow};
pub(crate) use entries::settlement_refusal_backoff;
pub use entries::{PendingPullSettlements, PullLeafClaim, RefusedPullSettlement};
pub(crate) use runtime::{
    claim_failure_excludes_crew, claim_failure_suppresses_host, claimed_leaf_stage_for_task,
    crew_window_from, is_delivery_refusal_code, is_owner_refusal, is_owner_transport_failure,
    leaf_reported_authentication, owner_refusal_code, pull_drain_admissions, pull_drain_occupancy,
};
pub use runtime::{
    pull_drain_claimed_leaves, pull_drain_crew_window, pull_drain_refused_settlements,
    pull_leaf_claim,
};
