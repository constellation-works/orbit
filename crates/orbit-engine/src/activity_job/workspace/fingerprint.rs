use orbit_types::identity::lower_hex;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::SystemTime;

use crate::activity_job::dispatcher::DispatchError;
use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::git::{GitBytesOutcome, git_run_bytes};

// Fingerprint parsing and recovery patches require uncolored a/ and b/
// paths regardless of the user's Git presentation settings.
pub(super) const DIFF_IDENTITY_FLAGS: [&str; 8] = [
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

/// Stable identity for an untracked directory that is not a repository with a
/// resolved HEAD. An unborn nested repository and a directory Git listed
/// without its own toplevel share this marker, so two snapshots of the same
/// directory still match.
const OPAQUE_DIRECTORY_IDENTITY: &str = "opaque-directory";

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

enum UntrackedPathKind {
    Missing,
    Symlink,
    Directory,
    File,
}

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

fn untracked_file_identity(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    path: &str,
) -> Result<Option<String>, DispatchError> {
    match untracked_path_kind(root, path)? {
        UntrackedPathKind::Missing => Ok(None),
        UntrackedPathKind::Symlink => untracked_symlink_identity(process_env, root, path),
        UntrackedPathKind::Directory => untracked_directory_identity(process_env, root, path),
        UntrackedPathKind::File => untracked_regular_file_identity(process_env, root, path),
    }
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

fn parse_porcelain_v2(bytes: &[u8]) -> Result<(Vec<String>, Vec<String>), DispatchError> {
    let mut tracked_dirty = Vec::new();
    let mut untracked = Vec::new();
    let mut records = bytes
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty());
    while let Some(record) = records.next() {
        if record.starts_with(b"#") {
            continue;
        }
        if record.starts_with(b"? ") {
            untracked.push(lossy_path(&record[2..]));
            continue;
        }
        if record.starts_with(b"! ") {
            continue;
        }
        if record.starts_with(b"1 ") {
            tracked_dirty.push(porcelain_path(record, 8)?);
            continue;
        }
        if record.starts_with(b"u ") {
            tracked_dirty.push(porcelain_path(record, 10)?);
            continue;
        }
        if record.starts_with(b"2 ") {
            tracked_dirty.push(porcelain_path(record, 9)?);
            // `-z` rename records are followed by the original path.
            let _orig = records.next();
            continue;
        }
        return Err(DispatchError::CliInvocationPermanent(format!(
            "unrecognized git status --porcelain=v2 record: {}",
            String::from_utf8_lossy(record)
        )));
    }
    Ok((tracked_dirty, untracked))
}

fn porcelain_path(record: &[u8], fields_before_path: usize) -> Result<String, DispatchError> {
    rest_after_n_spaces(record, fields_before_path)
        .map(lossy_path)
        .ok_or_else(|| {
            DispatchError::CliInvocationPermanent(format!(
                "git status --porcelain=v2 record missing path: {}",
                String::from_utf8_lossy(record)
            ))
        })
}

fn rest_after_n_spaces(bytes: &[u8], n: usize) -> Option<&[u8]> {
    let mut seen = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b' ' {
            seen += 1;
            if seen == n {
                return Some(&bytes[index + 1..]);
            }
        }
    }
    None
}

fn lossy_path(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn index_entries_by_path(index: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut entries = BTreeMap::new();
    for record in index
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let path = lossy_path(&record[tab + 1..]);
        let entry: &mut Vec<u8> = entries.entry(path).or_default();
        entry.extend_from_slice(record);
        entry.push(0);
    }
    entries
}

fn split_combined_diff(bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut patches = BTreeMap::new();
    for chunk in diff_chunks(bytes) {
        if let Some(path) = path_from_diff_chunk(chunk) {
            patches.insert(path, chunk.to_vec());
        }
    }
    patches
}

pub(super) fn diff_chunks(bytes: &[u8]) -> Vec<&[u8]> {
    let starts = diff_chunk_starts(bytes);
    if starts.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::with_capacity(starts.len());
    for (index, start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(bytes.len());
        chunks.push(&bytes[*start..end]);
    }
    chunks
}

fn is_diff_chunk_start(bytes: &[u8]) -> bool {
    const MARKERS: [&[u8]; 3] = [b"diff --git ", b"diff --cc ", b"diff --combined "];
    MARKERS.iter().any(|marker| bytes.starts_with(marker))
}

pub(super) fn diff_chunk_starts(bytes: &[u8]) -> Vec<usize> {
    const PREFIX: &[u8] = b"\ndiff ";
    let mut starts = Vec::new();
    if is_diff_chunk_start(bytes) {
        starts.push(0);
    }
    let mut search_from = 0;
    while search_from + PREFIX.len() <= bytes.len() {
        let rest = &bytes[search_from..];
        let Some(pos) = rest
            .windows(PREFIX.len())
            .position(|window| window == PREFIX)
        else {
            break;
        };
        let candidate = search_from + pos + 1;
        if is_diff_chunk_start(&bytes[candidate..]) {
            starts.push(candidate);
        }
        search_from = candidate;
    }
    starts
}

fn path_from_diff_chunk(chunk: &[u8]) -> Option<String> {
    let line_end = chunk
        .iter()
        .position(|byte| *byte == b'\n')
        .unwrap_or(chunk.len());
    let line = String::from_utf8_lossy(&chunk[..line_end]);
    let line = line.trim_end_matches('\r');
    if let Some(rest) = line.strip_prefix("diff --git ") {
        return parse_diff_git_paths(rest);
    }
    if let Some(rest) = line.strip_prefix("diff --cc ") {
        return parse_single_diff_path(rest);
    }
    if let Some(rest) = line.strip_prefix("diff --combined ") {
        return parse_single_diff_path(rest);
    }
    None
}

fn parse_diff_git_paths(rest: &str) -> Option<String> {
    if rest.starts_with('"') {
        let (first, rest) = unescape_git_c_quoted(rest)?;
        let rest = rest.trim_start();
        let (second, _) = unescape_git_c_quoted(rest)?;
        return strip_diff_prefix(&second).or_else(|| strip_diff_prefix(&first));
    }

    let rest = rest.strip_prefix("a/")?;
    if rest.len() >= 3 && rest.len() % 2 == 1 {
        let path_len = (rest.len() - 3) / 2;
        if rest.get(path_len..path_len + 3) == Some(" b/")
            && rest.get(..path_len) == rest.get(path_len + 3..)
        {
            return Some(rest[..path_len].to_string());
        }
    }
    rest.split_once(" b/").map(|(_, right)| right.to_string())
}

fn parse_single_diff_path(rest: &str) -> Option<String> {
    let rest = rest.trim();
    if rest.starts_with('"') {
        let (quoted, _) = unescape_git_c_quoted(rest)?;
        return Some(strip_diff_prefix(&quoted).unwrap_or(quoted));
    }
    Some(rest.to_string())
}

fn strip_diff_prefix(path: &str) -> Option<String> {
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .map(ToOwned::to_owned)
}

/// Decode a C-quoted Git path. Escapes and raw bytes are collected as bytes
/// and decoded once, so an octal-escaped UTF-8 sequence (`\303\251`) yields
/// the same path the status scan reports rather than one char per byte.
fn unescape_git_c_quoted(input: &str) -> Option<(String, &str)> {
    let input = input.strip_prefix('"')?;
    let mut decoded = Vec::new();
    let mut bytes = input.as_bytes();
    while let Some((head, rest)) = bytes.split_first() {
        match *head {
            b'"' => {
                return Some((lossy_path(&decoded), std::str::from_utf8(rest).ok()?));
            }
            b'\\' => {
                let (escaped, remaining) = unescape_git_escape(rest)?;
                decoded.push(escaped);
                bytes = remaining;
            }
            byte => {
                decoded.push(byte);
                bytes = rest;
            }
        }
    }
    None
}

fn unescape_git_escape(bytes: &[u8]) -> Option<(u8, &[u8])> {
    let (head, rest) = bytes.split_first()?;
    match *head {
        b'n' => Some((b'\n', rest)),
        b't' => Some((b'\t', rest)),
        b'r' => Some((b'\r', rest)),
        b'a' => Some((0x07, rest)),
        b'b' => Some((0x08, rest)),
        b'f' => Some((0x0c, rest)),
        b'v' => Some((0x0b, rest)),
        b'0'..=b'7' => {
            if bytes.len() < 3 {
                return None;
            }
            let octal = std::str::from_utf8(&bytes[..3]).ok()?;
            let value = u8::from_str_radix(octal, 8).ok()?;
            Some((value, &bytes[3..]))
        }
        byte => Some((byte, rest)),
    }
}

fn untracked_path_kind(root: &Path, path: &str) -> Result<UntrackedPathKind, DispatchError> {
    match fs::symlink_metadata(root.join(path)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(UntrackedPathKind::Missing)
        }
        Err(error) => Err(untracked_inspect_error(root, path, &error)),
        Ok(metadata) if metadata.file_type().is_symlink() => Ok(UntrackedPathKind::Symlink),
        Ok(metadata) if metadata.file_type().is_dir() => Ok(UntrackedPathKind::Directory),
        Ok(_) => Ok(UntrackedPathKind::File),
    }
}

fn untracked_inspect_error(root: &Path, path: &str, error: &std::io::Error) -> DispatchError {
    DispatchError::CliInvocationPermanent(format!(
        "snapshot Git state in '{}': inspect untracked path '{}': {error}",
        root.display(),
        path
    ))
}

/// Identity of one untracked directory.
///
/// `git status --untracked-files=all` still reports a nested repository as a
/// single directory, and `git hash-object` fails on it (`Unable to hash`).
/// When `rev-parse --show-toplevel` names this directory, the identity is its
/// HEAD. Git walks up to the parent checkout when the directory is not its
/// own repository, so a mismatched toplevel must not borrow the parent HEAD.
/// No resolved HEAD — an unborn repository, dubious ownership, or a directory
/// that is not a repository — is [`OPAQUE_DIRECTORY_IDENTITY`]. A path that
/// disappears between status and this read is omitted, matching files.
fn untracked_directory_identity(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    path: &str,
) -> Result<Option<String>, DispatchError> {
    let directory = root.join(path);
    match fs::symlink_metadata(&directory) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(untracked_inspect_error(root, path, &error)),
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return untracked_symlink_identity(process_env, root, path);
        }
        Ok(metadata) if !metadata.file_type().is_dir() => {
            return untracked_regular_file_identity(process_env, root, path);
        }
        Ok(_) => {}
    }

    // `-C` consumes the next argument, so a path that itself starts with `-`
    // has to be anchored or Git treats it as an option.
    let cd = if path.starts_with('-') {
        format!("./{path}")
    } else {
        path.to_string()
    };
    let toplevel = git_output_raw(
        process_env,
        root,
        &["-C", &cd, "rev-parse", "--show-toplevel"],
    )?;
    let nested_root =
        toplevel.success && directory_is_reported_toplevel(&directory, &toplevel.stdout);
    if !nested_root {
        return missing_or_opaque(root, path, &directory);
    }
    let head = git_output_raw(
        process_env,
        root,
        &["-C", &cd, "rev-parse", "--verify", "HEAD"],
    )?;
    if head.success
        && let Some(oid) = git_oid(&head.stdout)
    {
        return Ok(Some(format!("git-head:{oid}")));
    }
    missing_or_opaque(root, path, &directory)
}

fn directory_is_reported_toplevel(directory: &Path, stdout: &[u8]) -> bool {
    let reported = String::from_utf8_lossy(stdout);
    let reported = reported.trim();
    if reported.is_empty() {
        return false;
    }
    match (directory.canonicalize(), Path::new(reported).canonicalize()) {
        (Ok(directory), Ok(reported)) => directory == reported,
        _ => false,
    }
}

fn git_oid(stdout: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(stdout).ok()?.trim();
    if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(text)
    } else {
        None
    }
}

fn missing_or_opaque(
    root: &Path,
    path: &str,
    directory: &Path,
) -> Result<Option<String>, DispatchError> {
    match fs::symlink_metadata(directory) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(untracked_inspect_error(root, path, &error)),
        Ok(_) => Ok(Some(OPAQUE_DIRECTORY_IDENTITY.to_string())),
    }
}

fn untracked_regular_file_identity(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    path: &str,
) -> Result<Option<String>, DispatchError> {
    let args = ["hash-object", "--no-filters", "--", path];
    let output = git_output_raw(process_env, root, &args)?;
    if output.success {
        return Ok(Some(git_blob_label(&output.stdout)));
    }

    match fs::symlink_metadata(root.join(path)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(git_command_error(root, &args, &output)),
    }
}

fn untracked_symlink_identity(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    path: &str,
) -> Result<Option<String>, DispatchError> {
    let target = match fs::read_link(root.join(path)) {
        Ok(target) => target,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(DispatchError::CliInvocationPermanent(format!(
                "snapshot Git state in '{}': read untracked symlink '{}': {error}",
                root.display(),
                path
            )));
        }
    };
    git_blob_identity(process_env, root, &os_path_bytes(&target)).map(Some)
}

fn git_blob_identity(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    bytes: &[u8],
) -> Result<String, DispatchError> {
    let args = ["hash-object", "--stdin"];
    let output = git_output_with_stdin(process_env, root, &args, bytes)?;
    if output.success {
        return Ok(git_blob_label(&output.stdout));
    }
    Err(git_command_error(root, &args, &output))
}

fn git_blob_label(stdout: &[u8]) -> String {
    format!("git-blob:{}", String::from_utf8_lossy(stdout).trim())
}

fn os_path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().as_bytes().to_vec()
    }
}

fn untracked_content_identities(
    process_env: &dyn VcsEnvironment,
    root: &Path,
    paths: &[String],
) -> Result<BTreeMap<String, String>, DispatchError> {
    let mut identities = BTreeMap::new();
    let mut batch_paths = Vec::new();
    let mut record_per_path = |path: &String| -> Result<(), DispatchError> {
        if let Some(identity) = untracked_file_identity(process_env, root, path)? {
            identities.insert(path.clone(), identity);
        }
        Ok(())
    };
    for path in paths {
        match untracked_path_kind(root, path)? {
            UntrackedPathKind::Missing => {}
            // Directories are never blob inputs. `hash-object --stdin-paths`
            // fails the whole batch with "Unable to hash" when one path is a
            // nested repository.
            UntrackedPathKind::Symlink | UntrackedPathKind::Directory => record_per_path(path)?,
            UntrackedPathKind::File if path.contains('\n') || path.starts_with('"') => {
                record_per_path(path)?
            }
            UntrackedPathKind::File => batch_paths.push(path.clone()),
        }
    }

    let mut remaining = batch_paths;
    for _ in 0..3 {
        if remaining.is_empty() {
            break;
        }
        let args = ["hash-object", "--no-filters", "--stdin-paths"];
        let stdin = remaining.join("\n");
        let stdin = format!("{stdin}\n");
        let output = git_output_with_stdin(process_env, root, &args, stdin.as_bytes())?;
        if output.success {
            let hashes = String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>();
            if hashes.len() != remaining.len() {
                return Err(DispatchError::CliInvocationPermanent(format!(
                    "snapshot Git state in '{}' with `git hash-object --stdin-paths` returned {} hashes for {} paths",
                    root.display(),
                    hashes.len(),
                    remaining.len()
                )));
            }
            for (path, hash) in remaining.iter().zip(hashes) {
                identities.insert(path.clone(), format!("git-blob:{hash}"));
            }
            break;
        }

        let existed = remaining
            .iter()
            .filter(|path| fs::symlink_metadata(root.join(path)).is_ok())
            .cloned()
            .collect::<Vec<_>>();
        // An atomic tracked-file replacement briefly exposes an untracked
        // sibling temp file. It may disappear between status and hash-object;
        // omit it instead of turning an unrelated snapshot into a failure.
        if existed.len() == remaining.len() {
            return Err(git_command_error(root, &args, &output));
        }
        remaining = existed;
        if remaining.is_empty() {
            break;
        }
    }
    Ok(identities)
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

fn git_output_with_stdin(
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
