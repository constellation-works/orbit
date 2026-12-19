//! Invocation-owned source checkouts for read-only inspection [ORB-11256].
//!
//! Slots are private scratch space in the source repository's Orbit state
//! directory, beside the managed worktrees. A slot holds ordinary tracked
//! content, which legitimately includes symlinks, so it stays outside the Git
//! metadata tree — host protection refuses every symlink and hard link there
//! [ORB-11756].
//!
//! A kernel lease lasts through provider exit and RAII cleanup. After a crash
//! the next holder removes the abandoned checkout before reuse. The fixed slot
//! count bounds leftovers even when no retry follows a crash. These are
//! standalone repositories: no shared index, alternates, registered worktree,
//! branch, or global worktree-prune operation is involved.
//!
//! A bad pin, profile, slot owner, missing commit, incomplete ancestry, or a
//! checkout that changed during the read-only run is a permanent CLI failure:
//! repeating the provider call fails the same way. A leased-out pool and git
//! or filesystem IO stay retryable.

use orbit_common::fs::git::{
    GIT_BULK_COPY_TIMEOUT, GIT_CHECKOUT_TIMEOUT, GIT_LOCAL_TIMEOUT, GitCommandOutput,
};
use orbit_common::fs::io::atomic_write_text;
use serde_json::Value;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
#[cfg(feature = "test-support")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::activity_job::dispatcher::DispatchError;
use crate::context::VcsEnvironment;

const SLOT_COUNT: usize = 16;

const POOL_DIR: &str = "source-inspections-v1";

const OWNER: &str = "orbit-source-inspection-v1\n";

#[cfg(feature = "test-support")]
static TEST_FETCH_DEADLINE_MS: AtomicU64 = AtomicU64::new(0);

pub(in crate::activity_job::cli_runner) struct SourceInspection {
    root: PathBuf,
    revision: String,
    // Drop removes the checkout before the file is closed and releases its lock.
    _lease: File,
}

impl SourceInspection {
    pub(in crate::activity_job::cli_runner) fn from_input(
        process_env: &dyn VcsEnvironment,
        input: &Value,
        source: Option<&Path>,
        fs_profile: Option<&str>,
    ) -> Result<Option<Self>, DispatchError> {
        let Some(value) = input.get("inspection_revision") else {
            return Ok(None);
        };
        if value.is_null() || value.as_str() == Some("") {
            if let Some(source) = source {
                let output = process_env
                    .native_git_within(
                        source,
                        &["rev-parse", "--is-inside-work-tree"],
                        GIT_LOCAL_TIMEOUT,
                    )
                    .map_err(|error| retryable(error.to_string()))?;
                if output.success && output.stdout.trim() == "true" {
                    return Err(permanent(
                        "a Git workspace requires a pinned inspection_revision",
                    ));
                }
            }
            return Ok(None);
        }
        let revision = value
            .as_str()
            .ok_or_else(|| permanent("inspection_revision must be a commit id"))?;
        if !matches!(revision.len(), 40 | 64) || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(permanent("inspection_revision must be a full commit id"));
        }
        if let Some(source_revision) = input.get("source_revision").and_then(Value::as_str)
            && source_revision != revision
        {
            return Err(permanent(
                "inspection_revision differs from the prepared source_revision",
            ));
        }
        if fs_profile != Some("reviewer") {
            return Err(permanent(
                "source inspection requires the reviewer filesystem profile",
            ));
        }
        let source = source.ok_or_else(|| permanent("source inspection requires a workspace"))?;
        Self::create(process_env, source, revision, bulk_copy_deadline()).map(Some)
    }

    /// Lease a slot and materialize `revision` in it. `copy_deadline` bounds
    /// the full-ancestry fetch; a copy that overruns it holds the dispatch as a
    /// fetch-timeout hold and drops the half-built checkout, leaving the slot
    /// free for the next lease.
    pub(in crate::activity_job::cli_runner) fn create(
        process_env: &dyn VcsEnvironment,
        source: &Path,
        revision: &str,
        copy_deadline: Duration,
    ) -> Result<Self, DispatchError> {
        require_commit(process_env, source, revision)?;
        let common = git(
            process_env,
            source,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        let common = common.trim();
        let format = git(process_env, source, &["rev-parse", "--show-object-format"])?;
        let pool = prepare_pool(Path::new(common))?;
        for index in 0..SLOT_COUNT {
            let slot = pool.join(index.to_string());
            directory(&slot).map_err(io_failure)?;
            let lock_path = slot.join("lease");
            reject_symlink(&lock_path).map_err(io_failure)?;
            let lease = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&lock_path)
                .map_err(io_failure)?;
            match lease.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => continue,
                Err(TryLockError::Error(error)) => return Err(io_failure(error)),
            }
            let root = slot.join("checkout");
            let marker = slot.join("owner");
            reject_symlink(&marker).map_err(io_failure)?;
            if marker.exists() {
                if fs::read_to_string(&marker).map_err(io_failure)? != OWNER {
                    return Err(permanent("inspection slot has an unrecognized owner"));
                }
                remove_checkout(&root).map_err(io_failure)?;
            } else {
                if root.symlink_metadata().is_ok() {
                    return Err(permanent(
                        "refusing to remove an unowned inspection checkout",
                    ));
                }
                // Atomic: a crash mid-write must not leave an empty marker that
                // every later lease would reject as an unrecognized owner.
                atomic_write_text(&marker, OWNER).map_err(io_failure)?;
            }
            let inspection = Self {
                root,
                revision: revision.to_string(),
                _lease: lease,
            };
            directory(&inspection.root).map_err(io_failure)?;
            git(
                process_env,
                &inspection.root,
                &[
                    "init",
                    "--quiet",
                    "--template=",
                    &format!("--object-format={}", format.trim()),
                ],
            )?;
            // The invocation's scratch directory (`.orbit/tmp`, which holds
            // host-owned files such as a provider's prompt file) sits inside
            // this checkout. Exclude it from the snapshot `verify` compares,
            // so no host write there can read as a provider change, whatever
            // order the host releases its files in.
            exclude_scratch(&inspection.root).map_err(io_failure)?;
            // Fetch this revision with its full ancestry into a private object
            // set: the task-pilot contract inspects history from this checkout
            // (merge-base, log, show at an older commit), so the slot needs
            // more than the pinned commit itself. A zero exit is not proof
            // that ancestry arrived. Git can reject a shallow root, exit 0,
            // and still leave a tip whose parents cannot be read; the check
            // after detach refuses that checkout before the provider starts.
            // The fetch still copies objects into this repository's own store
            // rather than linking alternates, so sandboxed Git stays
            // independent from the primary object database. The copy is bulk
            // work, so it runs under its own deadline rather than the local one.
            fetch_within(
                process_env,
                &inspection.root,
                copy_deadline,
                &[
                    "-c",
                    "protocol.file.allow=always",
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    common,
                    revision,
                ],
            )?;
            git_within(
                process_env,
                &inspection.root,
                GIT_CHECKOUT_TIMEOUT,
                &["checkout", "--quiet", "--detach", revision],
            )?;
            // Refuse before the slot is handed to the provider. `verify` only
            // checks the pin and a clean tree, both of which succeed when the
            // fetch accepted a shallow root and left its parent unreadable.
            ensure_readable_ancestry(process_env, &inspection.root, revision)?;
            inspection.verify(process_env)?;
            return Ok(inspection);
        }
        Err(retryable(
            "all source inspection slots are leased; retry after a pilot finishes",
        ))
    }

    pub(in crate::activity_job::cli_runner) fn root(&self) -> &Path {
        &self.root
    }

    pub(in crate::activity_job::cli_runner) fn bind_input(&self, input: &Value) -> Value {
        let mut bound = input.clone();
        bound["workspace_path"] = self.root.display().to_string().into();
        bound["repo_root"] = self.root.display().to_string().into();
        bound["source_revision"] = self.revision.clone().into();
        bound
    }

    pub(in crate::activity_job::cli_runner) fn verify(
        &self,
        process_env: &dyn VcsEnvironment,
    ) -> Result<(), DispatchError> {
        if git(process_env, &self.root, &["rev-parse", "HEAD"])?.trim() != self.revision
            || !git(
                process_env,
                &self.root,
                &["status", "--porcelain=v1", "--untracked-files=all"],
            )?
            .trim()
            .is_empty()
        {
            return Err(permanent(
                "source inspection checkout changed during read-only execution",
            ));
        }
        Ok(())
    }
}

impl Drop for SourceInspection {
    fn drop(&mut self) {
        if let Err(error) = remove_checkout(&self.root) {
            tracing::warn!(path = %self.root.display(), %error, "inspection cleanup deferred to next lease holder");
        }
    }
}

#[cfg(feature = "test-support")]
struct FetchDeadlineGuard(u64);

#[cfg(feature = "test-support")]
impl Drop for FetchDeadlineGuard {
    fn drop(&mut self) {
        TEST_FETCH_DEADLINE_MS.store(self.0, Ordering::SeqCst);
    }
}

/// Overrides the source-inspection bulk-copy fetch deadline within the current process.
#[cfg(feature = "test-support")]
pub fn with_source_inspection_fetch_deadline<T>(
    deadline: Duration,
    operation: impl FnOnce() -> T,
) -> T {
    let ms = u64::try_from(deadline.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    let previous = TEST_FETCH_DEADLINE_MS.swap(ms, Ordering::SeqCst);
    let _guard = FetchDeadlineGuard(previous);
    operation()
}

/// Whether `checkout` is a slot checkout materialized for the repository whose
/// common Git directory is `common`.
///
/// A slot is a standalone repository, so it never shares `common` the way a
/// linked worktree does. Registered tools a provider invokes from the slot
/// recognize it here instead, so they run in the pinned checkout rather than
/// in the primary [ORB-13800]. Recognition requires the slot path, its owner
/// marker, a private `.git` directory and a detached HEAD whose commit exists
/// in `common`; a repository planted anywhere else, or a foreign one in a
/// slot, does not qualify.
pub fn is_source_inspection_checkout(
    process_env: &dyn VcsEnvironment,
    common: &Path,
    checkout: &Path,
) -> bool {
    let Some(pool) = common
        .parent()
        .map(|repo_root| repo_root.join(".orbit/state").join(POOL_DIR))
        .and_then(|pool| pool.canonicalize().ok())
    else {
        return false;
    };
    let Ok(checkout) = checkout.canonicalize() else {
        return false;
    };
    if checkout.file_name() != Some("checkout".as_ref()) {
        return false;
    }
    let Some(slot) = checkout
        .parent()
        .filter(|slot| slot.parent() == Some(pool.as_path()))
    else {
        return false;
    };
    let in_pool = slot
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.parse::<usize>().ok())
        .is_some_and(|index| index < SLOT_COUNT);
    let git_dir = checkout.join(".git");
    let owned = in_pool
        && fs::symlink_metadata(&git_dir).is_ok_and(|metadata| metadata.is_dir())
        && fs::symlink_metadata(slot.join("owner")).is_ok_and(|metadata| metadata.is_file())
        && fs::read_to_string(slot.join("owner")).is_ok_and(|owner| owner == OWNER);
    if !owned {
        return false;
    }
    // A slot is always checked out detached, so HEAD is the bare commit id.
    let Ok(head) = fs::read_to_string(git_dir.join("HEAD")) else {
        return false;
    };
    let head = head.trim();
    if !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let git_dir_arg = format!("--git-dir={}", common.display());
    git(
        process_env,
        common,
        &[
            &git_dir_arg,
            "cat-file",
            "-e",
            &format!("{head}^{{commit}}"),
        ],
    )
    .is_ok()
}

fn bulk_copy_deadline() -> Duration {
    #[cfg(feature = "test-support")]
    {
        let override_ms = TEST_FETCH_DEADLINE_MS.load(Ordering::SeqCst);
        if override_ms > 0 {
            return Duration::from_millis(override_ms);
        }
    }
    GIT_BULK_COPY_TIMEOUT
}

/// Create or adopt this repository's inspection pool and return its path.
///
/// The pool is derived from the common Git directory so that every linked
/// worktree of a repository leases from one bounded set of slots, but it is
/// placed next to it rather than inside it: a slot is Orbit scratch holding a
/// working tree, not authoritative Git metadata. The policy's `.orbit/**`
/// write deny already covers the pool for any concurrent activity that can
/// write the repository root.
fn prepare_pool(common: &Path) -> Result<PathBuf, DispatchError> {
    let repo_root = common.parent().ok_or_else(|| {
        permanent("source repository has no directory containing its Git metadata")
    })?;
    let mut pool = repo_root.to_path_buf();
    for component in [".orbit", "state", POOL_DIR] {
        pool.push(component);
        directory(&pool).map_err(io_failure)?;
    }
    Ok(pool)
}

fn remove_checkout(root: &Path) -> io::Result<()> {
    reject_symlink(root)?;
    if !root.exists() {
        return Ok(());
    }
    // A gitfile belongs to a registered worktree, which this module never owns.
    let git_dir = root.join(".git");
    reject_symlink(&git_dir)?;
    if git_dir.is_file() {
        return Err(io::Error::other(
            "refusing to remove a registered worktree from an inspection slot",
        ));
    }
    fs::remove_dir_all(root)
}

/// Write the checkout's private exclude file (`--template=` leaves none) so
/// Git status never lists the invocation scratch directory. Tracked content
/// there is still compared.
fn exclude_scratch(root: &Path) -> io::Result<()> {
    let info = root.join(".git").join("info");
    directory(&info)?;
    let exclude = info.join("exclude");
    reject_symlink(&exclude)?;
    let scratch = orbit_common::fs::path::orbit_scratch_dir(Path::new(""));
    atomic_write_text(&exclude, &format!("/{}/\n", scratch.display()))
}

fn directory(path: &Path) -> io::Result<()> {
    reject_symlink(path)?;
    match orbit_common::fs::io::create_private_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        Err(error) => Err(error),
    }
}

fn reject_symlink(path: &Path) -> io::Result<()> {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(io::Error::other(
            "inspection resource must not be a symlink",
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn git(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    args: &[&str],
) -> Result<String, DispatchError> {
    git_within(process_env, root, GIT_LOCAL_TIMEOUT, args)
}

/// [`git`] under an explicit `deadline`, for a command that copies or
/// materializes a whole checkout.
fn git_within(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    deadline: Duration,
    args: &[&str],
) -> Result<String, DispatchError> {
    let output = git_output(process_env, root, deadline, args)?;
    check_git_output(output, args)
}

/// Run the bounded full-ancestry fetch under `deadline`. A process timeout is
/// classified as a typed hold so pilot admission retries later without losing
/// the slot or spending step retries; other failures stay retryable.
fn fetch_within(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    deadline: Duration,
    args: &[&str],
) -> Result<String, DispatchError> {
    let output =
        raw_git_output(process_env, root, deadline, args).map_err(|error| match error {
            orbit_common::OrbitError::ProcessTimeout { .. } => {
                DispatchError::SourceInspectionFetchTimeout(format!("source inspection: {error}"))
            }
            other => retryable(other),
        })?;
    check_git_output(output, args)
}

fn check_git_output(output: GitCommandOutput, args: &[&str]) -> Result<String, DispatchError> {
    if !output.success {
        return Err(retryable(format!(
            "git {}: {}",
            args.join(" "),
            output.stderr.trim()
        )));
    }
    Ok(output.stdout)
}

/// Confirm `revision`'s commit history can be walked.
///
/// The fetch above exits 0 when Git rejects a shallow root, and the tip can
/// still be detached with a clean status. History commands (`log`, `show`,
/// `merge-base`) then fail because a parent object is absent and the checkout
/// is not marked shallow. A shallow checkout is the same gap: traversal stops
/// at the boundary instead of reaching the root. Either case is permanent. The
/// source does not contain the objects, so repeating the provider call fails
/// the same way. Other Git failures stay retryable.
fn ensure_readable_ancestry(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    revision: &str,
) -> Result<(), DispatchError> {
    let shallow = git(process_env, root, &["rev-parse", "--is-shallow-repository"])?;
    if shallow.trim() == "true" {
        return Err(permanent(format!(
            "pinned revision {revision} is missing history (the inspection checkout is shallow, so traversal stops before the root). Retry from a complete source that contains the full history of {revision}"
        )));
    }
    // `log` is the admitted walk. `rev-list --quiet` would say the same thing
    // and print nothing, but that subcommand is not admitted. An empty format
    // still reads every parent, which is what fails when a shallow root was
    // rejected, and it writes only a newline per commit.
    let output = git_output(
        process_env,
        root,
        GIT_LOCAL_TIMEOUT,
        &["log", "-s", "--pretty=format:", revision],
    )?;
    if output.success {
        return Ok(());
    }
    if incomplete_history(&output) {
        return Err(permanent(ancestry_refusal(revision, &output.stderr)));
    }
    Err(retryable(format!(
        "git log -s --pretty=format: {revision}: {}",
        output.stderr.trim()
    )))
}

/// `log` exits non-zero with one of these lines when a parent object is
/// absent. Repository-level, permission, IO and lock failures use other wording
/// and stay retryable, and so does a Git that a signal ended (`code` is `None`)
/// before it could answer.
fn incomplete_history(output: &GitCommandOutput) -> bool {
    if output.success || output.code.is_none() {
        return false;
    }
    let stderr = output.stderr.to_ascii_lowercase();
    if is_repository_or_io_failure(&stderr) {
        return false;
    }
    stderr.contains("could not read")
        || stderr.contains("failed to traverse parents")
        || stderr.contains("bad object")
}

/// Whether lowercased `stderr` reports a repository, permission, IO, access or
/// lock failure. Git prints one of these instead of answering a question about
/// an object, so it never proves an object is absent.
fn is_repository_or_io_failure(stderr: &str) -> bool {
    stderr.contains("not a git repository")
        || stderr.contains("permission denied")
        || stderr.contains("resource temporarily unavailable")
        || stderr.contains("input/output error")
        || stderr.contains("unable to access")
        || stderr.contains(".lock")
}

fn ancestry_refusal(revision: &str, stderr: &str) -> String {
    let detail = if let Some(missing) = missing_history_id(stderr) {
        format!("{missing} could not be read while traversing its parents")
    } else {
        bounded_git_detail(stderr)
    };
    format!(
        "pinned revision {revision} is missing history ({detail}). Retry from a complete source that contains the full history of {revision}"
    )
}

/// The object Git named in `Could not read <id>` or `bad object <id>`.
fn missing_history_id(stderr: &str) -> Option<&str> {
    for line in stderr.lines() {
        let Some(rest) = history_id_rest(line) else {
            continue;
        };
        let Some(token) = rest.split_whitespace().next() else {
            continue;
        };
        let id = token.trim_end_matches(|c: char| !c.is_ascii_hexdigit());
        if matches!(id.len(), 40 | 64) && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Some(id);
        }
    }
    None
}

fn history_id_rest(line: &str) -> Option<&str> {
    let lower = line.to_ascii_lowercase();
    if let Some(index) = lower.find("could not read ") {
        return Some(&line[index + "could not read ".len()..]);
    }
    lower
        .find("bad object ")
        .map(|index| &line[index + "bad object ".len()..])
}

fn bounded_git_detail(stderr: &str) -> String {
    let trimmed = stderr.trim().replace('\n', "; ");
    let trimmed = trimmed.trim();
    if trimmed.is_empty() {
        return "its parents could not be read".to_string();
    }
    if trimmed.chars().count() <= 240 {
        return trimmed.to_string();
    }
    let mut bounded: String = trimmed.chars().take(240).collect();
    bounded.push_str("...");
    bounded
}

/// Confirm `revision` names a commit. A name that does not resolve is
/// permanent. Opening the repository or reading its objects can fail
/// transiently, and those errors stay retryable.
fn require_commit(
    process_env: &dyn VcsEnvironment,
    source: &Path,
    revision: &str,
) -> Result<(), DispatchError> {
    let spec = format!("{revision}^{{commit}}");
    let output = git_output(
        process_env,
        source,
        GIT_LOCAL_TIMEOUT,
        &["rev-parse", "--verify", "-q", &spec],
    )?;
    if output.success {
        return Ok(());
    }
    if missing_commit(&output) {
        let stderr = output.stderr.trim();
        return Err(permanent(if stderr.is_empty() {
            format!("inspection revision {revision} does not name a commit")
        } else {
            format!("inspection revision {revision} does not name a commit: {stderr}")
        }));
    }
    Err(retryable(format!(
        "git rev-parse --verify -q {spec}: {}",
        output.stderr.trim()
    )))
}

/// `rev-parse --verify -q <rev>^{commit}` exits 1 with empty stderr when the
/// name is absent. A type mismatch names the object. Repository-level
/// failures write a fatal line and are not a missing commit, and neither is a
/// Git that a signal ended before it could answer.
fn missing_commit(output: &GitCommandOutput) -> bool {
    if output.code != Some(1) {
        return false;
    }
    let stderr = output.stderr.trim();
    if stderr.is_empty() {
        return true;
    }
    let stderr = stderr.to_ascii_lowercase();
    if is_repository_or_io_failure(&stderr) {
        return false;
    }
    stderr.contains("expected commit type") || stderr.contains("not a valid object name")
}

fn raw_git_output(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    deadline: Duration,
    args: &[&str],
) -> Result<GitCommandOutput, orbit_common::OrbitError> {
    let mut argv = vec![
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "gc.auto=0",
    ];
    argv.extend_from_slice(args);
    process_env.native_git_within(root, &argv, deadline)
}

fn git_output(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    deadline: Duration,
    args: &[&str],
) -> Result<GitCommandOutput, DispatchError> {
    raw_git_output(process_env, root, deadline, args).map_err(|error| retryable(error.to_string()))
}

fn permanent(message: impl std::fmt::Display) -> DispatchError {
    DispatchError::CliInvocationPermanent(format!("source inspection: {message}"))
}

fn retryable(message: impl std::fmt::Display) -> DispatchError {
    DispatchError::CliInvocationFailed(format!("source inspection: {message}"))
}

fn io_failure(error: io::Error) -> DispatchError {
    retryable(error)
}
