//! Edits put aside in a worktree whose checkout was deleted by hand. Any
//! `git worktree prune` drops the entry that records them, so every prune Orbit
//! runs saves them, or locks the entry, first.

use orbit_common::OrbitError;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use super::autostash::{self, MERGE_FILE, REBASE_FILES, UNSAVED_ACTION};
use super::state_file::{self, NAME_LIMIT};
use super::sweep::WorktreeGcReport;
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{git_rev_parse_path, git_success};

/// `git worktree prune`, which drops the entry of every missing checkout, run
/// once each of those entries is saved or locked. Where that cannot be proven,
/// nothing is pruned.
pub fn prune_worktrees(env: &dyn VcsEnvironment, repo_root: &Path) -> Result<(), OrbitError> {
    match keep_put_aside_edits(env, repo_root, true) {
        Ok(reports) => {
            for report in reports {
                tracing::info!(
                    path = %report.path.display(),
                    action = %report.action,
                    detail = report.detail.as_deref().unwrap_or_default(),
                    "kept the put-aside edits of a missing checkout"
                );
            }
            git_success(env, repo_root, &["worktree", "prune"])
        }
        Err(error) => {
            tracing::warn!(%error, "skipped `git worktree prune`");
            Ok(())
        }
    }
}

/// Save or protect the put-aside edits of every worktree whose checkout is
/// gone, whichever run or operator made it: a prune takes them all.
pub(super) fn keep_put_aside_edits(
    env: &dyn VcsEnvironment,
    repo_root: &Path,
    delete: bool,
) -> Result<Vec<WorktreeGcReport>, OrbitError> {
    let common = repo_root.join(git_rev_parse_path(env, repo_root, &["--git-common-dir"])?);
    let directory = common.join("worktrees");
    let failed = |error: std::io::Error| {
        OrbitError::Execution(format!(
            "failed to inspect worktree entries under '{}': {error}",
            directory.display()
        ))
    };
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        // The registry can be absent before the first linked worktree or
        // after the last is removed. A missing common Git directory makes
        // the inventory inconclusive and prevents pruning.
        Err(error) if error.kind() == ErrorKind::NotFound && common.is_dir() => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(failed(error)),
    };
    let mut reports = Vec::new();
    for entry in entries {
        let entry = entry.map_err(failed)?;
        // A stray file, or a link, is not a worktree entry.
        if !entry.file_type().map_err(failed)?.is_dir() {
            continue;
        }
        let admin = entry.path();
        let link = recorded_link(&admin);
        if link.as_deref().is_some_and(is_file) {
            continue;
        }
        let names: Vec<&str> = REBASE_FILES
            .into_iter()
            .chain([MERGE_FILE])
            .filter(|name| autostash::present(&admin, name))
            .collect();
        if names.is_empty() {
            continue;
        }
        let checkout = link
            .as_deref()
            .and_then(Path::parent)
            .map_or_else(|| admin.clone(), PathBuf::from);
        reports.extend(keep(env, repo_root, &admin, &checkout, &names, delete)?);
    }
    Ok(reports)
}

/// Where the entry says its checkout's `.git` file is, read as Git reads it:
/// only the line ending is not part of the path. `None` for a record Git
/// cannot follow.
fn recorded_link(admin: &Path) -> Option<PathBuf> {
    let bytes = state_file::read_bytes(&admin.join("gitdir"), NAME_LIMIT).ok()??;
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let mut path = bytes.as_slice();
        while let Some(rest) = path
            .strip_suffix(b"\n")
            .or_else(|| path.strip_suffix(b"\r"))
        {
            path = rest;
        }
        (!path.is_empty() && !path.contains(&0)).then(|| admin.join(OsStr::from_bytes(path)))
    }
    #[cfg(not(unix))]
    {
        let text = String::from_utf8(bytes).ok()?;
        let path = text.trim_end_matches(['\n', '\r']);
        (!path.is_empty() && !path.contains('\0')).then(|| admin.join(path))
    }
}

/// A checkout is there only when its `.git` file is: anything else, such as a
/// record that names a directory, is treated as gone.
fn is_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// One entry's report: its commits pinned to refs, so a prune loses nothing,
/// or the entry locked against every prune.
fn keep(
    env: &dyn VcsEnvironment,
    repo_root: &Path,
    admin: &Path,
    checkout: &Path,
    names: &[&str],
    delete: bool,
) -> Result<Vec<WorktreeGcReport>, OrbitError> {
    let report = |action: &str| WorktreeGcReport {
        action: action.to_string(),
        ..WorktreeGcReport::blank(checkout)
    };
    let commits = names
        .iter()
        .filter_map(|name| autostash::proven(env, repo_root, admin, name).transpose())
        .collect::<Result<Vec<_>, _>>();
    let saved = commits.and_then(|commits| {
        if !delete {
            return Ok(Vec::new());
        }
        commits
            .iter()
            .map(|commit| autostash::pin(env, repo_root, commit))
            .collect::<Result<Vec<_>, _>>()
    });
    match saved {
        Ok(_) if !delete => Ok(vec![report("would_save_autostash")]),
        Ok(recoveries) => Ok(recoveries
            .into_iter()
            .map(|recovery| WorktreeGcReport {
                recovery: Some(recovery),
                ..report("saved_autostash")
            })
            .collect()),
        Err(reason) => {
            if delete {
                lock(admin)?;
            }
            Ok(vec![WorktreeGcReport {
                detail: Some(format!(
                    "{reason}. The checkout is gone, so the worktree entry {} holds the edits; a \
                     deleting sweep locks it against pruning. Once they are recovered, delete its \
                     `locked` file",
                    admin.display()
                )),
                ..report(UNSAVED_ACTION)
            }])
        }
    }
}

/// What `git worktree lock` writes. Written here because Git cannot name an
/// entry whose record of its checkout is unreadable.
fn lock(admin: &Path) -> Result<(), OrbitError> {
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(admin.join("locked"))
        .and_then(|mut file| file.write_all(b"Orbit: put-aside edits are not saved\n"));
    match written {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => {
            Err(OrbitError::Execution(format!(
                "failed to lock worktree entry '{}': {error}",
                admin.display()
            )))
        }
        _ => Ok(()),
    }
}
