//! Bounded Git invocation, branch and ref discovery, and locks shared across worktrees.

mod checkout;
mod command;
mod fetch_lock;
mod reference;
mod status;
mod worktree;

pub use checkout::CheckoutGit;
pub use command::{
    GIT_BULK_COPY_TIMEOUT, GIT_CHECKOUT_TIMEOUT, GIT_LOCAL_TIMEOUT, GIT_OUTPUT_LIMIT,
    GIT_REMOTE_TIMEOUT, GitCommandEnvironment, GitCommandOutput, git_command, git_stderr_detail,
    require_network_auth, run_git, run_git_bytes_within, run_git_within, sanitized_git_command,
};
pub use fetch_lock::{
    GIT_FETCH_CAS_ATTEMPTS, GIT_FETCH_LOCK_HOLD_LIMIT, GIT_FETCH_LOCK_NAME,
    git_fetch_cas_retry_delay, git_fetch_lock_target, is_git_ref_update_contention,
    should_retry_git_ref_cas, try_with_git_fetch_lock, with_git_fetch_lock,
};
pub use reference::{
    CurrentBranchStatus, GitAncestry, current_branch, default_branch, git_ancestry, git_common_dir,
};
pub use status::{StatusRecord, parse_status_porcelain_z, status_is_unmerged};
pub use worktree::{
    GitWorktreePorcelainRecord, decode_legacy_worktree_porcelain, decode_worktree_porcelain,
    list_worktrees, list_worktrees_with, unsupported_worktree_z,
};
