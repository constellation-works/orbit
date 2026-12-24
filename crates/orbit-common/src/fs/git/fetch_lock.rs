//! Common-directory fetch lock and ref-update CAS retry helpers.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::command::GIT_REMOTE_TIMEOUT;
use super::reference::git_common_dir;
use crate::fs::file_lock::DEFAULT_FILE_LOCK_TIMEOUT;
use crate::fs::io::{try_with_exclusive_file_lock, with_exclusive_file_lock};

/// Lock file inside the git common directory that serializes Orbit-owned
/// updates of remote-tracking refs.
///
/// ORB-11269/ORB-11256 locked only task-pilot (`orbit-task-pilot-fetch`).
/// Delivery `fetch_remote_base` was a second writer of the same
/// `refs/remotes/origin/*` refs, so a linked worktree fetch and
/// `prepare_task_pilot` could CAS-fail each other. One common-dir lock
/// covers every Orbit fetch; do not add a second pilot-only lock.
pub const GIT_FETCH_LOCK_NAME: &str = "orbit-git-fetch";

/// Bounded attempts for a single Orbit-owned fetch, including the first try.
pub const GIT_FETCH_CAS_ATTEMPTS: u32 = 3;

const GIT_FETCH_CAS_RETRY_DELAY: Duration = Duration::from_millis(20);

/// Longest any one holder keeps the [`with_git_fetch_lock`] lock. Waiters give
/// up after [`DEFAULT_FILE_LOCK_TIMEOUT`],
/// so a holder that outlasts them turns one stalled fetch into a lock timeout
/// for every other caller. A holder with several attempts (delivery
/// `fetch_remote_base`) spends this as one total across its attempts and
/// backoff; the limit leaves a margin below the waiters' wait for the
/// supervisor to kill the last child. We bound the holder rather than widen
/// the waiters' wait: a waiter blocked for minutes behind a stalled network
/// call is a worse failure than the holder giving up early and retrying later.
pub const GIT_FETCH_LOCK_HOLD_LIMIT: Duration = Duration::from_secs(25);

// Pin the holder/waiter relationship: a change to either side that breaks it
// fails the build instead of reappearing as lock timeouts under a stalled fetch.
const _: () = assert!(
    GIT_REMOTE_TIMEOUT.as_millis() <= GIT_FETCH_LOCK_HOLD_LIMIT.as_millis(),
    "a single-fetch holder must fit within the fetch-lock hold limit"
);

const _: () = assert!(
    GIT_FETCH_LOCK_HOLD_LIMIT.as_millis() < DEFAULT_FILE_LOCK_TIMEOUT.as_millis(),
    "the fetch-lock hold limit must stay below the wait of every fetch-lock waiter"
);

/// Derive the shared lock target for Orbit's remote-tracking ref updates.
pub fn git_fetch_lock_target(git_common_dir: &Path) -> PathBuf {
    git_common_dir.join(GIT_FETCH_LOCK_NAME)
}

/// Run `op` while holding the exclusive lock that serializes Orbit-owned
/// remote-tracking-ref updates across linked checkouts.
pub fn with_git_fetch_lock<T, E, F>(
    env: &crate::EnvSnapshot,
    workspace: &Path,
    op: F,
) -> Result<T, E>
where
    F: FnOnce() -> Result<T, E>,
    E: From<io::Error>,
{
    let common =
        git_common_dir(env, workspace).map_err(|error| io::Error::other(error.to_string()))?;
    with_exclusive_file_lock(&git_fetch_lock_target(&common), "git fetch", op)
}

/// [`with_git_fetch_lock`] only when the lock is free now: `Ok(None)` when
/// another Orbit fetch holds it. For an optional remote-tracking-ref update
/// that a concurrent writer makes redundant, so it never waits on that writer.
pub fn try_with_git_fetch_lock<T, E, F>(
    env: &crate::EnvSnapshot,
    workspace: &Path,
    op: F,
) -> Result<Option<T>, E>
where
    F: FnOnce() -> Result<T, E>,
    E: From<io::Error>,
{
    let common =
        git_common_dir(env, workspace).map_err(|error| io::Error::other(error.to_string()))?;
    try_with_exclusive_file_lock(&git_fetch_lock_target(&common), "git fetch", op)
}

/// True when git refused a ref update because another process raced the same
/// remote-tracking ref. Auth and network failures stay false so callers do
/// not retry them.
pub fn is_git_ref_update_contention(stderr: &str) -> bool {
    let text = stderr.to_ascii_lowercase();
    if looks_like_remote_auth_or_network_failure(&text) {
        return false;
    }
    text.contains("cannot lock ref") || text.contains("unable to update local ref")
}

/// Retry only a local ref update race while the zero-based attempt still leaves budget.
pub fn should_retry_git_ref_cas(attempt: u32, stderr: &str) -> bool {
    attempt + 1 < GIT_FETCH_CAS_ATTEMPTS && is_git_ref_update_contention(stderr)
}

/// The pause between attempts to fetch after a ref update race.
pub fn git_fetch_cas_retry_delay() -> Duration {
    GIT_FETCH_CAS_RETRY_DELAY
}

fn looks_like_remote_auth_or_network_failure(stderr_lower: &str) -> bool {
    stderr_lower.contains("authentication failed")
        || stderr_lower.contains("could not resolve host")
        || stderr_lower.contains("unable to access")
        || stderr_lower.contains("terminal prompts disabled")
        || stderr_lower.contains("could not read username")
        || stderr_lower.contains("permission denied (publickey)")
        || stderr_lower.contains("the requested url returned error: 401")
        || stderr_lower.contains("the requested url returned error: 403")
}
