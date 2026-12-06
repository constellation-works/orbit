//! Audit canonical task relations for targets an index rebuild cannot
//! resolve.
//!
//! The bundles are read rather than the generated relation rows: a rebuild
//! that fails on a dangling edge never publishes that edge's row, so an
//! index-only audit goes blind exactly when the edge is blocking repair.

use orbit_common::OrbitError;

use crate::repository::task_bundle::TaskBundleStoreV2;
use crate::repository::task_index::{DanglingRelationTarget, TaskRegistryStore};

/// What a relation audit found and what it could not look at.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelationAudit {
    /// Edges whose locally known task target has no registered bundle — the
    /// edges that make an index rebuild fail its validator.
    pub dangling: Vec<DanglingRelationTarget>,
    /// Registered tasks whose bundle a concurrent writer held in flight, so
    /// their edges were not audited. A clean `dangling` is conclusive only
    /// when this is empty.
    pub skipped: Vec<String>,
}

impl RelationAudit {
    /// Whether every registered bundle was audited.
    pub fn is_complete(&self) -> bool {
        self.skipped.is_empty()
    }
}

/// Audit every canonical relation edge in `workspace_id` (or in every bound
/// workspace when `None`) for targets that have no registered bundle.
///
/// Reads each registered envelope once. A bundle a concurrent writer holds is
/// listed in [`RelationAudit::skipped`] rather than dropped silently; an
/// unreadable envelope is reported as an error rather than audited as clean.
pub fn audit_relation_targets(
    registry: &TaskRegistryStore,
    workspace_id: Option<&str>,
) -> Result<RelationAudit, OrbitError> {
    let partitions = match workspace_id {
        Some(id) => vec![id.to_string()],
        None => registry.partition_ids()?.into_iter().collect(),
    };
    let mut audit = RelationAudit::default();
    for partition_id in partitions {
        let store = TaskBundleStoreV2::new(registry.clone(), partition_id.clone());
        let mut envelopes = Vec::new();
        for binding in registry.tasks_for_workspace(&partition_id)? {
            match store.read_envelope_if_settled(&binding.task_id)? {
                Some(envelope) => envelopes.push(envelope),
                None => audit.skipped.push(binding.task_id),
            }
        }
        audit
            .dangling
            .extend(registry.unresolved_relation_targets(&partition_id, &envelopes)?);
    }
    Ok(audit)
}
