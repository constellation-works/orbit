mod checkout;
mod cleanup;
mod fast_forward;
pub(super) mod gc;
mod identity;
mod integrate;
mod local_base;
mod merge;
mod observation;
mod paths;
mod reclaim;
mod registration;
mod rescue;
pub(super) mod setup;

pub(super) use checkout::Checkout;
pub(super) use fast_forward::LocalBase;
pub use gc::{WorktreeGcOptions, WorktreeGcResult, prune_worktrees, run_worktree_paths};
pub use identity::WORKTREE_IDENTITY_INPUT_KEYS;
pub(in crate::executor::automation) use identity::WorktreeIdentity;
pub(super) use identity::require_run_id;
pub(in crate::executor::automation::vcs) use integrate::{
    integration_grant, integration_time_budget, merge_remote_head_into_base,
};
pub(super) use merge::{Batch, BatchResult, MergeGate};
pub(super) use observation::{
    attached_branch, binary_patch, commit_at, commit_message, commit_messages, commit_tree,
    commit_with_parents, committed_file, current_branch, fetched_origin_tip, file_at,
    files_in_directory, find_origin, find_origin_repository, first_parent_commits, has_origin,
    head_branch, head_commit, is_contained_in, names_commit, origin_repository, paths_between,
    paths_changed_since_fork, rebase_in_progress, refresh_from_origin, revision_at, tree_at,
};
pub(super) use paths::resolve_shared_worktree_path;
pub(super) use registration::{
    is_registered_worktree, path_is_registered, registered_worktree_paths,
};
pub use rescue::rescue_candidate_ref;
pub(super) use rescue::{pin_rescue_candidate, refuse_distinct_staged_candidate, working_tree};

#[cfg(all(
    any(target_os = "linux", target_os = "macos"),
    feature = "test-support"
))]
pub use gc::with_host_target_removal_hook;
#[cfg(all(unix, feature = "test-support"))]
pub use gc::{StateReadBoundary, with_state_read_hook};

#[cfg(test)]
mod tests;
