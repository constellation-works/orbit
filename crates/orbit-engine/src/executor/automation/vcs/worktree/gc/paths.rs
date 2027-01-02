use orbit_common::OrbitError;
use orbit_types::workflow::JobRun;
use serde_json::Value;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use super::autostash;
use super::state_file::{self, NAME_LIMIT};
use super::sweep::{WorktreeGcOptions, WorktreeGcReport};
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{git_command_success, git_output};
use crate::executor::automation::vcs::worktree::cleanup::restore_owner_access;
use crate::executor::automation::vcs::worktree::{WorktreeIdentity, resolve_shared_worktree_path};

/// The names directly under the managed worktree root, read once so a sweep
/// over a long run history indexes only the derived paths that exist.
pub(super) struct WorktreeRootListing {
    root: PathBuf,
    names: HashSet<OsString>,
}

impl WorktreeRootListing {
    /// Every entry of any type; an absent root lists nothing. `None` when the
    /// root cannot be named or read, so the caller indexes every path.
    pub(super) fn read(process_env: &dyn VcsEnvironment, repo_root: &Path) -> Option<Self> {
        let sentinel =
            resolve_shared_worktree_path(process_env, repo_root, "gc-root-sentinel").ok()?;
        let root = sentinel.parent()?.to_path_buf();
        let names = match fs::read_dir(&root) {
            Ok(entries) => entries
                .map(|entry| entry.map(|entry| entry.file_name()))
                .collect::<Result<_, _>>()
                .ok()?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => HashSet::new(),
            Err(_) => return None,
        };
        Some(Self { root, names })
    }

    /// Whether `path` is one of the listed entries.
    pub(super) fn contains(&self, path: &Path) -> bool {
        path.file_name()
            .is_some_and(|name| self.names.contains(name))
            && path.parent() == Some(self.root.as_path())
    }
}

/// A run whose stored token cannot name a directory. Setup never created one
/// for it, so the report has no path; the sweep continues and the entry stays
/// visible until the record is pruned.
pub(super) fn unresolvable_run_report(run: &JobRun, error: &OrbitError) -> WorktreeGcReport {
    let task_ids = attributed_task_ids(run);
    WorktreeGcReport {
        task_id: (!task_ids.is_empty()).then(|| task_ids.join(",")),
        action: format!("failed:{error}"),
        ..WorktreeGcReport::for_run(Path::new(""), run)
    }
}

/// Every directory this run could have left behind, primary path first.
///
/// The identity is re-derived with the same rule `setup_worktree` used
/// (ORB-10427) — never re-spelled here. A run whose input names no task never
/// reached `setup_worktree`; its worktree, if any, is the shared batch
/// worktree keyed by run id.
pub fn run_worktree_paths(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    run: &JobRun,
) -> Result<Vec<PathBuf>, OrbitError> {
    let input = run.input.as_ref().unwrap_or(&Value::Null);
    let Ok(identity) = WorktreeIdentity::from_input(input, Some(&run.run_id)) else {
        return Ok(vec![resolve_shared_worktree_path(
            process_env,
            repo_root,
            &run.run_id,
        )?]);
    };
    let mut paths = vec![identity.path(process_env, repo_root)?];
    paths.extend(identity.fallback_path(process_env, repo_root)?);
    Ok(paths)
}

/// The tasks a run's worktree serves, empty when the run names none.
pub(super) fn attributed_task_ids(run: &JobRun) -> Vec<String> {
    WorktreeIdentity::from_input(
        run.input.as_ref().unwrap_or(&Value::Null),
        Some(&run.run_id),
    )
    .map(|identity| identity.task_ids)
    .unwrap_or_default()
}

pub(super) fn on_disk_worktrees(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
) -> Result<Vec<PathBuf>, OrbitError> {
    let sentinel = resolve_shared_worktree_path(process_env, repo_root, "gc-root-sentinel")?;
    let Some(root) = sentinel.parent() else {
        return Ok(Vec::new());
    };
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut paths = Vec::new();
    for entry in fs::read_dir(root).map_err(|error| {
        OrbitError::Execution(format!(
            "failed to inventory worktree root '{}': {error}",
            root.display()
        ))
    })? {
        let entry = entry.map_err(|error| {
            OrbitError::Execution(format!(
                "failed to read an entry under '{}': {error}",
                root.display()
            ))
        })?;
        if entry
            .file_type()
            .map_err(|error| {
                OrbitError::Execution(format!(
                    "failed to inspect '{}': {error}",
                    entry.path().display()
                ))
            })?
            .is_dir()
        {
            paths.push(entry.path());
        }
    }
    Ok(paths)
}

/// The local branch an interrupted rebase names, `None` when there is no
/// rebase state. A state directory without `head-name` is refused, because
/// nothing says what it was rebasing; `git am` leaves one too.
fn rebase_branch(
    process_env: &dyn VcsEnvironment,
    worktree: &Path,
    admin: &Path,
) -> Result<Option<String>, OrbitError> {
    let mut found = None;
    for directory in ["rebase-merge", "rebase-apply"] {
        let name = format!("{directory}/head-name");
        match state_file::read(admin, &name, NAME_LIMIT) {
            Ok(Some(value)) => {
                let full = value.trim();
                let short = full
                    .strip_prefix("refs/heads/")
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        OrbitError::Execution("rebase does not name a local branch".into())
                    })?;
                if found.is_some()
                    || !git_command_success(
                        process_env,
                        worktree,
                        &["check-ref-format", "--branch", short],
                    )?
                {
                    return Err(OrbitError::Execution(
                        "ambiguous or invalid rebase branch".into(),
                    ));
                }
                found = Some(short.to_owned());
            }
            Ok(None) if autostash::present(admin, directory) => {
                return Err(OrbitError::Execution(format!(
                    "incomplete rebase state: '{directory}' has no head-name"
                )));
            }
            Ok(None) => {}
            Err(error) => {
                return Err(OrbitError::Execution(format!(
                    "cannot read rebase branch: {error}"
                )));
            }
        }
    }
    Ok(found)
}

pub(super) fn branch_name(
    process_env: &dyn VcsEnvironment,
    worktree: &Path,
) -> Result<(String, bool), OrbitError> {
    let admin = autostash::admin_dir(process_env, worktree)?;
    // Validate `head-name` even when HEAD is on a branch: `git status` still
    // opens it and stalls on a non-regular file such as a named pipe.
    let rebase_branch = rebase_branch(process_env, worktree, &admin)?;
    let branch = git_output(
        process_env,
        worktree,
        &["rev-parse", "--abbrev-ref", "HEAD"],
    )?;
    let branch = branch.trim();
    if !branch.is_empty() && branch != "HEAD" {
        return Ok((branch.to_string(), false));
    }
    rebase_branch.map(|branch| (branch, true)).ok_or_else(|| {
        OrbitError::Execution(format!(
            "cannot safely collect detached worktree '{}'",
            worktree.display()
        ))
    })
}

/// Why Git holds this worktree locked (`git worktree lock`), if it does. The
/// lock is the hold an operator or tool can take on a run checkout; Orbit
/// itself takes none. Git refuses to remove a locked worktree, with or
/// without a single `--force`, so a lock taken after this check still keeps
/// it. A lock file GC cannot read counts as held.
pub(super) fn worktree_lock(
    process_env: &dyn VcsEnvironment,
    worktree: &Path,
) -> Result<Option<String>, OrbitError> {
    let admin_dir = autostash::admin_dir(process_env, worktree)?;
    match state_file::read(&admin_dir, "locked", NAME_LIMIT) {
        Ok(Some(reason)) if reason.trim().is_empty() => {
            Ok(Some("Git holds this worktree locked".into()))
        }
        Ok(Some(reason)) => Ok(Some(format!(
            "Git holds this worktree locked: {}",
            reason.trim()
        ))),
        Ok(None) => Ok(None),
        Err(error) => Ok(Some(format!(
            "cannot read the worktree's Git lock: {error}"
        ))),
    }
}

pub(super) fn branch_exists(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    branch: &str,
) -> bool {
    git_command_success(
        process_env,
        repo_root,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .unwrap_or(false)
}

/// The size of a kept directory, when the sweep deletes or estimates. A walk
/// that fails (the directory vanished or is unreadable) reports no size.
pub(super) fn retained_bytes(path: &Path, options: &WorktreeGcOptions) -> Option<u64> {
    if !(options.delete || options.estimate_bytes) {
        return None;
    }
    fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
        .then(|| directory_bytes(path).ok())
        .flatten()
}

/// The bytes removing `path` would free, for a directory the sweep has
/// already decided to remove; zero unless it deletes or estimates.
///
/// A deleting sweep first restores owner access: a directory the owner cannot
/// search fails this walk before the removal's own repair would run. A dry
/// run changes no permissions.
pub(super) fn removal_bytes(path: &Path, options: &WorktreeGcOptions) -> Result<u64, OrbitError> {
    if options.delete {
        restore_owner_access(path);
    }
    if options.delete || options.estimate_bytes {
        directory_bytes(path)
    } else {
        Ok(0)
    }
}

pub(super) fn directory_bytes(path: &Path) -> Result<u64, OrbitError> {
    let mut total = 0u64;
    let mut pending = vec![path.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in fs::read_dir(&current).map_err(|error| {
            OrbitError::Execution(format!(
                "failed to measure worktree '{}': {error}",
                current.display()
            ))
        })? {
            let entry = entry.map_err(|error| {
                OrbitError::Execution(format!(
                    "failed to measure an entry under '{}': {error}",
                    current.display()
                ))
            })?;
            let metadata = fs::symlink_metadata(entry.path()).map_err(|error| {
                OrbitError::Execution(format!(
                    "failed to measure '{}': {error}",
                    entry.path().display()
                ))
            })?;
            total = total.saturating_add(metadata.len());
            if metadata.is_dir() {
                pending.push(entry.path());
            }
        }
    }
    Ok(total)
}
