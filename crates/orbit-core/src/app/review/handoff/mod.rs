//! Owner-domain handoff seam. Public distributed mutation tools remain gated.
//! Trusted callers obtain observations from Git/provider state and repository check
//! policy, including the existing already-landed verifier for no-diff work. They
//! must never manufacture observations by copying the worker's handoff payload.

mod accept;
mod candidate;
mod console;
mod console_json;
mod inspection;
mod repair;
mod resident_recovery;

pub(crate) use accept::accept_task_handoff_outcome;
pub use accept::accepted_task_handoff;
pub use candidate::ExpectedCandidate;
pub(super) use console::approve_dashboard_handoff;
#[cfg(feature = "test-support")]
pub use console::approve_handoff_as_operator;
pub use console::{DistributedClaimState, HandoffConsoleRefusal};
pub use console::{
    ObservedClaim, distributed_claim_console_filtered, handoff_console_refusal,
    recover_claim_as_operator, revoke_handoff_as_operator,
};
pub(crate) use inspection::{
    ClaimInspectionProfile, OwnerClaimRead, inspect_owner_claims, raw_claim_json,
};
pub use repair::repair_missing_handoff_pr_refs;
pub use resident_recovery::{
    ClaimingHostRun, RESIDENT_RECOVER_REPLAY_SCOPE, abandoned_claim_evidence, current_claim,
    resident_recovery_target,
};

#[cfg(feature = "test-support")]
pub use accept::{accept_task_handoff, landing_start_requests};
#[cfg(feature = "test-support")]
pub use console::distributed_claim_console;
