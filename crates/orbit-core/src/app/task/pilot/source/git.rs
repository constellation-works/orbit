//! Git inspection and fetch helpers for the pilot source snapshot.

use orbit_common::OrbitError;
use orbit_common::fs::git::{
    GIT_FETCH_CAS_ATTEMPTS, GitAncestry, git_ancestry, git_common_dir, git_fetch_cas_retry_delay,
    run_git, run_git_within, should_retry_git_ref_cas, try_with_git_fetch_lock,
};
use orbit_engine::DispatchError;
use orbit_types::plugin::is_full_commit_id;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Namespace of the per-call refs [`fetch_origin_branch`] fetches into.
const PRIVATE_SOURCE_REF_PREFIX: &str = "refs/orbit/pilot-source/";

/// Empty subdirectory that keeps [`PRIVATE_SOURCE_REF_PREFIX`]'s directory
/// from being removed.
///
/// Git's files backend removes an empty loose-ref directory when deleting its
/// last ref, while leaving a directory that contains a subdirectory alone.
/// Unlike a dotfile (which `for-each-ref` ignores but `git fsck` and
/// `git refs verify` reject with `badRefName`/`badRefContent`), an empty
/// subdirectory passes both ref-database integrity checks and cannot collide
/// with a refname.
const PRIVATE_SOURCE_NAMESPACE_KEEP: &str = ".orbit-keep";

/// Exact note written by older Orbit versions that pinned the namespace with a
/// `.orbit-keep` regular file. Kept only to recognize and replace that legacy
/// file without removing unrelated files.
// compat-until: 2027-01-19 (9bfd2f3469, ORB-39682)
const LEGACY_PRIVATE_SOURCE_NAMESPACE_KEEP_NOTE: &str = "\
Orbit keeps this directory so deleting a pilot source ref cannot remove it
while another fetch is creating one.
";

/// Local-error wrapper so [`try_with_git_fetch_lock`] (which requires
/// `E: From<io::Error>`) can carry lock-acquisition failures or a Git failure
/// out of the locked closure.
#[derive(Debug)]
pub(super) enum FetchLockError {
    Io(io::Error),
    Git(String),
}

impl From<io::Error> for FetchLockError {
    fn from(error: io::Error) -> Self {
        FetchLockError::Io(error)
    }
}

impl std::fmt::Display for FetchLockError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchLockError::Io(error) => write!(formatter, "git fetch lock: {error}"),
            FetchLockError::Git(message) => formatter.write_str(message),
        }
    }
}

/// The tree id of the commit `revision` in `workspace`: `Ok(Err(stderr))`
/// when Git has no readable tree for it.
pub(crate) fn tree_of(
    workspace: &Path,
    revision: &str,
) -> Result<Result<String, String>, OrbitError> {
    let spec = format!("{revision}^{{tree}}");
    let output = run_git(
        &orbit_common::EnvSnapshot::capture(),
        workspace,
        &["rev-parse", "--verify", &spec],
    )?;
    let tree = output.stdout.trim();
    if !output.success || !is_commit_id(tree) {
        return Ok(Err(output.stderr.trim().to_string()));
    }
    Ok(Ok(tree.to_string()))
}

pub(super) fn is_git_work_tree(action: &str, workspace: &Path) -> Result<bool, DispatchError> {
    let output = git(action, workspace, &["rev-parse", "--is-inside-work-tree"])?;
    Ok(output.success && output.stdout.trim() == "true")
}

pub(super) fn has_origin_remote(action: &str, workspace: &Path) -> Result<bool, DispatchError> {
    let remotes = git(action, workspace, &["remote"])?;
    if !remotes.success {
        return Ok(false);
    }
    Ok(remotes
        .stdout
        .lines()
        .map(str::trim)
        .any(|name| name == "origin"))
}

/// Fetch `origin/<branch>` and return the commit origin had. Attempts before a
/// timeout are bounded by `deadline`; the single timeout retry, and every
/// attempt after it, are bounded by `retry_deadline`.
///
/// The fetch writes only objects and a ref private to each attempt
/// (`refs/orbit/pilot-source/…`): no remote-tracking ref, tag or `FETCH_HEAD`.
/// That ref is not shared, so the fetch takes no lock and a slow remote never
/// holds up another workspace fetch; a stalled remote is still killed at the
/// deadline.
///
/// The namespace directory is shared. Git's files backend removes it when the
/// last loose ref inside it is deleted, and a concurrent fetch then fails with
/// `unable to create directory` while locking its own ref. An empty subdirectory
/// (`.orbit-keep/`) pins the directory before the fetch and again before a
/// contention retry, so deleting a private ref cannot remove it and `git fsck`
/// and `git refs verify` stay clean.
///
/// Two kinds of retry keep separate budgets:
/// - A timed-out fetch is retried once. A timeout is not charged to the
///   contention budget below.
/// - A non-zero Git exit is retried only for local ref-update contention
///   (`cannot lock ref` or `unable to update local ref`, not an auth or
///   network failure), with a short pause between attempts.
///   `GIT_FETCH_CAS_ATTEMPTS` caps contention attempts at three, counting the
///   first, so there are at most two contention retries. The timeout retry and
///   those two retries allow four fetches in total, counting the timed-out one.
///
/// A second timeout, a non-contention failure or an exhausted contention budget
/// returns at once.
///
/// Removing the private ref is best effort. It runs after every zero Git exit,
/// even when resolving the commit then fails: that failure is still returned,
/// and the removal runs without a compare value. A failed removal is logged,
/// not returned, and a leftover only keeps its commit reachable. A failed or
/// timed-out fetch subprocess skips removal.
pub(in crate::app::task::pilot) fn fetch_origin_branch(
    action: &str,
    workspace: &Path,
    branch: &str,
    deadline: Duration,
    retry_deadline: Duration,
) -> Result<String, DispatchError> {
    let mut timeout_retried = false;
    let mut cas_attempts = 0;
    ensure_private_source_namespace(workspace);
    loop {
        let attempt_deadline = if timeout_retried {
            retry_deadline
        } else {
            deadline
        };
        let private_ref = private_source_ref();
        let spec = format!("+refs/heads/{branch}:{private_ref}");
        match run_git_within(
            &orbit_common::EnvSnapshot::capture(),
            workspace,
            &[
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                // Without it Git also updates `refs/remotes/origin/<branch>`
                // from the configured refspec, outside the shared lock.
                "--refmap=",
                "origin",
                &spec,
            ],
            attempt_deadline,
        ) {
            Ok(output) => {
                if output.success {
                    let revision = rev_parse_commit(action, workspace, &private_ref);
                    delete_private_source_ref(workspace, &private_ref, revision.as_deref().ok());
                    return revision;
                }
                let last_stderr = output.stderr.trim();
                if should_retry_git_ref_cas(cas_attempts, last_stderr) {
                    tracing::warn!(
                        attempt = cas_attempts,
                        branch,
                        "retrying origin fetch after git ref update contention"
                    );
                    cas_attempts += 1;
                    // The failed attempt may have lost the race before the pin
                    // existed. Put it back before spending another fetch.
                    ensure_private_source_namespace(workspace);
                    std::thread::sleep(git_fetch_cas_retry_delay());
                    continue;
                }
                return Err(DispatchError::action_failed(
                    action,
                    format!(
                        "remote failure: could not fetch origin/{branch} in '{}': {last_stderr}",
                        workspace.display(),
                    ),
                ));
            }
            Err(OrbitError::ProcessTimeout { .. }) if !timeout_retried => {
                timeout_retried = true;
                tracing::warn!(
                    branch,
                    deadline_ms = deadline.as_millis() as u64,
                    "retrying origin fetch once after timeout"
                );
            }
            Err(error) => {
                let failure = match error {
                    OrbitError::ProcessTimeout { .. } => "remote failure: timed out fetching",
                    _ => "failed to fetch",
                };
                return Err(DispatchError::action_failed(
                    action,
                    format!(
                        "{failure} origin/{branch} in '{}': {error}",
                        workspace.display()
                    ),
                ));
            }
        }
    }
}

/// A ref name no other fetch, in this process or another, uses at once.
fn private_source_ref() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!(
        "{PRIVATE_SOURCE_REF_PREFIX}{}-{nanos}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}

/// Keep `refs/orbit/pilot-source/` from disappearing when its last loose ref is
/// deleted. Best effort: a failure is logged and the fetch still runs, with the
/// existing contention retries as the backstop.
fn ensure_private_source_namespace(workspace: &Path) {
    let Ok(common) = git_common_dir(&orbit_common::EnvSnapshot::capture(), workspace) else {
        tracing::debug!(
            workspace = %workspace.display(),
            "could not resolve the git directory for the pilot source namespace"
        );
        return;
    };
    let namespace = common.join("refs").join("orbit").join("pilot-source");
    let keep = namespace.join(PRIVATE_SOURCE_NAMESPACE_KEEP);
    for attempt in 0..GIT_FETCH_CAS_ATTEMPTS {
        if pin_private_source_namespace(&common, &namespace, &keep) {
            return;
        }
        if attempt + 1 < GIT_FETCH_CAS_ATTEMPTS {
            std::thread::sleep(git_fetch_cas_retry_delay());
        }
    }
    tracing::warn!(
        path = %namespace.display(),
        "could not pin the pilot source namespace; a concurrent delete can remove it"
    );
}

/// `true` when the namespace needs no pin or the empty keep subdirectory is in
/// place.
///
/// A missing `refs/` directory means this checkout is not using the files
/// backend's loose refs, so there is no empty directory for Git to remove.
/// Each component is created only as a real directory: a symlink is left
/// untouched rather than followed out of the git directory. A regular file left
/// at `.orbit-keep` by older Orbit versions is replaced only when its content
/// matches [`LEGACY_PRIVATE_SOURCE_NAMESPACE_KEEP_NOTE`].
fn pin_private_source_namespace(common: &Path, namespace: &Path, keep: &Path) -> bool {
    if is_real_directory(keep) {
        return true;
    }
    let refs_dir = common.join("refs");
    if !is_real_directory(&refs_dir) {
        return true;
    }
    if !ensure_real_directory(&refs_dir.join("orbit")) {
        return false;
    }
    if !ensure_real_directory(namespace) {
        return false;
    }
    if !remove_legacy_keep_file(keep) {
        return false;
    }
    ensure_real_directory(keep)
}

fn is_real_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

#[allow(
    clippy::disallowed_methods,
    reason = "repository ref directories keep Git's umask, not Orbit's private mode"
)]
fn ensure_real_directory(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => true,
        Ok(_) => false,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(path).is_ok() || is_real_directory(path)
        }
        Err(_) => false,
    }
}

/// Remove a legacy `.orbit-keep` regular file left by older Orbit versions so
/// it can be replaced with the empty keep subdirectory. Symlinks and
/// non-matching files are left untouched and return `false`.
fn remove_legacy_keep_file(keep: &Path) -> bool {
    let meta = match fs::symlink_metadata(keep) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return true,
        Err(_) => return false,
    };
    if meta.is_dir() {
        return true;
    }
    if !meta.is_file() || meta.len() != LEGACY_PRIVATE_SOURCE_NAMESPACE_KEEP_NOTE.len() as u64 {
        return false;
    }
    if !is_legacy_keep_file(keep) {
        return false;
    }
    match fs::remove_file(keep) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

fn is_legacy_keep_file(keep: &Path) -> bool {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    orbit_common::fs::io::apply_no_follow_flags(&mut options);
    let Ok(file) = options.open(keep) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    let expected = LEGACY_PRIVATE_SOURCE_NAMESPACE_KEEP_NOTE.as_bytes();
    if !meta.is_file() || meta.len() != expected.len() as u64 {
        return false;
    }
    let mut contents = Vec::with_capacity(expected.len() + 1);
    if file
        .take((expected.len() + 1) as u64)
        .read_to_end(&mut contents)
        .is_err()
    {
        return false;
    }
    contents == expected
}

/// Best-effort removal of a [`private_source_ref`]. A leftover only keeps its
/// commit reachable; it never feeds a later pin, which always fetches anew.
fn delete_private_source_ref(workspace: &Path, private_ref: &str, revision: Option<&str>) {
    let mut args = vec!["update-ref", "-d", private_ref];
    args.extend(revision);
    match run_git(&orbit_common::EnvSnapshot::capture(), workspace, &args) {
        Ok(output) if output.success => {}
        Ok(output) => tracing::warn!(
            private_ref,
            stderr = output.stderr.trim(),
            "could not delete the pilot's private source ref"
        ),
        Err(error) => tracing::warn!(
            private_ref,
            %error,
            "could not delete the pilot's private source ref"
        ),
    }
}

/// Advance `refs/remotes/origin/<branch>` to the freshly fetched `revision`
/// when the shared fetch lock is free now, as fetching under the lock used
/// to. A held lock means another Orbit fetch is updating remote-tracking refs
/// at this moment, so the update is skipped rather than waited for: the pin
/// never reads the shared ref. Under the lock the ref only moves forward, by
/// compare-and-swap, so a newer value another writer published since this
/// fetch is never rolled back. A failure is logged, never the pin's failure.
pub(super) fn publish_remote_tracking_ref(workspace: &Path, branch: &str, revision: &str) {
    let tracking_ref = format!("refs/remotes/origin/{branch}");
    let published =
        try_with_git_fetch_lock(&orbit_common::EnvSnapshot::capture(), workspace, || {
            let current = run_git(
                &orbit_common::EnvSnapshot::capture(),
                workspace,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{tracking_ref}^{{commit}}"),
                ],
            )
            .map_err(|error| FetchLockError::Git(error.to_string()))?;
            let current = current.success.then(|| current.stdout.trim().to_string());
            let expected = match current.as_deref() {
                Some(current) if current == revision => return Ok(()),
                Some(current) => {
                    let ancestor = git_ancestry(
                        &orbit_common::EnvSnapshot::capture(),
                        workspace,
                        current,
                        revision,
                    )
                    .map_err(|error| FetchLockError::Git(error.to_string()))?;
                    if ancestor != GitAncestry::Ancestor {
                        return Ok(());
                    }
                    current.to_string()
                }
                // An empty old value makes the update create-only.
                None => String::new(),
            };
            let output = run_git(
                &orbit_common::EnvSnapshot::capture(),
                workspace,
                &[
                    "update-ref",
                    "-m",
                    "orbit: task-pilot source fetch",
                    &tracking_ref,
                    revision,
                    &expected,
                ],
            )
            .map_err(|error| FetchLockError::Git(error.to_string()))?;
            if output.success {
                Ok(())
            } else {
                Err(FetchLockError::Git(output.stderr.trim().to_string()))
            }
        });
    match published {
        Ok(Some(())) => {}
        Ok(None) => tracing::debug!(
            branch,
            "git fetch lock held by another fetch; left origin/{branch} to it"
        ),
        Err(error) => tracing::warn!(
            branch,
            %error,
            "could not advance origin/{branch} to the pilot's fetched source"
        ),
    }
}

pub(super) fn rev_parse_commit(
    action: &str,
    workspace: &Path,
    rev: &str,
) -> Result<String, DispatchError> {
    let spec = format!("{rev}^{{commit}}");
    let output = git(action, workspace, &["rev-parse", "--verify", &spec])?;
    if !output.success {
        return Err(DispatchError::action_failed(
            action,
            format!(
                "unable to resolve source revision `{rev}`: {}",
                output.stderr.trim()
            ),
        ));
    }
    let sha = output.stdout.trim();
    if !is_commit_id(sha) {
        return Err(DispatchError::action_failed(
            action,
            format!("resolved `{rev}` to a non-commit id {sha:?}"),
        ));
    }
    Ok(sha.to_string())
}

pub(super) fn git_tree_path(anchor: &Path) -> Option<String> {
    if anchor.is_absolute() {
        return None;
    }
    let mut parts = Vec::new();
    for component in anchor.components() {
        match component {
            std::path::Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// Whether `value` is a full SHA-1 or SHA-256 commit id, in either hex case.
pub(crate) fn is_commit_id(value: &str) -> bool {
    is_full_commit_id(value)
}

pub(super) fn git(
    action: &str,
    workspace: &Path,
    args: &[&str],
) -> Result<orbit_common::fs::git::GitCommandOutput, DispatchError> {
    run_git(&orbit_common::EnvSnapshot::capture(), workspace, args).map_err(|error| {
        DispatchError::action_failed(
            action,
            format!(
                "git {} failed in '{}': {error}",
                args.join(" "),
                workspace.display()
            ),
        )
    })
}
