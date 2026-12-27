//! The owner's durable landing attempt for an authorized handoff.
//!
//! The outbox in [`super::handoff`] records *that* a handoff may land. This
//! module records the single live attempt to land it: one attempt per handoff
//! at a time, reserved before any owner job is created, settled only against
//! verified merge evidence, and never advanced while an external merge intent
//! is unresolved.
//!
//! Nothing here performs or observes an external merge. Completion re-runs the
//! same authority and evidence rechecks the merge-intent write runs, inside the
//! claim journal transaction, so a revoked, stale or re-validated candidate
//! cannot reach `review -> done` through this path either.

mod attempt;
mod external_merge;
mod retry;
mod stop;

pub(super) use attempt::LandingCommit;
pub(super) use external_merge::ExternalMerge;
pub(super) use stop::{LandingStop, LandingStopRequest};

const ATTEMPT: &str = "distributed-landing-attempt-v1";

const HISTORY: &str = "distributed-landing-attempt-history-v1";

const RETRY: &str = "distributed-landing-retry-v1";
