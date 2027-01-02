//! Operator-scoped inspection and repair of missing task artifact payload blobs.
//!
//! Dry-run previews open bundles read-only without creating lock files or
//! modifying state (STD-01 §R31). Confirmed repairs acquire each task's native
//! exclusive bundle lock, validate full entry identity under the lock, use
//! descriptor-relative `O_NOFOLLOW` traversal for source reads and atomic
//! no-replace publication for restored blobs (STD-05 §R6/R7/R21), and journal
//! repair intent in `artifacts/.repair-pending.yaml` so a crash between
//! manifest/blob publication and history emission always settles the
//! `artifact_blobs_repaired` audit event on retry without duplicates.

mod execute;
mod inspection;
pub(super) mod journal;
mod source;

#[cfg(test)]
pub(crate) mod fault_hook;
