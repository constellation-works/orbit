//! Carrying a task's context creation grant through task bundle revisions.
//!
//! The grant row is appended before the envelope publish, so the pending-write
//! journal commits or aborts it together with the scope it describes.

use chrono::{DateTime, Utc};
use orbit_types::task::CONTEXT_CREATION_AUTHORIZED_EVENT;

use super::*;
use crate::repository::task_bundle::make_creation_grant;

/// Maintain the task's context creation grant across an envelope revision at
/// `updated_at`, returning the `context_creation_sealed_at` value to publish
/// on the envelope.
///
/// Only emits a [`CONTEXT_CREATION_AUTHORIZED_EVENT`] row into
/// `pending_events` (and `bundle.events`) when the grant itself changes
/// (initial authorization, scope or selector change, or revocation of a void
/// grant). An unchanged current grant appends no history row and carries its
/// revision binding forward via `Some(updated_at)`.
pub(super) fn append_creation_grant(
    bundle: &mut TaskBundleV2,
    next_context_files: &[String],
    authorize: &[String],
    actor: &str,
    updated_at: DateTime<Utc>,
    pending_events: &mut Vec<TaskEventRowV2>,
) -> Result<Option<DateTime<Utc>>, OrbitError> {
    let (sealed, event) = make_creation_grant(
        bundle,
        &[],
        next_context_files,
        authorize,
        actor,
        updated_at,
        Utc::now(),
    )?;
    if let Some(event) = event {
        pending_events.push(event.clone());
        bundle.events.push(event);
    }
    Ok(sealed)
}

/// Refuse a caller-supplied history entry that would forge a grant: only the
/// scope writes above record one.
pub(super) fn reject_forged_grant(entries: &[TaskHistoryEntry]) -> Result<(), OrbitError> {
    if entries
        .iter()
        .any(|entry| entry.event == CONTEXT_CREATION_AUTHORIZED_EVENT)
    {
        return Err(OrbitError::InvalidInput(format!(
            "history event `{CONTEXT_CREATION_AUTHORIZED_EVENT}` is recorded only by a context_files write"
        )));
    }
    Ok(())
}
