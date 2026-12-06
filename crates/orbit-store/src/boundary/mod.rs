//! Task writes spanning the canonical bundle, registry index and host database.
//! Coordinated transitions follow the commit and replay protocol in `coordination`.
//! Ordinary mutations and bulk maintenance retain their own lock and rollback rules.

pub(crate) mod coordination;
pub(crate) mod import;
pub(crate) mod journal;
mod operations;
pub(crate) mod reindex;
pub(crate) mod restore;
pub(crate) mod v2;
pub(crate) mod v2_bundle;
mod workspace;

use orbit_types::task::task_id_prefix;

use crate::driver::file::task_bundle::read_bundle_at;
use crate::repository::task_index::TaskRegistryStore;
use crate::repository::task_index::parse_orb_task_number;

pub use coordination::{AdmissionCall, TaskCommitBoundary, TaskCoordination, admission_refusal};
pub use v2::TaskV2Store;
pub use workspace::{CoordinatedWorkspaceBackends, WorkspaceTaskBackends};

/// Log a failed undo step of a rollback. Rollback runs while the caller is
/// already returning the original error, so a failing step is reported here
/// instead of replacing that error or vanishing.
fn log_rollback_failure<T, E: std::fmt::Display>(step: &'static str, result: Result<T, E>) {
    if let Err(error) = result {
        orbit_common::tracing::warn!(
            target: "orbit.store.task_rollback",
            step,
            error = %error,
            "task rollback step failed; run `orbit task reindex` if the task index disagrees with the bundles on disk",
        );
    }
}

/// Numeric suffix of `task_id`, but only for ids this host mints. A mirror
/// carries its owner's numbering, which must not advance the local allocator.
pub(super) fn local_task_number(task_id: &str, local_prefix: &str) -> Option<u32> {
    (task_id_prefix(task_id) == Some(local_prefix))
        .then(|| parse_orb_task_number(task_id))
        .flatten()
}

/// Rebuild every registered task index from fully validated canonical bundles.
fn rebuild_workspace_task_indexes_from_disk(
    registry: &TaskRegistryStore,
    workspace_id: &str,
) -> Result<(), orbit_common::OrbitError> {
    let envelopes = registry
        .tasks_for_workspace(workspace_id)?
        .into_iter()
        .map(|binding| read_bundle_at(&binding.canonical_path).map(|bundle| bundle.envelope))
        .collect::<Result<Vec<_>, _>>()?;
    registry.replace_workspace_task_indexes(workspace_id, &envelopes)
}

#[cfg(test)]
pub(crate) mod tests;
