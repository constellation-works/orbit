//! The committer identity Orbit gives the Git commands it runs.

use orbit_common::OrbitError;
use orbit_types::workflow::{CommitEmails, CommitRole, orbit_identity_with_emails};

/// The process-scoped committer for one workflow Git write: `orbit` and the
/// configured `commit.committer_email`, or `orbit@orbit.invalid` when unset.
///
/// Callers pass the pair as `GIT_COMMITTER_NAME` and `GIT_COMMITTER_EMAIL`
/// on that command only. A rebase keeps the picked commit's author, so it
/// sets no `GIT_AUTHOR_*`; a merge that records a new commit sets
/// `GIT_AUTHOR_*` to the same pair. Neither writes repository Git identity.
pub(crate) fn orbit_committer_identity(
    emails: &CommitEmails,
) -> Result<(String, String), OrbitError> {
    emails
        .validate()
        .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
    Ok(orbit_identity_with_emails(CommitRole::Orbit, None, emails))
}
