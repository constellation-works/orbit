//! Worktree fingerprints: a captured identity of tracked, staged and untracked
//! state, used to detect what a dispatch changed.

mod capture;
mod diff_parse;
mod untracked;

pub(super) use capture::DIFF_IDENTITY_FLAGS;
pub(crate) use capture::{
    GitPathState, GitWorktreeFingerprint, cached_primary_before_fingerprint, changed_paths,
    git_command_error, git_fingerprint, git_is_ancestor, git_output_raw, git_stdout,
    git_stdout_bytes, nul_paths,
};
#[cfg(test)]
pub(super) use diff_parse::{diff_chunk_starts, diff_chunks};
