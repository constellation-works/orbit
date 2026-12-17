//! Creating, removing and discarding the managed worktree of a resident cycle.

use orbit_common::OrbitError;
use orbit_common::fs::git::{GIT_CHECKOUT_TIMEOUT, GitCommandOutput, run_git, run_git_within};
use std::path::{Path, PathBuf};

use super::ownership::{
    OWNER_NONCE_FILE, Ownership, clear_owner_record, ownership, record_checkout_owner,
    record_created_directory, rollback_empty_created_directory,
};
use super::porcelain::{RegisteredWorktree, registered_worktree_state, worktree_is_registered};
use crate::runtime::Base;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorktreePathKind {
    Absent,
    Directory,
    NotDirectory,
}

/// Create (or reuse, for a resumed run) this cycle's managed worktree
/// at the workspace integration base.
///
/// Best-effort: a workspace whose base cannot be checked out (not a
/// Git repository, no commit yet) yields `None` and the cycle launches
/// as it did before, in the registered checkout. On a Git workspace —
/// the launch that was refused — the worktree is created and the
/// sandbox marks the launch managed. The error string is the reason a
/// worktree was not created, including a preserved pre-existing directory.
pub(crate) fn create_resident_cycle_worktree(
    rt: &Base,
    run_id: &str,
) -> (Option<PathBuf>, Option<String>) {
    match create_resident_cycle_worktree_inner(rt, run_id) {
        Ok(path) => (Some(path), None),
        Err(error) => {
            tracing::warn!(
                run_id,
                %error,
                "resident cycle launches without a managed worktree"
            );
            (None, Some(error.to_string()))
        }
    }
}

fn create_resident_cycle_worktree_inner(rt: &Base, run_id: &str) -> Result<PathBuf, OrbitError> {
    let path =
        resident_cycle_worktree_path(&rt.paths().worktrees_dir, run_id).ok_or_else(|| {
            OrbitError::InvalidInput(format!("run id '{run_id}' cannot name a worktree"))
        })?;
    refuse_if_symlink(&path)?;
    // A resumed run re-enters its live cycle: keep the worktree it
    // already holds, scratch included, rather than replacing it.
    if path.join(".git").exists() {
        let registered = worktree_is_registered(&rt.paths().repo_root, &path)?;
        if registered
            && matches!(
                ownership(&rt.paths().state_dir, run_id, &path),
                Ownership::Proven
            )
        {
            return path
                .canonicalize()
                .map_err(|error| OrbitError::Execution(format!("resolve worktree: {error}")));
        }
        let reason = if registered {
            "it has no matching owner record"
        } else {
            "it is not a registered worktree"
        };
        return Err(preserved(&path_text(&path), reason));
    }
    let branch = rt.workspace_base_branch();
    let branch = branch.strip_prefix("origin/").unwrap_or(branch);
    let head = crate::app::task::fetched_base_commit(rt)
        .or_else(|| {
            crate::app::task::commit_at(&rt.paths().repo_root, &format!("refs/heads/{branch}")).ok()
        })
        .ok_or_else(|| {
            OrbitError::Execution(format!(
                "resolve workspace integration base: neither refs/remotes/origin/{branch} \
                 nor refs/heads/{branch} resolves to a commit"
            ))
        })?;
    remove_resident_cycle_worktree(rt, run_id)?;
    if worktree_path_kind(&path)? != WorktreePathKind::Absent {
        return Err(preserved(
            &path_text(&path),
            "the path was still present after cleanup",
        ));
    }
    if let Some(parent) = path.parent() {
        orbit_common::fs::io::create_private_dir_all(parent).map_err(|error| {
            OrbitError::Execution(format!(
                "create worktree directory {}: {error}",
                parent.display()
            ))
        })?;
    }
    match orbit_common::fs::io::create_private_dir(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(preserved(
                &path_text(&path),
                "it appeared before this run could create it",
            ));
        }
        Err(error) => {
            return Err(OrbitError::Execution(format!(
                "create cycle worktree directory {}: {error}",
                path.display()
            )));
        }
    }
    if let Err(error) = record_created_directory(&rt.paths().state_dir, run_id, &path) {
        rollback_empty_created_directory(&path);
        return Err(error);
    }
    let target = utf8_path(&path)?;
    let workers = format!(
        "checkout.workers={}",
        std::thread::available_parallelism().map_or(1, |count| count.get().clamp(1, 16))
    );
    let output = run_git_within(
        &orbit_common::Env::capture(),
        &rt.paths().repo_root,
        &[
            "-c", &workers, "worktree", "add", "--detach", "--quiet", &target, &head,
        ],
        GIT_CHECKOUT_TIMEOUT,
    )
    .map_err(|error| OrbitError::Execution(error.to_string()))?;
    if !output.success {
        return Err(OrbitError::Execution(format!(
            "create cycle worktree {target} at {head}: {}",
            output.stderr.trim()
        )));
    }
    record_checkout_owner(&rt.paths().state_dir, run_id, &path)?;
    path.canonicalize()
        .map_err(|error| OrbitError::Execution(format!("resolve worktree {target}: {error}")))
}

/// Remove `run_id`'s cycle worktree, if it exists and this run may.
///
/// A registered worktree is removed by `git worktree remove --force`. An
/// unlocked one has its contents cleared first, so Git only unregisters
/// and removes the near-empty directory. A locked one is never cleared, and
/// Git's refusal leaves it untouched. If Git refuses an unlocked worktree
/// after the clear, its contents are already gone while its registration
/// remains. An unregistered directory is removed only with the owner record
/// written when this run created it.
pub(crate) fn remove_resident_cycle_worktree(rt: &Base, run_id: &str) -> Result<(), OrbitError> {
    let Some(path) = resident_cycle_worktree_path(&rt.paths().worktrees_dir, run_id) else {
        return Ok(());
    };
    let target = path_text(&path);
    match worktree_path_kind(&path)? {
        WorktreePathKind::Absent => {
            return clear_owner_record(&rt.paths().state_dir, run_id);
        }
        WorktreePathKind::NotDirectory => {
            return Err(preserved(&target, "it is not a directory this run created"));
        }
        WorktreePathKind::Directory => {}
    }
    let state_dir = &rt.paths().state_dir;
    let repo_root = &rt.paths().repo_root;
    match registered_worktree_state(repo_root, &path)? {
        RegisteredWorktree::Registered { locked } => {
            remove_registered_worktree(rt, run_id, &path, &target, locked)
        }
        RegisteredWorktree::NotRegistered => {
            remove_if_owned(repo_root, state_dir, run_id, &path, &target)
        }
    }
}

fn remove_registered_worktree(
    rt: &Base,
    run_id: &str,
    path: &Path,
    target: &str,
    locked: bool,
) -> Result<(), OrbitError> {
    if let Ownership::Denied(reason) = ownership(&rt.paths().state_dir, run_id, path) {
        return Err(preserved(target, &reason));
    }
    // Git refuses a locked worktree and that refusal must leave its
    // contents untouched, so only an unlocked worktree is cleared
    // first. Clearing is best-effort: on any failure Git's own removal
    // below still runs and reports the outcome.
    if !locked {
        let _ = clear_worktree_contents(path);
    }
    let path_arg = utf8_path(path)?;
    let output = run_git_within(
        &orbit_common::Env::capture(),
        &rt.paths().repo_root,
        &["worktree", "remove", "--force", &path_arg],
        GIT_CHECKOUT_TIMEOUT,
    )
    .map_err(|error| OrbitError::Execution(error.to_string()))?;
    if output.success {
        return clear_owner_record(&rt.paths().state_dir, run_id);
    }
    let detail = git_failure_detail(&output);
    Err(OrbitError::Execution(format!(
        "refused to remove registered resident cycle worktree {target}: {detail}"
    )))
}

/// Best-effort removal for a superseded cycle: a leftover costs disk,
/// never correctness, so a failure is recorded instead of raised.
///
/// The returned string is the refusal, when the worktree was kept.
pub(crate) fn discard_resident_cycle_worktree(rt: &Base, run_id: &str) -> Option<String> {
    match remove_resident_cycle_worktree(rt, run_id) {
        Ok(()) => None,
        Err(error) => {
            tracing::warn!(run_id, %error, "resident cycle worktree removal failed");
            Some(error.to_string())
        }
    }
}

/// The managed worktree for `run_id`'s cycle, or `None` when the run id
/// cannot name a single directory component.
pub(crate) fn resident_cycle_worktree_path(worktrees_dir: &Path, run_id: &str) -> Option<PathBuf> {
    if run_id.is_empty()
        || !run_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    Some(worktrees_dir.join(format!("resident-{run_id}")))
}

fn worktree_path_kind(path: &Path) -> Result<WorktreePathKind, OrbitError> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(WorktreePathKind::Absent),
        Err(error) => Err(preserved(
            &path_text(path),
            &format!("could not inspect it: {error}"),
        )),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Ok(WorktreePathKind::NotDirectory)
        }
        Ok(_) => Ok(WorktreePathKind::Directory),
    }
}

fn refuse_if_symlink(path: &Path) -> Result<(), OrbitError> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(preserved(
            &path_text(path),
            &format!("could not inspect it: {error}"),
        )),
        Ok(metadata) if metadata.file_type().is_symlink() => Err(preserved(
            &path_text(path),
            "it is a symlink, not a directory this run created",
        )),
        Ok(_) => Ok(()),
    }
}

fn remove_if_owned(
    repo_root: &Path,
    state_dir: &Path,
    run_id: &str,
    path: &Path,
    target: &str,
) -> Result<(), OrbitError> {
    let denied = match ownership(state_dir, run_id, path) {
        Ownership::Proven => None,
        Ownership::Denied(reason) => Some(reason),
    };
    if let Some(reason) = denied {
        return Err(preserved(target, &reason));
    }
    // A registration that appeared after the first check is Git's to keep.
    if worktree_is_registered(repo_root, path)? {
        return Err(preserved(
            target,
            "it became a registered worktree before fallback deletion",
        ));
    }
    if !matches!(ownership(state_dir, run_id, path), Ownership::Proven) {
        return Err(preserved(
            target,
            "ownership evidence changed before deletion",
        ));
    }
    std::fs::remove_dir_all(path).map_err(|error| {
        OrbitError::Execution(format!("remove cycle worktree {target}: {error}"))
    })?;
    clear_owner_record(state_dir, run_id)?;
    warn_if_prune_fails(repo_root, target);
    Ok(())
}

fn warn_if_prune_fails(repo_root: &Path, target: &str) {
    match run_git(
        &orbit_common::Env::capture(),
        repo_root,
        &["worktree", "prune"],
    ) {
        Ok(output) if output.success => {}
        Ok(output) => {
            tracing::warn!(
                target,
                stderr = %output.stderr.trim(),
                "resident cycle worktree prune failed after owned removal"
            );
        }
        Err(error) => {
            tracing::warn!(
                target,
                %error,
                "resident cycle worktree prune failed after owned removal"
            );
        }
    }
}

fn remove_worktree_entry(entry: &Path) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(entry)?;
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        std::fs::remove_dir_all(entry)
    } else {
        std::fs::remove_file(entry)
    }
}

/// Delete everything under a registered worktree except its `.git` link and
/// owner nonce, fanning the entries one level down across threads. Keeping
/// the nonce until Git confirms removal lets a restarted cleanup prove
/// ownership after an interrupted clear. Git then only has to unregister
/// and remove the near-empty directory. Symlinks are unlinked, never followed.
fn clear_worktree_contents(path: &Path) -> std::io::Result<()> {
    // Work units are the entries one level down (plus top-level files):
    // a single top-level directory can hold most of the checkout, so
    // fanning out only at the top level would leave one thread with
    // nearly all the deletion while the rest idle.
    let mut entries: Vec<PathBuf> = Vec::new();
    let mut parents: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_name() == ".git" {
            continue;
        }
        let entry_path = entry.path();
        let is_dir = std::fs::symlink_metadata(&entry_path)
            .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink());
        if !is_dir {
            entries.push(entry_path);
            continue;
        }
        match std::fs::read_dir(&entry_path) {
            Ok(children) => {
                let mut any = false;
                for child in children {
                    let child = child?;
                    if entry.file_name() == ".orbit" && child.file_name() == OWNER_NONCE_FILE {
                        any = true;
                        continue;
                    }
                    entries.push(child.path());
                    any = true;
                }
                if any {
                    parents.push(entry_path);
                } else {
                    entries.push(entry_path);
                }
            }
            Err(_) => entries.push(entry_path),
        }
    }
    let workers = std::thread::available_parallelism().map_or(1, |count| count.get().clamp(1, 8));
    if workers <= 1 || entries.len() <= 1 {
        for entry in &entries {
            remove_worktree_entry(entry)?;
        }
        for parent in &parents {
            let _ = std::fs::remove_dir(parent);
        }
        return Ok(());
    }
    let chunks: Vec<Vec<PathBuf>> = (0..workers)
        .map(|index| {
            entries
                .iter()
                .skip(index)
                .step_by(workers)
                .cloned()
                .collect()
        })
        .filter(|chunk: &Vec<PathBuf>| !chunk.is_empty())
        .collect();
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for chunk in &chunks {
            handles.push(scope.spawn(move || {
                let mut first_error: Option<std::io::Error> = None;
                for entry in chunk {
                    if let Err(error) = remove_worktree_entry(entry) {
                        first_error.get_or_insert(error);
                    }
                }
                first_error
            }));
        }
        let mut first_error: Option<std::io::Error> = None;
        for handle in handles {
            match handle.join() {
                Ok(Some(error)) => {
                    first_error.get_or_insert(error);
                }
                Ok(None) => {}
                Err(_) => {
                    first_error.get_or_insert_with(|| {
                        std::io::Error::other("worktree clear worker panicked")
                    });
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    })?;
    for parent in &parents {
        let _ = std::fs::remove_dir(parent);
    }
    Ok(())
}

fn git_failure_detail(output: &GitCommandOutput) -> String {
    git_stderr_detail(output.stderr.as_bytes(), output.code)
}

pub(super) fn git_stderr_detail(stderr: &[u8], code: Option<i32>) -> String {
    let detail = String::from_utf8_lossy(stderr);
    let detail = detail.trim();
    if !detail.is_empty() {
        return detail.to_string();
    }
    match code {
        Some(code) => format!("git exited {code} with no stderr"),
        None => "git was terminated by a signal".to_string(),
    }
}

pub(super) fn preserved(target: &str, reason: &str) -> OrbitError {
    OrbitError::Execution(format!(
        "preserved resident cycle worktree path {target}: {reason}"
    ))
}

pub(super) fn path_text(path: &Path) -> String {
    path.display().to_string()
}

fn utf8_path(path: &Path) -> Result<String, OrbitError> {
    path.to_str().map(str::to_string).ok_or_else(|| {
        preserved(
            &path_text(path),
            "its path is not Unicode, so git cannot be asked about this exact path",
        )
    })
}
