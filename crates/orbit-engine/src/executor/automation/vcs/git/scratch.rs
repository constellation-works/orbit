//! Git-directory path resolution and throwaway indexes.

use orbit_common::OrbitError;
use std::path::{Path, PathBuf};

use super::{git_output, git_output_with_env};
use crate::context::VcsEnvironment;

/// Prefix of the unique directory a scratch index lives in.
const SCRATCH_INDEX_DIR_PREFIX: &str = "orbit-scratch-index-";

/// Absolute path of `name` inside `workspace`'s Git directory.
///
/// `rev-parse --git-path` answers relative to the worktree when its Git
/// directory is inside it, so a relative answer is joined to `workspace`.
pub(crate) fn git_path(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    name: &str,
) -> Result<PathBuf, OrbitError> {
    let path = PathBuf::from(git_output(
        process_env,
        workspace,
        &["rev-parse", "--git-path", name],
    )?);
    Ok(if path.is_absolute() {
        path
    } else {
        workspace.join(path)
    })
}

/// Run `body` against a fresh, unique scratch index in `workspace`'s private
/// Git directory, so the real index and any concurrent scratch index are
/// untouched. `body` receives the environment that selects the index.
///
/// The index lives in a directory removed when the guard drops, on success,
/// error or panic alike. A removal failure is logged: it never replaces
/// `body`'s result.
pub(crate) fn with_scratch_index<T>(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    body: impl FnOnce(&[(&str, &str)]) -> Result<T, OrbitError>,
) -> Result<T, OrbitError> {
    let git_dir = git_path(process_env, workspace, SCRATCH_INDEX_DIR_PREFIX)?;
    let parent = git_dir.parent().ok_or_else(|| {
        OrbitError::Io(format!(
            "scratch index: Git path '{}' has no parent directory",
            git_dir.display()
        ))
    })?;
    let dir = tempfile::Builder::new()
        .prefix(SCRATCH_INDEX_DIR_PREFIX)
        .tempdir_in(parent)
        .map_err(|error| {
            OrbitError::Io(format!(
                "failed to create scratch index directory in '{}': {error}",
                parent.display()
            ))
        })?;
    // The index file itself must not pre-exist: Git rejects an empty one.
    let index = dir.path().join("index").to_string_lossy().into_owned();
    let result = body(&[("GIT_INDEX_FILE", index.as_str())]);
    let path = dir.path().to_path_buf();
    if let Err(error) = dir.close() {
        tracing::warn!(index = %path.display(), %error, "scratch index left behind");
    }
    result
}

/// The tree `HEAD` plus the working tree would commit, built in a scratch
/// index. `paths`, when given, limits staging to those literal paths. The
/// real index is neither read nor written.
pub(crate) fn working_tree_snapshot(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    paths: Option<&[String]>,
) -> Result<String, OrbitError> {
    with_scratch_index(process_env, workspace, |scratch| {
        git_output_with_env(process_env, workspace, &["read-tree", "HEAD"], scratch)?;
        match paths {
            Some(paths) => {
                let mut args = vec!["--literal-pathspecs", "add", "--all", "--"];
                args.extend(paths.iter().map(String::as_str));
                git_output_with_env(process_env, workspace, &args, scratch)?;
            }
            None => {
                git_output_with_env(
                    process_env,
                    workspace,
                    &["add", "--all", "--", "."],
                    scratch,
                )?;
            }
        }
        git_output_with_env(process_env, workspace, &["write-tree"], scratch)
    })
}

pub(in crate::executor::automation::vcs) fn merge_in_progress(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
) -> Result<bool, OrbitError> {
    git_path(process_env, workspace_path, "MERGE_HEAD")?
        .try_exists()
        .map_err(|error| {
            OrbitError::Io(format!(
                "failed to inspect merge state for '{}': {error}",
                workspace_path.display()
            ))
        })
}

pub(in crate::executor::automation::vcs) fn rebase_in_progress(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
) -> Result<bool, OrbitError> {
    for state_dir in ["rebase-merge", "rebase-apply"] {
        let path = git_path(process_env, workspace_path, state_dir)?;
        if path.is_dir() {
            return Ok(true);
        }
    }
    Ok(false)
}
