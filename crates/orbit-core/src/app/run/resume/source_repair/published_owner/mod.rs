//! Publication survives a final-recovery requeue independently of failure handoff.
//!
//! Two publications are preserved this way: the run's own pipeline push and
//! PR, which a final-recovery `requeue` keeps, and the `[BLOCKED]` PR a
//! failure handoff published, which an operator or cleared-infra requeue of
//! the blocked task keeps (`failure_handoff`). Both are re-authenticated in
//! full from the immutable source when the next run adopts them.

mod candidate;
mod requeue;
mod source_checks;

use orbit_types::workflow::{PUBLISHED_OWNER_REQUEUED_EVENT, PreservedPublication};

use requeue::published_source_through_footprint_hold;

pub(super) use candidate::read_owner_publication_binding_with;
pub(crate) use candidate::{
    owner_publication_binding, owner_published_candidate, read_owner_publication_binding,
    recorded_push,
};
pub(crate) use requeue::{
    failure_handoff_local_gate, failure_handoff_requeue_record_with, footprint_held_adopted_source,
    footprint_held_settlement_source, has_kept_publication, held_forge_observation_source,
    preservation_to_append_with, published_owner_requeue_record, published_owner_requeue_refusal,
    published_resume, published_resume_for_settlement, unbound_publication_on_record_with,
};
pub(super) use requeue::{
    final_recovery_preserved_publication, footprint_held_adopted_source_with,
    footprint_held_adoption, owner_source_identity, owner_source_identity_with,
    published_owner_requeue_record_with, require_current_requeue_source,
    stopped_failed_requeue_source_with,
};
pub(super) use source_checks::{
    footprint_held, held_for_review_decision, require_stopped_published_requeue_source,
};

/// A `backlog` task whose next run resumes the publication a final-recovery
/// requeue preserved: it adopts the existing branch and pull request and
/// completes them. See [`published_resume`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PublishedResume {
    /// The stopped run whose publication the next run adopts.
    pub(crate) source_run_id: String,
    /// The pull request that run opened, when its `pr_open` checkpoint
    /// recorded one.
    pub(crate) pull_request: Option<String>,
}
