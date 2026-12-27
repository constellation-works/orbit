//! The fail-closed reader every PR-repair ledger shares. A ledger bounds what
//! may be spent or repeated, so an entry that cannot be read is an error,
//! never an entry that was not written.

use serde::de::DeserializeOwned;

use crate::task::TaskHistoryEntry;
use crate::workflow::PrLedgerError;

/// The record a PR-repair ledger entry keeps as its JSON note.
///
/// # Errors
///
/// The entry has no note, or its note is not a `T`.
pub fn read_pr_ledger_note<T: DeserializeOwned>(
    entry: &TaskHistoryEntry,
) -> Result<T, PrLedgerError> {
    let note = entry
        .note
        .as_deref()
        .ok_or_else(|| PrLedgerError::MissingNote {
            event: entry.event.clone(),
            at: entry.at,
        })?;
    serde_json::from_str(note).map_err(|error| PrLedgerError::MalformedNote {
        event: entry.event.clone(),
        at: entry.at,
        reason: error.to_string(),
    })
}
