//! Git-directory path resolution and throwaway indexes.

use orbit_common::OrbitError;
use orbit_exec::git::Command;
use std::path::{Path, PathBuf};

use super::command::git_output_bytes;
use super::timeout::command_timeout;
use crate::context::VcsEnvironment;

/// Prefix of the unique directory a scratch index lives in.
const SCRATCH_INDEX_DIR_PREFIX: &str = "orbit-scratch-index-";

pub(crate) struct ScratchIndex<'a> {
    process_env: &'a dyn VcsEnvironment,
    workspace: &'a Path,
    index: PathBuf,
}

impl ScratchIndex<'_> {
    pub(crate) fn git_index_output(
        &self,
        args: &[&str],
        stdin: Option<&[u8]>,
    ) -> Result<String, OrbitError> {
        let timeout_ms = command_timeout(args)?;
        let stdout = Command::new(
            self.process_env.command_inputs(),
            self.workspace,
            args,
            timeout_ms,
        )
        .run_with_index(&self.index, stdin)?
        .checked(self.workspace, args)?;
        Ok(stdout.trim().to_owned())
    }
}

/// Absolute path of `name` inside `workspace`'s Git directory.
///
/// `rev-parse --git-path` answers relative to the worktree when its Git
/// directory is inside it, so a relative answer is joined to `workspace`.
pub(crate) fn git_path(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    name: &str,
) -> Result<PathBuf, OrbitError> {
    let path = git_rev_parse_path(process_env, workspace, &["--git-path", name])?;
    Ok(if path.is_absolute() {
        path
    } else {
        workspace.join(path)
    })
}

/// Read a path from `git rev-parse`, removing only Git's line terminator.
pub(in crate::executor::automation::vcs) fn git_rev_parse_path(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    query: &[&str],
) -> Result<PathBuf, OrbitError> {
    let mut args = vec!["rev-parse"];
    args.extend_from_slice(query);
    let mut printed = git_output_bytes(process_env, workspace, &args)?;
    if printed.last() == Some(&b'\n') {
        printed.pop();
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;

        Ok(PathBuf::from(std::ffi::OsString::from_vec(printed)))
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(printed)
            .map(PathBuf::from)
            .map_err(|error| {
                OrbitError::Execution(format!(
                    "git {} did not print a UTF-8 path: {error}",
                    args.join(" ")
                ))
            })
    }
}

/// Run `body` against a fresh, unique scratch index in `workspace`'s private
/// Git directory, so the real index and any concurrent scratch index are
/// untouched. `body` receives a handle that runs Git with that index.
///
/// The index lives in a directory removed when the guard drops, on success,
/// error or panic alike. A removal failure is logged: it never replaces
/// `body`'s result.
pub(crate) fn with_scratch_index<T>(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    body: impl FnOnce(&ScratchIndex<'_>) -> Result<T, OrbitError>,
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
    let result = body(&ScratchIndex {
        process_env,
        workspace,
        index: dir.path().join("index"),
    });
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
        scratch.git_index_output(&["read-tree", "HEAD"], None)?;
        match paths {
            Some(paths) => {
                let mut args = vec!["--literal-pathspecs", "add", "--all", "--"];
                args.extend(paths.iter().map(String::as_str));
                scratch.git_index_output(&args, None)?;
            }
            None => {
                scratch.git_index_output(&["add", "--all", "--", "."], None)?;
            }
        }
        scratch.git_index_output(&["write-tree"], None)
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
