//! The steps reserved tool calls committed to the recovery authority. A host
//! that has no authority has none, and reading or pruning them never creates
//! one.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::AuditStep;
use orbit_store::recovery_authority::RecoveryAuthorityReadOnly;

use super::certificate::RecoveryAuthority;
use super::root::existing_authority_db;

impl crate::Stored {
    /// The steps `execution_id` committed to the recovery authority, in
    /// order, read without creating or migrating it.
    pub(crate) fn authority_audit_steps(
        &self,
        execution_id: &str,
    ) -> Result<Vec<AuditStep>, OrbitError> {
        match existing_authority_db(&self.base().global_root())? {
            Some(path) => RecoveryAuthorityReadOnly::open(&path)?.audit_steps(execution_id),
            None => Ok(Vec::new()),
        }
    }

    /// The recovery authority, when this host has one.
    pub(crate) fn existing_recovery_authority(
        &self,
    ) -> Result<Option<RecoveryAuthority>, OrbitError> {
        let global_root = self.base().global_root();
        if existing_authority_db(&global_root)?.is_none() {
            return Ok(None);
        }
        RecoveryAuthority::open(&global_root).map(Some)
    }
}

impl RecoveryAuthority {
    /// The calls with a step recorded in the authority before `cutoff`.
    pub(crate) fn audit_step_calls_before(
        &self,
        cutoff: &DateTime<Utc>,
    ) -> Result<Vec<String>, OrbitError> {
        self.store.audit_step_calls_before(cutoff)
    }

    /// Delete the authority's steps recorded before `cutoff`, except those
    /// of the calls in `held`. Returns how many went.
    pub(crate) fn prune_audit_steps(
        &self,
        cutoff: &DateTime<Utc>,
        held: &[String],
    ) -> Result<usize, OrbitError> {
        self.store.prune_audit_steps(cutoff, held)
    }
}
