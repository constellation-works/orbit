//! Shared deterministic duplicate-task assessment for finding sweep actions.
//!
//! Exact generated-key tags remain the authoritative fast path. When that
//! path misses, rejected exact-key tasks may have a still-open covering
//! owner through an inbound Supersedes relation, with duplicate comments read
//! only for legacy records without that relation. Otherwise a candidate is
//! compared with every still-open task using caller-supplied, high-confidence fingerprints.
//! A fingerprint must match in full; individual keywords never carry a
//! duplicate decision.
//!
//! A candidate may also carry a rejected-owner fingerprint. An exact-key task
//! that was rejected on its own merits then suppresses the candidate for as
//! long as that fingerprint still matches the rejected task's text, so a
//! finding an implementer correctly refused is not re-filed unchanged.
//! Anchors the fingerprint marks as colocated must describe one alert the
//! rejected task owns, so a grouped owner cannot satisfy a changed alert with
//! a sibling's location. A task that records its alerts as a typed creation
//! decision is matched on that decision; only a task filed before it was
//! typed is matched against one bullet of its per-alert evidence ledger.

mod lookup;
mod matching;
mod model;
mod rejected;

pub(crate) use lookup::{DuplicateMatchKind, DuplicateTaskLookup, SnapshotDuplicateLookup};
pub(crate) use matching::{find_covering_task, find_covering_task_at};
pub(crate) use model::{
    ColocatedAlert, CoverageAnchor, CoverageFingerprint, DuplicateCandidate, DuplicateTaskMatch,
};
