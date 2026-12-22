//! The steps reserved tool calls committed to the registry, which each
//! registry write transaction records in itself (see
//! `driver/sqlite/commit_step.rs`).

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;

use super::store::TaskRegistryStore;
use crate::contract::AuditStep;
use crate::driver::sqlite::codec::stamp;
use crate::driver::sqlite::commit_step;

impl TaskRegistryStore {
    /// The steps `execution_id` committed to the registry, in order.
    pub fn audit_steps(&self, execution_id: &str) -> Result<Vec<AuditStep>, OrbitError> {
        let conn = self.read()?;
        commit_step::list_store_steps(&conn, execution_id)
    }

    /// The calls with a step recorded in the registry before `cutoff`.
    pub fn audit_step_calls_before(
        &self,
        cutoff: &DateTime<Utc>,
    ) -> Result<Vec<String>, OrbitError> {
        let conn = self.read()?;
        commit_step::store_step_calls_before(&conn, &stamp(*cutoff))
    }

    /// Delete the registry's steps recorded before `cutoff`, except those of
    /// the calls in `held`. Returns how many went.
    pub fn prune_audit_steps(
        &self,
        cutoff: &DateTime<Utc>,
        held: &[String],
    ) -> Result<usize, OrbitError> {
        self.db
            .write(|tx| commit_step::prune_store_steps(tx, &stamp(*cutoff), held))
    }
}
