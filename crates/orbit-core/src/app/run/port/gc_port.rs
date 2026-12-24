//! Worktree collection at run admission and after successful delivery.

use orbit_common::OrbitError;
use orbit_engine::WorktreeGcResult;

pub(crate) trait JobGcPort {
    /// Reclaim kept build output when disk space is low.
    fn reclaim_worktrees_on_admission(&self);

    /// Collect a delivery's worktree once its terminal state is durable.
    fn cleanup_delivered_worktree(
        &self,
        run_id: &str,
    ) -> Result<Option<WorktreeGcResult>, OrbitError>;
}
