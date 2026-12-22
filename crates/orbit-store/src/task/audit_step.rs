//! The steps reserved tool calls committed to the task registry.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;

use super::TaskV2Store;
use crate::contract::AuditStep;

impl TaskV2Store {
    /// The steps `execution_id` committed to the task registry, in order.
    pub fn registry_audit_steps(&self, execution_id: &str) -> Result<Vec<AuditStep>, OrbitError> {
        self.registry.audit_steps(execution_id)
    }

    /// The calls with a step recorded in the task registry before `cutoff`.
    pub fn registry_audit_step_calls_before(
        &self,
        cutoff: &DateTime<Utc>,
    ) -> Result<Vec<String>, OrbitError> {
        self.registry.audit_step_calls_before(cutoff)
    }

    /// Delete the task registry's steps recorded before `cutoff`, except
    /// those of the calls in `held`. Returns how many went.
    pub fn prune_registry_audit_steps(
        &self,
        cutoff: &DateTime<Utc>,
        held: &[String],
    ) -> Result<usize, OrbitError> {
        self.registry.prune_audit_steps(cutoff, held)
    }
}
