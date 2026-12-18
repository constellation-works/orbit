//! [ORB-15308] A claimed leaf that resumes a published candidate with a pull
//! request continues on that candidate's branch instead of its own.
//!
//! The leaf's worktree starts on a branch named for its own run. Left there,
//! the resumed work is pushed to a new branch and `pr_open` opens a second
//! pull request beside the one the earlier claim opened. Renaming this
//! checkout's branch to the candidate's lets `git_push` replace the published
//! head under a lease on it (`reused_head_sha`) and `pr_open` find the
//! same pull request by its head. The candidate's changes are already applied
//! as uncommitted edits, so only the branch name moves.
//!
//! On the host that made the candidate, its retained worktree may still hold
//! that branch. The branch is then renamed aside to
//! `<branch>-superseded-<suffix>` first, which keeps that checkout and its
//! commits intact, and worktree GC still reads the branch from its HEAD.
//! A local branch at any commit other than the candidate's head is never
//! moved: the leaf keeps its own branch, and `pr_open` closes the earlier
//! pull request once its own is open. A source-repair candidate may be a
//! certified, unpublished tip past the published head; that branch is always
//! renamed aside, because `origin` does not keep its commits.

use orbit_common::OrbitError;
use orbit_common::fs::git::decode_worktree_porcelain;
use std::path::Path;

use super::Candidate;
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{
    git_command_success, git_output, git_output_bytes, git_run,
};

/// Whether this checkout continues on the candidate's branch.
pub(super) enum Adoption {
    /// This checkout's branch is now the candidate's.
    Adopted,
    /// Why the leaf keeps its own branch.
    Refused(String),
}

/// Rename this checkout's branch to `candidate`'s published branch, moving a
/// retained copy of it aside when it sits at the candidate's head: a copy a
/// worktree holds, or one at an unpublished tip `published_head` does not
/// name.
pub(super) fn adopt_published_branch(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    task_id: &str,
    candidate: &Candidate,
    published_head: &str,
) -> Result<Adoption, OrbitError> {
    adopt_published_branch_with_conflict_tips(
        process_env,
        workspace_path,
        task_id,
        candidate,
        published_head,
        &[],
    )
}

/// [`adopt_published_branch`], also recognizing local branch tips left at the
/// immutable worktree base of an authenticated `blocked_adoption_conflict`
/// successor on the same branch (moving that held branch aside so its conflict
/// worktree stays untouched).
pub(super) fn adopt_published_branch_with_conflict_tips(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    task_id: &str,
    candidate: &Candidate,
    published_head: &str,
    allowed_conflict_tips: &[String],
) -> Result<Adoption, OrbitError> {
    let branch = candidate.branch.as_str();
    let Ok(ours) = git_output(
        process_env,
        workspace_path,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    ) else {
        return Ok(Adoption::Refused(
            "this checkout has a detached HEAD".to_string(),
        ));
    };
    let ours = ours.trim().to_string();
    if ours == branch {
        return Ok(Adoption::Adopted);
    }
    // Only another delivery branch of this task, in this checkout's branch
    // namespace, is adopted: the kept reference names nothing else.
    let ours_prefix = ours.rsplit_once('/').map(|(prefix, _)| prefix);
    let task_branch = branch.rsplit_once('/').is_some_and(|(prefix, name)| {
        Some(prefix) == ours_prefix && name.starts_with(&format!("{task_id}-"))
    });
    if !task_branch
        || !git_command_success(
            process_env,
            workspace_path,
            &["check-ref-format", "--branch", branch],
        )?
    {
        return Ok(Adoption::Refused(format!(
            "'{branch}' is not one of this task's delivery branches beside '{ours}'"
        )));
    }

    let local_ref = format!("refs/heads/{branch}");
    if git_command_success(
        process_env,
        workspace_path,
        &["show-ref", "--verify", "--quiet", &local_ref],
    )? {
        let tip = git_output(
            process_env,
            workspace_path,
            &["rev-parse", "--verify", &format!("{local_ref}^{{commit}}")],
        )?;
        let tip_trimmed = tip.trim();
        let conflict_tip = allowed_conflict_tips
            .iter()
            .any(|allowed| allowed == tip_trimmed);
        // [ORB-24993] A footprint-held resume recommits the published patch on
        // its adopted branch: the retained tip may be a different commit with
        // the identical tree (same content, different timestamp). That is not
        // a divergence; the next adoption re-applies the published head.
        if !conflict_tip
            && tip_trimmed != candidate.head_sha
            && tip_trimmed != published_head
            && !same_tree(
                process_env,
                workspace_path,
                tip_trimmed,
                &candidate.head_sha,
            )?
        {
            return Ok(Adoption::Refused(format!(
                "this host's branch '{branch}' is at {tip_trimmed}, not the candidate head {}",
                candidate.head_sha
            )));
        }
        if (tip_trimmed != published_head && candidate.head_sha != published_head)
            || held_by_worktree(process_env, workspace_path, &local_ref)?
        {
            let suffix = ours.rsplit('-').next().unwrap_or(ours.as_str());
            let aside = format!("{branch}-superseded-{suffix}");
            if let Some(refused) = rename(
                process_env,
                workspace_path,
                &["branch", "-m", branch, &aside],
            )? {
                return Ok(Adoption::Refused(refused));
            }
        }
    }
    // A local copy left in place sits at the published head, which `origin`
    // keeps, so `-M` loses nothing by replacing it.
    Ok(
        match rename(
            process_env,
            workspace_path,
            &["branch", "-M", &ours, branch],
        )? {
            Some(refused) => Adoption::Refused(refused),
            None => Adoption::Adopted,
        },
    )
}

/// Whether two commits name the identical tree (same content). A recommitted
/// patch (same parent, same tree, same message, different timestamp) names a
/// different commit with the same tree; that is not a divergence. Any Git
/// failure answers `false` so the caller keeps its original refusal.
fn same_tree(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    a: &str,
    b: &str,
) -> Result<bool, OrbitError> {
    let tree = |sha: &str| {
        git_output(
            process_env,
            workspace_path,
            &["rev-parse", "--verify", &format!("{sha}^{{tree}}")],
        )
    };
    Ok(match (tree(a), tree(b)) {
        (Ok(ta), Ok(tb)) => !ta.trim().is_empty() && ta.trim() == tb.trim(),
        _ => false,
    })
}

/// Whether a registered worktree has `local_ref` checked out.
fn held_by_worktree(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    local_ref: &str,
) -> Result<bool, OrbitError> {
    let listing = git_output_bytes(
        process_env,
        workspace_path,
        &["worktree", "list", "--porcelain", "-z"],
    )?;
    Ok(decode_worktree_porcelain(&listing)?
        .iter()
        .any(|record| record.branch.as_deref() == Some(local_ref)))
}

/// Run a branch rename; `Some` is why Git refused it.
fn rename(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    args: &[&str],
) -> Result<Option<String>, OrbitError> {
    let outcome = git_run(process_env, workspace_path, args)?;
    if outcome.success {
        return Ok(None);
    }
    Ok(Some(format!(
        "`git {}` failed: {}",
        args.join(" "),
        outcome.stderr.trim()
    )))
}
