//! Managed paths and temporary detached Git checkouts shared by validation and delivery.

use orbit_common::OrbitError;
use orbit_types::workflow::automation::SourceRevision;
use std::path::{Path, PathBuf};

use super::command::{git_output, git_run};
use crate::context::VcsEnvironment;

/// Where a short-lived detached checkout (a base rerun, host evidence) goes:
/// the managed worktree root of the primary checkout that owns `repo`'s Git
/// common directory, never the common directory itself. The Linux Git
/// protection scan refuses any symlink under the common directory, and a
/// checkout of a repository with symlinked files is not Git metadata.
pub(in crate::executor::automation::vcs) fn scratch_checkout_path(
    process_env: &dyn VcsEnvironment,
    repo: &Path,
    dir_name: &str,
) -> Result<PathBuf, OrbitError> {
    let common = process_env.git_common_dir(repo)?;
    let primary = common
        .parent()
        .filter(|_| common.file_name().is_some_and(|name| name == ".git"))
        .ok_or_else(|| {
            OrbitError::Execution(format!(
                "Git common directory '{}' is not a primary checkout's `.git`",
                common.display()
            ))
        })?;
    worktree_directory(process_env, primary, dir_name)
}

/// The directory holding managed worktrees for `repo_root`:
/// `$ORBIT_WORKTREE_ROOT/<repo_name>` when configured, otherwise
/// `<repo_root>/.orbit/state/worktrees`.
pub(in crate::executor::automation::vcs) fn worktree_directory_root(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
) -> Result<PathBuf, OrbitError> {
    match worktree_root(process_env) {
        Some(root) => Ok(root.join(repo_name(repo_root)?)),
        None => Ok(repo_root.join(".orbit").join("state").join("worktrees")),
    }
}

/// Join `dir_name` as one child of the worktree root. A name that is not a
/// single normal component, or a join that does not stay under that root,
/// is rejected.
pub(in crate::executor::automation::vcs) fn worktree_directory(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    dir_name: &str,
) -> Result<PathBuf, OrbitError> {
    let parent = worktree_directory_root(process_env, repo_root)?;
    if !is_single_worktree_component(dir_name) {
        return Err(OrbitError::InvalidInput(format!(
            "worktree directory '{dir_name}' must be a single component under '{}'",
            parent.display()
        )));
    }
    let path = parent.join(dir_name);
    if path.parent() != Some(parent.as_path()) {
        return Err(OrbitError::InvalidInput(format!(
            "worktree path '{}' escapes '{}'",
            path.display(),
            parent.display()
        )));
    }
    Ok(path)
}

fn is_single_worktree_component(dir_name: &str) -> bool {
    orbit_common::fs::path::is_single_path_component(dir_name)
        && !dir_name.starts_with('-')
        && !dir_name.starts_with('.')
}

fn worktree_root(process_env: &dyn VcsEnvironment) -> Option<PathBuf> {
    process_env
        .command_inputs()
        .orbit_worktree_root()
        .and_then(std::ffi::OsStr::to_str)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn repo_name(repo_root: &Path) -> Result<&str, OrbitError> {
    repo_root
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            OrbitError::Execution(format!(
                "cannot derive repository name from '{}'",
                repo_root.display()
            ))
        })
}

/// Check `commit` out into a fresh detached worktree at `worktree`, run `operation`
/// there, then remove the worktree whatever `operation` returned.
pub(in crate::executor::automation::vcs) fn in_detached_worktree<T>(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    worktree: &Path,
    commit: &str,
    operation: impl FnOnce(&Path) -> T,
) -> Result<T, OrbitError> {
    remove_worktree(process_env, workspace_path, worktree);
    if let Some(parent) = worktree.parent() {
        orbit_common::fs::io::create_private_dir_all(parent).map_err(|error| {
            OrbitError::Execution(format!("create '{}': {error}", parent.display()))
        })?;
    }
    let path = worktree.to_string_lossy();
    let added = git_run(
        process_env,
        workspace_path,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            "--end-of-options",
            &path,
            commit,
        ],
    )?;
    if !added.success {
        remove_worktree(process_env, workspace_path, worktree);
        return Err(OrbitError::Execution(format!(
            "git worktree add {commit}: {}",
            added.stderr.trim()
        )));
    }
    let result = operation(worktree);
    remove_worktree(process_env, workspace_path, worktree);
    Ok(result)
}

/// Best-effort removal of a base worktree and its registration. Only this
/// checkout's own entry goes: a prune would take every missing one.
fn remove_worktree(process_env: &dyn VcsEnvironment, workspace_path: &Path, worktree: &Path) {
    let path = worktree.to_string_lossy();
    let remove = ["worktree", "remove", "--force", "--end-of-options", &path];
    // Git also drops the entry of a checkout that is already gone.
    let _ = git_run(process_env, workspace_path, &remove);
    if worktree.exists() {
        match std::fs::remove_dir_all(worktree) {
            Ok(()) => {
                let _ = git_run(process_env, workspace_path, &remove);
            }
            Err(error) => tracing::warn!(
                path = %worktree.display(),
                "could not remove the required validation base worktree: {error}"
            ),
        }
    }
}

/// Resolve a commit-ish to its commit and tree ids.
pub fn revision(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    spec: &str,
) -> Result<SourceRevision, OrbitError> {
    let commit = git_output(
        process_env,
        workspace_path,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{spec}^{{commit}}"),
        ],
    )?;
    let tree = git_output(
        process_env,
        workspace_path,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{commit}^{{tree}}"),
        ],
    )?;
    Ok(SourceRevision { commit, tree })
}
