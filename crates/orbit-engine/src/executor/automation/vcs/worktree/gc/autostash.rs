//! Edits `git rebase --autostash` or `git merge --autostash` put aside. Their
//! only reference is a file in the worktree's Git directory, which removing or
//! pruning the worktree deletes.

use orbit_common::OrbitError;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::state_file::{self, OBJECT_ID_LIMIT};
use super::sweep::WorktreeGcReport;
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{git_output_bytes, git_output_with_env, git_success};
use crate::executor::automation::vcs::worktree::rescue::WorktreeGcRecovery;

/// The action of a worktree kept because such edits are not proven saved.
pub(super) const UNSAVED_ACTION: &str = "skipped:autostash_unsaved";

pub(super) const REBASE_FILES: [&str; 2] = ["rebase-merge/autostash", "rebase-apply/autostash"];

pub(super) const MERGE_FILE: &str = "MERGE_AUTOSTASH";

const MERGE_REMEDY: &str = "MERGE_AUTOSTASH holds edits a merge put aside; in this worktree run \
     `git merge --abort` to reapply them, or `git merge --quit` to move them to the stash list";

/// A partial clone answers for a missing object by fetching it, which writes to
/// the repository and proves nothing is held here.
const NO_LAZY_FETCH: [(&str, &str); 1] = [("GIT_NO_LAZY_FETCH", "1")];

/// The Git directory of the worktree at `path`.
pub(super) fn admin_dir(env: &dyn VcsEnvironment, path: &Path) -> Result<PathBuf, OrbitError> {
    git_directory(env, path, "--absolute-git-dir")
}

/// The directory `git rev-parse <query>` names in `path`, byte for byte: a
/// path need not be UTF-8 and may end in a space, and one taken as trimmed
/// text can name a directory that is not there, which reads as holding
/// nothing.
pub(super) fn git_directory(
    env: &dyn VcsEnvironment,
    path: &Path,
    query: &str,
) -> Result<PathBuf, OrbitError> {
    let mut printed = git_output_bytes(env, path, &["rev-parse", query])?;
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
                OrbitError::Execution(format!("git rev-parse {query} is not UTF-8: {error}"))
            })
    }
}

/// Whether `admin` holds the state file `name`. Anything but a plain absence
/// counts.
pub(super) fn present(admin: &Path, name: &str) -> bool {
    !matches!(
        fs::symlink_metadata(admin.join(name)),
        Err(error) if error.kind() == ErrorKind::NotFound
    )
}

/// The commit the state file `name` under `admin` records, proven readable in
/// full from `cwd`. `None` when there is no file; `Err` says why it cannot be
/// proven saved.
pub(super) fn proven(
    env: &dyn VcsEnvironment,
    cwd: &Path,
    admin: &Path,
    name: &str,
) -> Result<Option<String>, String> {
    let read = |args: &[&str]| {
        git_output_with_env(env, cwd, args, &NO_LAZY_FETCH).map_err(|error| error.to_string())
    };
    let recorded = match state_file::read(&admin.join(name), OBJECT_ID_LIMIT) {
        Ok(Some(value)) => value,
        Ok(None) => return Ok(None),
        Err(error) => return Err(format!("cannot read {name}: {error}")),
    };
    // Only a full object id: a name such as HEAD resolves to another commit.
    let oid = recorded.trim();
    if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("{name} does not hold a commit id"));
    }
    let unreadable = |error| format!("cannot read the commit {name} names: {error}");
    let commit =
        read(&["rev-parse", "--verify", &format!("{oid}^{{commit}}")]).map_err(unreadable)?;
    if commit != oid {
        return Err(format!("{name} does not name a commit"));
    }
    // Git reads every object the commit adds to the one it was made on and
    // fails on one it cannot. It prints nothing, so a long history costs no
    // memory.
    read(&[
        "rev-list",
        "--objects",
        "--verify-objects",
        "--quiet",
        oid,
        "--not",
        &format!("{oid}^1"),
        "--",
    ])
    .map_err(unreadable)?;
    Ok(Some(commit))
}

/// The commits holding the edits a rebase in `path` put aside, each proven.
pub(super) fn commits(env: &dyn VcsEnvironment, path: &Path) -> Result<Vec<String>, String> {
    let admin = admin_dir(env, path).map_err(|error| error.to_string())?;
    REBASE_FILES
        .iter()
        .filter_map(|name| proven(env, path, &admin, name).transpose())
        .collect()
}

/// Keep `commit` reachable whatever Git's expiry makes of the state file:
/// `git gc` does not count `MERGE_AUTOSTASH` as a use of its commit.
pub(super) fn pin(
    env: &dyn VcsEnvironment,
    repo: &Path,
    commit: &str,
) -> Result<WorktreeGcRecovery, String> {
    let reference = format!("refs/orbit/autostash/{commit}");
    git_success(env, repo, &["update-ref", &reference, commit])
        .map_err(|error| format!("cannot retain the put-aside edits: {error}"))?;
    Ok(WorktreeGcRecovery {
        source: "autostash_ref".into(),
        location: reference,
        commit: commit.into(),
    })
}

/// For a worktree that stays: pin, on a deleting sweep, each commit holding
/// edits that a merge or a rebase put aside, and report the first. Each one
/// that cannot be proven saved is named in the detail.
pub(super) fn retain(
    env: &dyn VcsEnvironment,
    repo: &Path,
    path: &Path,
    delete: bool,
    report: &mut WorktreeGcReport,
) {
    let mut unsaved = Vec::new();
    match admin_dir(env, path) {
        Ok(admin) => {
            for name in REBASE_FILES.into_iter().chain([MERGE_FILE]) {
                let pinned = proven(env, path, &admin, name).and_then(|commit| match commit {
                    Some(commit) if delete => pin(env, repo, &commit).map(Some),
                    _ => Ok(None),
                });
                match pinned {
                    Ok(recovery) => report.recovery = report.recovery.take().or(recovery),
                    Err(reason) => unsaved.push(reason),
                }
            }
        }
        Err(error) => unsaved.push(format!("cannot look for put-aside edits: {error}")),
    }
    for reason in unsaved {
        report.detail = Some(match report.detail.take() {
            // The keep that answered for this worktree may have named it.
            Some(detail) if detail.contains(&reason) => detail,
            Some(detail) => format!("{detail}; {reason}"),
            None => reason,
        });
    }
}

/// Keep a worktree holding edits a merge put aside; a deleting sweep also pins
/// them.
pub(super) fn keep_merge(
    env: &dyn VcsEnvironment,
    repo: &Path,
    admin: &Path,
    delete: bool,
    mut report: WorktreeGcReport,
) -> WorktreeGcReport {
    let pinned = proven(env, repo, admin, MERGE_FILE).and_then(|commit| match commit {
        Some(commit) if delete => pin(env, repo, &commit).map(Some),
        _ => Ok(None),
    });
    report.action = UNSAVED_ACTION.into();
    report.detail = Some(match pinned {
        Ok(recovery) => {
            report.recovery = recovery;
            MERGE_REMEDY.into()
        }
        Err(reason) => format!("{reason}; {MERGE_REMEDY}"),
    });
    report
}

/// Why a worktree that is no longer stopped in a rebase must still be kept:
/// a state file holds such edits, and no recovery carries them from there.
pub(super) fn left_behind(
    env: &dyn VcsEnvironment,
    path: &Path,
) -> Result<Option<String>, OrbitError> {
    let admin = admin_dir(env, path)?;
    let name = REBASE_FILES.into_iter().find(|name| present(&admin, name));
    Ok(name.map(|name| {
        format!(
            "{name} holds edits a rebase put aside, and this worktree is no longer stopped in \
             that rebase; run `git rebase --quit` in it to move them to the stash list"
        )
    }))
}
