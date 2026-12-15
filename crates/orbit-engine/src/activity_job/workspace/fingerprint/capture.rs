//! Capturing a worktree fingerprint from Git, and the Git helpers it shares.

use orbit_types::identity::lower_hex;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::SystemTime;

use super::diff_parse::{index_entries_by_path, parse_porcelain_v2, split_combined_diff};
use super::untracked::untracked_content_identities;
use crate::activity_job::dispatcher::DispatchError;
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{GitBytesOutcome, git_run_bytes};

// Fingerprint parsing and recovery patches require uncolored a/ and b/
// paths regardless of the user's Git presentation settings.
pub(in crate::activity_job::workspace) const DIFF_IDENTITY_FLAGS: [&str; 8] = [
    "--binary",
    "--full-index",
    "--no-ext-diff",
    "--no-textconv",
    "--no-renames",
    "--no-color",
    "--src-prefix=a/",
    "--dst-prefix=b/",
];

// Agent fan-out invokes this module concurrently. Per-key OnceLocks make
// overlapping captures share one snapshot, and each entry is removed as soon as
// its capture finishes. Nothing outlives the capture: `GIT_OPTIONAL_LOCKS=0`
// keeps `git status` from refreshing the index, so unstaged edits and new
// untracked files change neither HEAD nor the index mtime, and a retained
// snapshot would hand a later dispatch a stale "before". A failed capture is
// dropped the same way, so the next dispatch retries.
static PRIMARY_BEFORE_IN_FLIGHT: LazyLock<
    Mutex<BTreeMap<PrimaryBeforeKey, Arc<PrimaryBeforeCell>>>,
> = LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// Exact, read-only identity of the Git state that an agent invocation can
/// observe or mutate. Large byte streams are represented by domain-separated
/// SHA-256 identities; each untracked path retains one content identity so
/// diagnostics can name the primary-checkout delta without staging it. A file
/// is `git-blob:<oid>`. A directory — the shape `git status` uses for an
/// untracked nested repository — is `git-head:<oid>` when that repository has
/// a HEAD, or `opaque-directory` when it does not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct GitWorktreeFingerprint {
    pub(crate) head: String,
    pub(crate) branch: Option<String>,
    pub(crate) index_sha256: String,
    pub(crate) tracked_patch_sha256: String,
    pub(crate) untracked_content: BTreeMap<String, String>,
    pub(crate) dirty_paths: Vec<String>,
    pub(crate) path_states: BTreeMap<String, GitPathState>,
}

/// Per-path Git identity. Optional identities distinguish an absent index
/// entry, an empty staged/unstaged delta, a deletion from the worktree, and an
/// untracked file without reading file contents into the diagnostic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct GitPathState {
    pub(crate) index_entry_sha256: Option<String>,
    pub(crate) staged_patch_sha256: Option<String>,
    pub(crate) worktree_patch_sha256: Option<String>,
    pub(crate) worktree_present: bool,
    pub(crate) untracked_content_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PrimaryBeforeKey {
    run_id: String,
    root: PathBuf,
    head: String,
    index_mtime: SystemTime,
}

type PrimaryBeforeCell = OnceLock<Result<GitWorktreeFingerprint, DispatchError>>;

/// Capture a primary checkout's pre-provider snapshot, sharing the result with
/// captures of the same run, HEAD and index that overlap in time. A capture that
/// starts after another finished always reads Git again. If the index cannot be
/// identified, fall back to an unshared fingerprint.
pub(crate) fn cached_primary_before_fingerprint(
    process_env: &dyn VcsEnvironment,
    run_id: &str,
    root: &Path,
) -> Result<GitWorktreeFingerprint, DispatchError> {
    let head = git_stdout(process_env, root, &["rev-parse", "--verify", "HEAD"])?;
    let Some(index_mtime) = git_index_mtime(root) else {
        return git_fingerprint_with_head(process_env, root, head);
    };
    let key = PrimaryBeforeKey {
        run_id: run_id.to_string(),
        root: root.to_path_buf(),
        head: head.clone(),
        index_mtime,
    };
    let cell = {
        let mut in_flight = PRIMARY_BEFORE_IN_FLIGHT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(in_flight.entry(key.clone()).or_default())
    };
    let outcome = cell
        .get_or_init(|| git_fingerprint_with_head(process_env, root, head))
        .clone();
    let mut in_flight = PRIMARY_BEFORE_IN_FLIGHT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if in_flight
        .get(&key)
        .is_some_and(|current| Arc::ptr_eq(current, &cell))
    {
        in_flight.remove(&key);
    }
    outcome
}

fn git_index_mtime(root: &Path) -> Option<SystemTime> {
    let dot_git = root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let contents = fs::read_to_string(&dot_git).ok()?;
        let path = contents.trim().strip_prefix("gitdir:")?.trim();
        let path = PathBuf::from(path);
        if path.is_absolute() {
            path
        } else {
            root.join(path)
        }
    };
    fs::metadata(git_dir.join("index")).ok()?.modified().ok()
}

pub(crate) fn git_fingerprint(
    process_env: &dyn VcsEnvironment,
    root: &Path,
) -> Result<GitWorktreeFingerprint, DispatchError> {
    let head = git_stdout(process_env, root, &["rev-parse", "--verify", "HEAD"])?;
    git_fingerprint_with_head(process_env, root, head)
}

fn git_fingerprint_with_head(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    head: String,
) -> Result<GitWorktreeFingerprint, DispatchError> {
    let branch_output = git_output_raw(
        process_env,
        root,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    )?;
    let branch = branch_output
        .success
        .then(|| {
            String::from_utf8_lossy(&branch_output.stdout)
                .trim()
                .to_string()
        })
        .filter(|branch| !branch.is_empty());

    let status = git_stdout_bytes(
        process_env,
        root,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--",
        ],
    )?;
    let (mut tracked_dirty_paths, untracked_paths) = parse_porcelain_v2(&status)?;
    tracked_dirty_paths.sort();
    tracked_dirty_paths.dedup();
    let untracked_content = untracked_content_identities(process_env, root, &untracked_paths)?;

    let mut dirty_paths = tracked_dirty_paths.clone();
    dirty_paths.extend(untracked_content.keys().cloned());
    dirty_paths.sort();
    dirty_paths.dedup();

    // A clean porcelain snapshot avoids both index enumeration and every
    // diff. Dirty snapshots scope each command to exactly the reported paths.
    let index = if tracked_dirty_paths.is_empty() {
        Vec::new()
    } else {
        git_stdout_bytes_for_paths(
            process_env,
            root,
            &["ls-files", "--stage", "-z"],
            &tracked_dirty_paths,
        )?
    };
    let index_entries = index_entries_by_path(&index);
    let has_tracked_dirty = !tracked_dirty_paths.is_empty();
    let git_diff_bytes = |root: &Path, extra: &[&str]| {
        git_diff_bytes_for_paths(process_env, root, extra, &tracked_dirty_paths)
    };
    let staged_patches = if has_tracked_dirty {
        split_combined_diff(&git_diff_bytes(root, &["--cached", "HEAD"])?)
    } else {
        BTreeMap::new()
    };
    let worktree_patches = if has_tracked_dirty {
        split_combined_diff(&git_diff_bytes(root, &[])?)
    } else {
        BTreeMap::new()
    };

    let mut path_states = BTreeMap::new();
    for path in &dirty_paths {
        let index_entry = index_entries.get(path).map(Vec::as_slice).unwrap_or(&[]);
        let staged_patch = staged_patches.get(path).map(Vec::as_slice).unwrap_or(&[]);
        let worktree_patch = worktree_patches.get(path).map(Vec::as_slice).unwrap_or(&[]);
        path_states.insert(
            path.clone(),
            GitPathState {
                index_entry_sha256: optional_sha256_identity("git-index-entry-v1", index_entry),
                staged_patch_sha256: optional_sha256_identity(
                    "git-staged-path-patch-v1",
                    staged_patch,
                ),
                worktree_patch_sha256: optional_sha256_identity(
                    "git-worktree-path-patch-v1",
                    worktree_patch,
                ),
                worktree_present: fs::symlink_metadata(root.join(path)).is_ok(),
                untracked_content_sha256: untracked_content.get(path).cloned(),
            },
        );
    }

    Ok(GitWorktreeFingerprint {
        head,
        branch,
        index_sha256: sha256_identity("git-index-v1", &index),
        tracked_patch_sha256: tracked_patch_identity(&staged_patches, &worktree_patches),
        untracked_content,
        dirty_paths,
        path_states,
    })
}

pub(crate) fn changed_paths(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    before: &GitWorktreeFingerprint,
    after: &GitWorktreeFingerprint,
) -> Vec<String> {
    let all_state_paths = before
        .path_states
        .keys()
        .chain(after.path_states.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut paths = BTreeSet::new();
    for path in all_state_paths {
        if before.path_states.get(&path) != after.path_states.get(&path) {
            paths.insert(path);
        }
    }

    if before.head != after.head
        && let Ok(bytes) = git_stdout_bytes(
            process_env,
            root,
            &[
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                &before.head,
                &after.head,
                "--",
            ],
        )
    {
        paths.extend(nul_paths(&bytes));
    }
    if paths.is_empty() {
        if before.head != after.head {
            paths.insert("<head>".to_string());
        }
        if before.branch != after.branch {
            paths.insert("<branch-ref>".to_string());
        }
        if before.index_sha256 != after.index_sha256 {
            paths.insert("<index>".to_string());
        }
        if before.tracked_patch_sha256 != after.tracked_patch_sha256 {
            paths.insert("<tracked-patch>".to_string());
        }
    }
    paths.into_iter().collect()
}

fn git_diff_bytes_for_paths(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    extra: &[&str],
    paths: &[String],
) -> Result<Vec<u8>, DispatchError> {
    let mut args = Vec::with_capacity(2 + DIFF_IDENTITY_FLAGS.len() + extra.len() + paths.len());
    args.push("diff");
    args.extend(DIFF_IDENTITY_FLAGS);
    args.extend(extra.iter().copied());
    args.push("--");
    args.extend(paths.iter().map(String::as_str));
    git_stdout_bytes(process_env, root, &args)
}

fn git_stdout_bytes_for_paths(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    prefix: &[&str],
    paths: &[String],
) -> Result<Vec<u8>, DispatchError> {
    let mut args = Vec::with_capacity(prefix.len() + 1 + paths.len());
    args.extend(prefix.iter().copied());
    args.push("--");
    args.extend(paths.iter().map(String::as_str));
    git_stdout_bytes(process_env, root, &args)
}

fn tracked_patch_identity(
    staged: &BTreeMap<String, Vec<u8>>,
    worktree: &BTreeMap<String, Vec<u8>>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"git-tracked-path-patches-v2");
    hasher.update([0]);
    for path in staged
        .keys()
        .chain(worktree.keys())
        .collect::<BTreeSet<_>>()
    {
        let staged_patch = staged.get(path).map(Vec::as_slice).unwrap_or_default();
        let worktree_patch = worktree.get(path).map(Vec::as_slice).unwrap_or_default();
        hasher.update((path.len() as u64).to_be_bytes());
        hasher.update(path.as_bytes());
        hasher.update((staged_patch.len() as u64).to_be_bytes());
        hasher.update(staged_patch);
        hasher.update((worktree_patch.len() as u64).to_be_bytes());
        hasher.update(worktree_patch);
    }
    format!("sha256:{}", lower_hex(hasher.finalize()))
}

pub(crate) fn nul_paths(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect()
}

fn sha256_identity(domain: &str, bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    hasher.update([0]);
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
    format!("sha256:{}", lower_hex(hasher.finalize()))
}

fn optional_sha256_identity(domain: &str, bytes: &[u8]) -> Option<String> {
    (!bytes.is_empty()).then(|| sha256_identity(domain, bytes))
}

pub(crate) fn git_stdout(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    args: &[&str],
) -> Result<String, DispatchError> {
    let bytes = git_stdout_bytes(process_env, root, args)?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_string())
}

pub(crate) fn git_stdout_bytes(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    args: &[&str],
) -> Result<Vec<u8>, DispatchError> {
    let output = git_output_raw(process_env, root, args)?;
    if output.success {
        return Ok(output.stdout);
    }
    Err(git_command_error(root, args, &output))
}

pub(crate) fn git_output_raw(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    args: &[&str],
) -> Result<GitBytesOutcome, DispatchError> {
    git_output_with_optional_stdin(process_env, root, args, None)
}

pub(crate) fn git_is_ancestor(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    ancestor: &str,
    descendant: &str,
) -> Result<bool, DispatchError> {
    Ok(git_output_raw(
        process_env,
        root,
        &[
            "merge-base",
            "--is-ancestor",
            "--end-of-options",
            ancestor,
            descendant,
        ],
    )?
    .success)
}

pub(super) fn git_output_with_stdin(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    args: &[&str],
    stdin_bytes: &[u8],
) -> Result<GitBytesOutcome, DispatchError> {
    git_output_with_optional_stdin(process_env, root, args, Some(stdin_bytes))
}

fn git_output_with_optional_stdin(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
) -> Result<GitBytesOutcome, DispatchError> {
    // Git runs with `root` as its working directory, so a removed checkout
    // makes the spawn fail with ENOENT, which reads as a missing `git` binary.
    if !root.is_dir() {
        return Err(missing_worktree_error(root));
    }
    let output = git_run_bytes(process_env, root, args, stdin).map_err(|error| {
        DispatchError::CliInvocationPermanent(format!(
            "snapshot Git state in '{}': {error}",
            root.display()
        ))
    })?;
    if output.timed_out {
        return Err(DispatchError::GitTimeout {
            operation: args.join(" "),
            root: root.to_path_buf(),
            timeout_ms: output.timeout_ms,
            diagnostic: output.stderr.trim().to_string(),
        });
    }
    Ok(output)
}

/// A snapshot whose worktree directory is gone. The reason repeats the
/// final-recovery guard's `workspace_path ... is not a directory` refusal
/// (`declared_pair.rs`), so dispatch and recovery name the same condition.
fn missing_worktree_error(root: &Path) -> DispatchError {
    DispatchError::WorktreeIntegrity {
        code: "worktree_mismatch",
        diagnostic: serde_json::json!({
            "code": "worktree_mismatch",
            "reason": format!(
                "worktree is missing: workspace_path '{}' is not a directory",
                root.display()
            ),
            "requested_workspace_path": root.display().to_string(),
            "automatic_reconciliation": false,
        })
        .to_string(),
    }
}

pub(crate) fn git_command_error(
    root: &Path,
    args: &[&str],
    output: &GitBytesOutcome,
) -> DispatchError {
    DispatchError::CliInvocationPermanent(format!(
        "snapshot Git state in '{}' with `git {}` failed (exit code {:?}): {}",
        root.display(),
        args.join(" "),
        output.exit_code,
        output.stderr.trim()
    ))
}
