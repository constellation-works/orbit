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

/// Result of inspecting missing-checkout entries before a prune.
pub(super) struct MissingCheckouts {
    pub(super) reports: Vec<WorktreeGcReport>,
    /// Entries whose `gitdir` record could not be read, preventing a prune.
    pub(super) unreadable: Vec<UnreadableEntry>,
}

/// An entry whose `gitdir` record failed or was refused during a read.
pub(super) struct UnreadableEntry {
    pub(super) path: PathBuf,
    pub(super) reason: String,
}

/// Outcome of reading a worktree entry's `gitdir` record.
enum GitdirRecord {
    /// A path Git can follow to the checkout's `.git` file.
    Path(PathBuf),
    /// No `gitdir` file exists under the entry.
    Absent,
    /// The file was read, but its contents are not a path Git can follow.
    Invalid,
    /// Reading the file failed or was refused.
    Unreadable(std::io::Error),
}

/// Log each unreadable `gitdir` entry that prevented `git worktree prune`.
pub(super) fn warn_skipped_prune(unreadable: &[UnreadableEntry]) {
    for entry in unreadable {
        tracing::warn!(
            path = %entry.path.display(),
            reason = %entry.reason,
            "skipped `git worktree prune`"
        );
    }
}

/// `git worktree prune`, which drops the entry of every missing checkout, run
/// once each of those entries is saved or locked. Where that cannot be proven,
/// nothing is pruned.
pub fn prune_worktrees(env: &dyn VcsEnvironment, repo_root: &Path) -> Result<(), OrbitError> {
    match keep_put_aside_edits(env, repo_root, true) {
        Ok(missing) => {
            for report in missing.reports {
                tracing::info!(
                    path = %report.path.display(),
                    action = %report.action,
                    detail = report.detail.as_deref().unwrap_or_default(),
                    "kept the put-aside edits of a missing checkout"
                );
            }
            if !missing.unreadable.is_empty() {
                warn_skipped_prune(&missing.unreadable);
                return Ok(());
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
) -> Result<MissingCheckouts, OrbitError> {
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
            return Ok(MissingCheckouts {
                reports: Vec::new(),
                unreadable: Vec::new(),
            });
        }
        Err(error) => return Err(failed(error)),
    };
    let mut reports = Vec::new();
    let mut unreadable_entries = Vec::new();
    for entry in entries {
        let entry = entry.map_err(failed)?;
        // A stray file, or a link, is not a worktree entry.
        if !entry.file_type().map_err(failed)?.is_dir() {
            continue;
        }
        let admin = entry.path();
        let (link, unreadable) = match recorded_link(&admin) {
            GitdirRecord::Path(path) if is_file(&path) => continue,
            GitdirRecord::Path(path) => (Some(path), None),
            GitdirRecord::Absent | GitdirRecord::Invalid => (None, None),
            GitdirRecord::Unreadable(error) => (None, Some(error)),
        };
        let names: Vec<&str> = REBASE_FILES
            .into_iter()
            .chain([MERGE_FILE])
            .filter(|name| autostash::present(&admin, name))
            .collect();
        if let Some(error) = unreadable {
            let reason = error.to_string();
            if names.is_empty() {
                reports.push(WorktreeGcReport {
                    action: UNSAVED_ACTION.to_string(),
                    detail: Some(format!(
                        "cannot read gitdir: {reason}. The entry {} could not be verified, so \
                         this pass skips `git worktree prune`",
                        admin.display()
                    )),
                    ..WorktreeGcReport::blank(&admin)
                });
            } else {
                reports.extend(keep(env, repo_root, &admin, &admin, &names, delete)?);
            }
            unreadable_entries.push(UnreadableEntry {
                path: admin,
                reason,
            });
            continue;
        }
        if names.is_empty() {
            continue;
        }
        let checkout = link
            .as_deref()
            .and_then(Path::parent)
            .map_or_else(|| admin.clone(), PathBuf::from);
        reports.extend(keep(env, repo_root, &admin, &checkout, &names, delete)?);
    }
    Ok(MissingCheckouts {
        reports,
        unreadable: unreadable_entries,
    })
}

/// Where the entry says its checkout's `.git` file is, read as Git reads it:
/// only the line ending is not part of the path.
fn recorded_link(admin: &Path) -> GitdirRecord {
    let bytes = match state_file::read_bytes(admin, "gitdir", NAME_LIMIT) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return GitdirRecord::Absent,
        Err(error) => return GitdirRecord::Unreadable(error),
    };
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
        if !path.is_empty() && !path.contains(&0) {
            GitdirRecord::Path(admin.join(OsStr::from_bytes(path)))
        } else {
            GitdirRecord::Invalid
        }
    }
    #[cfg(not(unix))]
    {
        let Ok(text) = String::from_utf8(bytes) else {
            return GitdirRecord::Invalid;
        };
        let path = text.trim_end_matches(['\n', '\r']);
        if !path.is_empty() && !path.contains('\0') {
            GitdirRecord::Path(admin.join(path))
        } else {
            GitdirRecord::Invalid
        }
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
