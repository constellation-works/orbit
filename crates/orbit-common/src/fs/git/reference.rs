//! Branch, common-directory, and ancestry queries over a Git checkout.

use std::path::{Path, PathBuf};

use super::command::{GitCommandOutput, run_git};
use crate::OrbitError;

/// What the checkout's HEAD resolves to, distinguishing detached and unresolved states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CurrentBranchStatus {
    /// HEAD names a branch, including an unborn branch with no commits.
    Named(String),
    /// HEAD resolves to a commit without a symbolic branch.
    DetachedHead,
    /// Git reported neither a branch name nor a resolvable HEAD.
    NoCurrentBranch,
}

/// What `git merge-base --is-ancestor` answered, as [`git_ancestry`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitAncestry {
    /// Exit 0: the first commit is an ancestor of (or equal to) the second.
    Ancestor,
    /// Exit 1: it is not.
    NotAncestor,
    /// Any other exit (such as 128, an unresolvable revision): Git could not
    /// answer. `code` is `None` when a signal ended the process.
    Unanswered {
        /// Child exit code, or `None` if the process was terminated by a signal.
        code: Option<i32>,
        /// Git's diagnostic for why it could not answer the ancestry question.
        stderr: String,
    },
}

/// Read symbolic HEAD first, then probe the commit to distinguish a detached checkout.
pub fn current_branch(
    env: &crate::EnvSnapshot,
    workspace_path: &Path,
) -> Result<CurrentBranchStatus, OrbitError> {
    branch_status(|args| run_git(env, workspace_path, args))
}

/// [`current_branch`] over the Git commands `git` runs.
pub(super) fn branch_status(
    git: impl Fn(&[&str]) -> Result<GitCommandOutput, OrbitError>,
) -> Result<CurrentBranchStatus, OrbitError> {
    let symbolic = git(&["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    if symbolic.success {
        let branch = symbolic.stdout.trim();
        if branch.is_empty() {
            return Ok(CurrentBranchStatus::NoCurrentBranch);
        }
        return Ok(CurrentBranchStatus::Named(branch.to_string()));
    }

    let verify_head = git(&["rev-parse", "--verify", "-q", "HEAD"])?;
    if verify_head.success {
        return Ok(CurrentBranchStatus::DetachedHead);
    }

    Ok(CurrentBranchStatus::NoCurrentBranch)
}

/// Prefer a recorded remote default, then a conventional local branch or the sole local branch.
pub fn default_branch(
    env: &crate::EnvSnapshot,
    workspace_path: &Path,
) -> Result<Option<String>, OrbitError> {
    for remote in preferred_remotes(env, workspace_path)? {
        if let Some(branch) = remote_default_branch(env, workspace_path, &remote)? {
            return Ok(Some(branch));
        }
    }

    let local_branches = local_branches(env, workspace_path)?;
    for branch in ["main", "master", "trunk", "develop", "development", "dev"] {
        if local_branches.iter().any(|candidate| candidate == branch) {
            return Ok(Some(branch.to_string()));
        }
    }

    if local_branches.len() == 1 {
        return Ok(local_branches.into_iter().next());
    }

    Ok(None)
}

fn preferred_remotes(
    env: &crate::EnvSnapshot,
    workspace_path: &Path,
) -> Result<Vec<String>, OrbitError> {
    let remotes = run_git(env, workspace_path, &["remote"])?;
    if !remotes.success {
        return Ok(Vec::new());
    }

    let mut names: Vec<String> = remotes
        .stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    names.sort();
    if let Some(origin_index) = names.iter().position(|name| name == "origin") {
        let origin = names.remove(origin_index);
        names.insert(0, origin);
    }
    Ok(names)
}

fn remote_default_branch(
    env: &crate::EnvSnapshot,
    workspace_path: &Path,
    remote: &str,
) -> Result<Option<String>, OrbitError> {
    let remote_head = run_git(
        env,
        workspace_path,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            &format!("refs/remotes/{remote}/HEAD"),
        ],
    )?;
    if !remote_head.success {
        return Ok(None);
    }

    let head = remote_head.stdout.trim();
    if let Some(branch) = head.strip_prefix(&format!("{remote}/")) {
        return Ok(Some(branch.to_string()));
    }
    if !head.is_empty() {
        return Ok(Some(head.to_string()));
    }
    Ok(None)
}

fn local_branches(
    env: &crate::EnvSnapshot,
    workspace_path: &Path,
) -> Result<Vec<String>, OrbitError> {
    let branches = run_git(
        env,
        workspace_path,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    )?;
    if !branches.success {
        return Ok(Vec::new());
    }

    Ok(branches
        .stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

/// Resolve Git's absolute common directory, shared by every linked worktree.
pub fn git_common_dir(
    env: &crate::EnvSnapshot,
    workspace_path: &Path,
) -> Result<PathBuf, OrbitError> {
    let output = run_git(
        env,
        workspace_path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    if !output.success {
        return Err(OrbitError::Execution(format!(
            "unable to locate shared Git directory in '{}': {}",
            workspace_path.display(),
            output.stderr.trim()
        )));
    }
    let raw = output.stdout.trim();
    if raw.is_empty() {
        return Err(OrbitError::Execution(format!(
            "unable to locate shared Git directory in '{}'",
            workspace_path.display()
        )));
    }
    Ok(PathBuf::from(raw))
}

/// Ask Git whether `ancestor` is an ancestor of `descendant` in `repo`.
///
/// Spawn and timeout failures propagate as [`run_git`] reports them. Each
/// caller decides whether [`GitAncestry::Unanswered`] reads as "not an
/// ancestor" or as an error.
pub fn git_ancestry(
    env: &crate::EnvSnapshot,
    repo: &Path,
    ancestor: &str,
    descendant: &str,
) -> Result<GitAncestry, OrbitError> {
    let answer = run_git(
        env,
        repo,
        &[
            "merge-base",
            "--is-ancestor",
            "--end-of-options",
            ancestor,
            descendant,
        ],
    )?;
    Ok(match answer.code {
        Some(0) => GitAncestry::Ancestor,
        Some(1) => GitAncestry::NotAncestor,
        code => GitAncestry::Unanswered {
            code,
            stderr: answer.stderr,
        },
    })
}
