//! The rewrite itself: replay a candidate onto a base, or discard a changed
//! HEAD before replaying it again.

use orbit_common::OrbitError;
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::candidate::freshness::branch_freshness_against_ref;
use crate::executor::automation::vcs::candidate::freshness::rebase_recovery::{
    ensure_clean_for_rewrite, rebase_conflict_error, recover_started_rebase_timeout, unmerged_paths,
};
use crate::executor::automation::vcs::git::{self, commit_sha, git_failure_error};

/// Branch, checkpoint, and process-scoped committer for one onto-base rewrite.
pub(super) struct OntoBase<'a> {
    /// Candidate branch name.
    pub head: &'a str,
    /// Durable pre-rewrite HEAD the caller has already checked out.
    pub head_sha_before: &'a str,
    /// Base ref the freshness check reads.
    pub base_ref: &'a str,
    /// Commit the rebase replays onto.
    pub base_sha: &'a str,
    /// `(name, email)` recorded as the committer of each rewritten commit.
    pub committer: (&'a str, &'a str),
}

/// Run the deterministic rebase itself, from `head_sha_before` (which the
/// caller must already have made the worktree's actual HEAD) onto `base_sha`.
/// A clean result is self-verifying and needs no stored evidence; a conflict
/// routes into the existing supported conflict-recovery path via
/// [`rebase_conflict_error`].
pub(super) fn perform_rebase_onto_base(
    writer: Option<&dyn git::Rewriter>,
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    rebase: OntoBase<'_>,
) -> Result<(&'static str, bool, String), OrbitError> {
    let OntoBase {
        head,
        head_sha_before,
        base_ref,
        base_sha,
        committer,
    } = rebase;
    let rebase_outcome = git::rewrite(
        writer,
        process_env,
        workspace_path,
        git::Rewrite::Onto(base_sha),
        Some(committer),
    )?;
    if rebase_outcome.timed_out {
        return recover_started_rebase_timeout(
            writer,
            process_env,
            workspace_path,
            head,
            head_sha_before,
            base_sha,
            &rebase_outcome,
        );
    }
    if !rebase_outcome.success {
        let conflicting_paths = unmerged_paths(process_env, workspace_path)?;
        if conflicting_paths.is_empty() {
            return Err(git_failure_error(
                workspace_path,
                &["rebase", base_sha],
                rebase_outcome.exit_code,
                &rebase_outcome.stderr,
            ));
        }
        return Err(rebase_conflict_error(
            process_env,
            workspace_path,
            head_sha_before,
            base_sha,
            conflicting_paths,
            &format!("rebase of '{head}' onto checkpoint '{base_sha}' stopped with conflicts"),
        )?);
    }
    let after =
        branch_freshness_against_ref(process_env, workspace_path, head, base_ref, base_sha)?;
    if after.commits_behind != 0 {
        return Err(OrbitError::Execution(
            "git_rebase: branch remains behind the recorded base after rebase".to_string(),
        ));
    }
    Ok((
        "performed",
        true,
        commit_sha(process_env, workspace_path, head)?,
    ))
}

/// Discard a changed HEAD (`what` names it in errors), restoring the worktree
/// to the last durable pre-rewrite checkpoint so the ordinary rebase path can
/// redo the work from there.
///
/// `git reset --hard` has no concept of "safe to discard": it silently drops
/// staged changes, unstaged changes, and any untracked file or directory in
/// the way, with nothing recorded afterward. Refuse instead of resetting
/// whenever the worktree is not already clean, naming every dirty path so an
/// operator can recover the state themselves before retrying.
pub(super) fn discard_rewrite(
    writer: Option<&dyn git::Rewriter>,
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    head_sha_before: &str,
    what: &str,
) -> Result<(), OrbitError> {
    ensure_clean_for_rewrite(process_env, workspace_path, head_sha_before, what)?;
    git::rewrite(
        writer,
        process_env,
        workspace_path,
        git::Rewrite::Reset(head_sha_before),
        None,
    )
    .and_then(|outcome| outcome.checked(workspace_path, &["reset", "--hard", head_sha_before]))
    .map(|_| ())
    .map_err(|error| {
        OrbitError::Execution(format!(
            "git_rebase: failed to discard {what} before redoing the rebase from checkpoint \
             '{head_sha_before}': {error}"
        ))
    })
}
