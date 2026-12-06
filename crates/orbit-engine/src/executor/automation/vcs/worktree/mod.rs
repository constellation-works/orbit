mod cleanup;
mod dependency_delivery;
mod gc;
mod identity;
mod integrate;
mod local_base;
mod merge;
mod paths;
mod reclaim;
mod registration;
mod rescue;
mod setup;

use identity::require_run_id;

pub use dependency_delivery::{
    DependencyDeliveryEvidence, DependencyDeliveryScan, undelivered_dependency_for_admission,
};
pub use gc::{
    WorktreeGcOptions, WorktreeGcResult, collect_worktrees, run_worktree_has_reclaim_output,
    run_worktree_paths,
};
pub use identity::WORKTREE_IDENTITY_INPUT_KEYS;
pub(in crate::executor::automation) use identity::WorktreeIdentity;
pub(in crate::executor::automation::vcs) use integrate::merge_remote_head_into_base;
pub(in crate::executor::automation) use merge::merge_batch_worktree_into_base;
pub(in crate::executor::automation::vcs) use merge::{
    checkout_holding_branch, ensure_base_checkout_ready, ensure_clean_checkout,
};
pub use paths::resolve_shared_worktree_path;
pub(crate) use paths::scratch_checkout_path;
pub use reclaim::WorktreeReclaimReport;
pub(super) use registration::{
    is_registered_worktree, path_is_registered, registered_worktree_paths,
};
pub use rescue::WorktreeGcRecovery;
pub(in crate::executor::automation::vcs) use rescue::{index_changed_paths, snapshot_drops_staged};
pub(in crate::executor::automation) use setup::setup_worktree;

#[cfg(all(
    any(target_os = "linux", target_os = "macos"),
    feature = "test-support"
))]
pub use gc::with_host_target_removal_hook;

#[cfg(test)]
mod tests;
