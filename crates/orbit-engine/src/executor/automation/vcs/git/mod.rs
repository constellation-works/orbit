mod checkout;
mod command;
mod committer;
mod destination;
mod fetch;
mod integration;
mod local;
mod port;
pub(in crate::executor::automation::vcs) mod remote_probe;
mod scratch;
mod status;
mod timeout;

pub(crate) use crate::context::git::CANDIDATE_REF_PREFIX;
pub use crate::context::git::{
    IndexWrite, IndexWriter, IntegrationRequest, IntegrationStep, Integrator, Lease, Push,
    PushResult, Reader, RewriteRequest, Rewriter, Writer,
};
pub use checkout::revision;
pub(in crate::executor::automation::vcs) use checkout::{
    in_detached_worktree, scratch_checkout_path, worktree_directory, worktree_directory_root,
};
pub use command::BaseSyncMode;
pub(in crate::executor::automation) use command::base_sync_mode_from_input;
#[cfg(test)]
pub(crate) use command::git_run_count;
pub(crate) use command::{
    BINARY_PATCH_DIFF_ARGS, ExactPaths, GitBytesOutcome, GitOutcome, commit_sha,
    direct_remote_target, git_command_success, git_failure_error, git_output, git_output_bytes,
    git_output_bytes_with_env, git_output_bytes_with_env_and_stdin, git_output_exact_paths,
    git_output_paths, git_output_raw, git_output_with_env, git_run, git_run_bytes,
    git_run_bytes_with_env, git_success, git_worktrees, is_ancestor, is_ancestor_checked, slug,
    verify_direct_remote_target,
};
pub(crate) use committer::orbit_committer_identity;
pub(in crate::executor::automation::vcs) use destination::ensure_origin_publishes_elsewhere;
pub use fetch::fetch_remote_base;
#[cfg(test)]
pub(crate) use fetch::fetch_remote_base_within;
pub(in crate::executor::automation) use fetch::{
    normalize_base_branch, resolve_worktree_start_point, resolve_worktree_start_point_for_admission,
};
pub(in crate::executor::automation::vcs) use integration::Integration;
pub(in crate::executor::automation::vcs) use local::{rewrite, write_index};
pub(crate) use orbit_common::fs::git::{
    StatusRecord, parse_status_porcelain_z, status_is_unmerged,
};
pub(in crate::executor::automation::vcs) use orbit_exec::git::{IndexChange, Rewrite};
#[cfg(test)]
pub(in crate::executor::automation) use orbit_tools::github_auth::gh_environment;
pub use port::{LocalReader, ReadView};
pub(in crate::executor::automation::vcs) use remote_probe::{
    RemoteBranchProbe, exact_remote_branch_sha, exact_remote_ref_sha, pre_push_remote_branch,
    remote_ref_output,
};
pub(crate) use scratch::{git_path, with_scratch_index, working_tree_snapshot};
pub(in crate::executor::automation::vcs) use scratch::{
    git_rev_parse_path, merge_in_progress, rebase_in_progress,
};
pub(crate) use status::git_status_porcelain_z;
pub use timeout::command_timeout;
pub(crate) use timeout::{
    GitDeadlineGuard, GitTimeoutBudget, GitTimeoutBudgetGuard, git_timeout_error,
    timeout_recovery_error,
};

#[cfg(feature = "test-support")]
pub use fetch::with_worktree_setup_fetch_limits;
