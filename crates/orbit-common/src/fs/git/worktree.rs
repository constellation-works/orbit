//! Git worktree inventory, including the legacy line-delimited format.

use orbit_types::plugin::is_full_commit_id;
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use super::{GIT_LOCAL_TIMEOUT, GIT_OUTPUT_LIMIT, git_stderr_detail, run_git_bytes_within};
use crate::OrbitError;

/// One entry decoded from `git worktree list --porcelain -z`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitWorktreePorcelainRecord {
    /// Exact filesystem path reported by Git for this worktree.
    pub path: PathBuf,
    /// Exact checked-out branch ref bytes (for example `refs/heads/main`). Unix
    /// refnames may hold non-UTF-8 bytes. `None` when the worktree is detached or bare.
    pub branch: Option<OsString>,
    /// Whether Git marks this worktree as locked (with or without a reason).
    pub locked: bool,
}

/// List worktrees, retaining raw paths and supporting Git versions before `-z`.
/// An unsupported NUL-mode command is retried in legacy mode; launch and timeout
/// errors are propagated. Legacy output is accepted only in Git's known record
/// grammar, since older Git did not quote worktree paths containing newlines.
/// The runner returns `None` only when Git rejects `-z` as unsupported.
pub fn list_worktrees_with<F>(mut run: F) -> Result<Vec<GitWorktreePorcelainRecord>, OrbitError>
where
    F: FnMut(&[&str]) -> Result<Option<Vec<u8>>, OrbitError>,
{
    if let Some(bytes) = run(&["worktree", "list", "--porcelain", "-z"])? {
        return decode_worktree_porcelain(&bytes);
    }
    let bytes = run(&["worktree", "list", "--porcelain"])?.ok_or_else(|| {
        OrbitError::Execution("git worktree list failed in both output modes".to_string())
    })?;
    let common =
        run(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?.ok_or_else(|| {
            OrbitError::Execution("cannot inspect Git's worktree registration".to_string())
        })?;
    ensure_legacy_worktree_paths_are_single_line(&common)?;
    decode_legacy_worktree_porcelain(&bytes)
}

// Git 2.34 prints paths and lock reasons verbatim. A newline can even mimic a
// complete record, so validating the line grammar alone cannot prove that no
// path or lock reason was split. Git derives the main path from the real common
// directory and linked paths from worktrees/*/gitdir. Refuse before decoding
// if any path or lock reason contains a newline.
fn ensure_legacy_worktree_paths_are_single_line(common_output: &[u8]) -> Result<(), OrbitError> {
    let refuse = || {
        OrbitError::Execution(
            "cannot decode legacy git worktree list unambiguously; upgrade Git".to_string(),
        )
    };
    let common = common_output.strip_suffix(b"\n").ok_or_else(refuse)?;
    if common.is_empty() || common.contains(&b'\n') || common.contains(&0) {
        return Err(refuse());
    }
    let common = std::fs::canonicalize(worktree_path_from_bytes(common)?).map_err(|_| refuse())?;
    if common.as_os_str().as_encoded_bytes().contains(&b'\n') {
        return Err(refuse());
    }
    let worktrees = common.join("worktrees");
    let entries = match std::fs::read_dir(&worktrees) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(refuse()),
    };
    if std::fs::canonicalize(&worktrees).map_err(|_| refuse())? != worktrees {
        return Err(refuse());
    }
    for entry in entries {
        let entry = entry.map_err(|_| refuse())?;
        if !entry.file_type().map_err(|_| refuse())?.is_dir() {
            return Err(refuse());
        }
        let gitdir = entry.path().join("gitdir");
        // Refuse missing, redirected or special files; a FIFO must never hang
        // this inventory and a link must not redirect reads outside Git state.
        let (file, opened_path) =
            crate::fs::io::open_read_only_no_follow_with_path(&gitdir).map_err(|_| refuse())?;
        if !opened_path.starts_with(&worktrees) || !file.metadata().map_err(|_| refuse())?.is_file()
        {
            return Err(refuse());
        }
        let mut content = Vec::new();
        std::io::Read::take(file, (GIT_OUTPUT_LIMIT + 1) as u64)
            .read_to_end(&mut content)
            .map_err(|_| refuse())?;
        if content.len() > GIT_OUTPUT_LIMIT {
            return Err(refuse());
        }
        let path = content.strip_suffix(b"\n").unwrap_or(&content);
        if path.is_empty() || path.contains(&b'\n') || path.contains(&0) {
            return Err(refuse());
        }

        let locked = entry.path().join("locked");
        let (file, opened_path) = match crate::fs::io::open_read_only_no_follow_with_path(&locked) {
            Ok(opened) => opened,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return Err(refuse()),
        };
        if !opened_path.starts_with(&worktrees) || !file.metadata().map_err(|_| refuse())?.is_file()
        {
            return Err(refuse());
        }
        let mut content = Vec::new();
        std::io::Read::take(file, (GIT_OUTPUT_LIMIT + 1) as u64)
            .read_to_end(&mut content)
            .map_err(|_| refuse())?;
        // Git terminates the lock reason with a single trailing newline; only
        // an embedded newline or NUL is ambiguous.
        let reason = content.strip_suffix(b"\n").unwrap_or(&content);
        if content.len() > GIT_OUTPUT_LIMIT || reason.contains(&b'\n') || reason.contains(&0) {
            return Err(refuse());
        }
    }
    Ok(())
}

/// Recognize Git's C-locale diagnostic for an unsupported worktree `-z`.
pub fn unsupported_worktree_z(stderr: &[u8]) -> bool {
    stderr
        .windows(b"unknown switch `z'".len())
        .any(|part| part == b"unknown switch `z'")
        || stderr
            .windows(b"unknown option `z'".len())
            .any(|part| part == b"unknown option `z'")
}

/// Run the worktree listing with the common bounded Git command policy.
pub fn list_worktrees(
    env: &crate::EnvSnapshot,
    workspace: &Path,
) -> Result<Vec<GitWorktreePorcelainRecord>, OrbitError> {
    list_worktrees_with(|args| {
        let output = run_git_bytes_within(env, workspace, args, GIT_LOCAL_TIMEOUT)?;
        if output.status.success() {
            Ok(Some(output.stdout))
        } else if args.last() == Some(&"-z") && unsupported_worktree_z(&output.stderr) {
            Ok(None)
        } else {
            Err(OrbitError::Execution(format!(
                "git {} failed in '{}': {}",
                args.join(" "),
                workspace.display(),
                git_stderr_detail(&output.stderr, output.status.code())
            )))
        }
    })
}

/// Decode the line-delimited porcelain emitted by older Git. Reject malformed
/// or ambiguous fields instead of silently authorizing an operation on a
/// truncated path. Git 2.34 emits paths verbatim, not C-quoted.
pub fn decode_legacy_worktree_porcelain(
    bytes: &[u8],
) -> Result<Vec<GitWorktreePorcelainRecord>, OrbitError> {
    let invalid = || {
        OrbitError::Execution(
            "cannot decode legacy git worktree list unambiguously; upgrade Git".to_string(),
        )
    };
    if bytes.is_empty() || !bytes.ends_with(b"\n\n") || bytes.contains(&0) {
        return Err(invalid());
    }
    let mut records = Vec::new();
    for entry in bytes[..bytes.len() - 2]
        .split(|b| *b == b'\n')
        .collect::<Vec<_>>()
        .split(|line| line.is_empty())
    {
        let Some(path) = entry
            .first()
            .and_then(|line| line.strip_prefix(b"worktree "))
        else {
            return Err(invalid());
        };
        let path = worktree_path_from_bytes(path)?;
        if !path.is_absolute() {
            return Err(invalid());
        }
        let mut i = 1;
        if entry.get(i) == Some(&b"bare".as_slice()) {
            i += 1;
        } else {
            let head = entry
                .get(i)
                .and_then(|line| line.strip_prefix(b"HEAD "))
                .ok_or_else(invalid)?;
            if !std::str::from_utf8(head).is_ok_and(is_full_commit_id) {
                return Err(invalid());
            }
            i += 1;
        }
        let mut branch = None;
        if let Some(line) = entry.get(i) {
            if let Some(value) = line.strip_prefix(b"branch ") {
                if !value.starts_with(b"refs/heads/") || value.len() == "refs/heads/".len() {
                    return Err(invalid());
                }
                branch = Some(worktree_branch_from_bytes(value)?);
                i += 1;
            } else if *line == b"detached" {
                i += 1;
            }
        }
        let mut locked = false;
        if let Some(line) = entry.get(i)
            && (*line == b"locked" || line.starts_with(b"locked "))
        {
            locked = true;
            i += 1;
        }
        if entry
            .get(i)
            .is_some_and(|line| line.starts_with(b"prunable "))
        {
            i += 1;
        }
        if i != entry.len() {
            return Err(invalid());
        }
        records.push(GitWorktreePorcelainRecord {
            path,
            branch,
            locked,
        });
    }
    Ok(records)
}

/// Decode Git's NUL-delimited `git worktree list --porcelain -z` output.
///
/// Every field ends in NUL and an empty field closes a record. A `worktree`
/// field opens a record; `branch` records its branch ref with its exact bytes
/// and `locked` or `locked <reason>` marks it locked (the reason may hold spaces
/// and newlines). Other attributes are ignored. A listing that cannot be read
/// exactly (an attribute outside any entry, an empty path, a path or branch
/// that is not representable, or a missing NUL terminator) fails with
/// [`OrbitError::Execution`].
pub fn decode_worktree_porcelain(
    bytes: &[u8],
) -> Result<Vec<GitWorktreePorcelainRecord>, OrbitError> {
    let mut records = Vec::new();
    let mut current: Option<GitWorktreePorcelainRecord> = None;
    let mut rest = bytes;
    while !rest.is_empty() {
        let Some(end) = rest.iter().position(|byte| *byte == 0) else {
            return Err(OrbitError::Execution(
                "git's worktree list ended inside a field".to_string(),
            ));
        };
        let field = &rest[..end];
        rest = &rest[end + 1..];
        if field.is_empty() {
            records.extend(current.take());
        } else if let Some(recorded) = field.strip_prefix(b"worktree ") {
            records.extend(current.take());
            if recorded.is_empty() {
                return Err(OrbitError::Execution(
                    "git's worktree list has an entry with no path".to_string(),
                ));
            }
            current = Some(GitWorktreePorcelainRecord {
                path: worktree_path_from_bytes(recorded)?,
                branch: None,
                locked: false,
            });
        } else if let Some(record) = &mut current {
            if let Some(branch) = field.strip_prefix(b"branch ") {
                record.branch = Some(worktree_branch_from_bytes(branch)?);
            } else if field == b"locked" || field.starts_with(b"locked ") {
                record.locked = true;
            }
        } else {
            return Err(OrbitError::Execution(
                "git's worktree list has an attribute outside any entry".to_string(),
            ));
        }
    }
    records.extend(current.take());
    Ok(records)
}

#[cfg(unix)]
fn worktree_path_from_bytes(bytes: &[u8]) -> Result<PathBuf, OrbitError> {
    use std::os::unix::ffi::OsStringExt;
    Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())))
}

#[cfg(not(unix))]
fn worktree_path_from_bytes(bytes: &[u8]) -> Result<PathBuf, OrbitError> {
    std::str::from_utf8(bytes)
        .map(PathBuf::from)
        .map_err(|error| {
            OrbitError::Execution(format!(
                "git listed a worktree path that is not Unicode: {error}"
            ))
        })
}

/// Keep a checked-out branch ref exactly as Git wrote it. Unix refnames may be
/// non-UTF-8, so the bytes are kept rather than lossily converted or dropped.
#[cfg(unix)]
fn worktree_branch_from_bytes(bytes: &[u8]) -> Result<OsString, OrbitError> {
    use std::os::unix::ffi::OsStringExt;
    Ok(OsString::from_vec(bytes.to_vec()))
}

#[cfg(not(unix))]
fn worktree_branch_from_bytes(bytes: &[u8]) -> Result<OsString, OrbitError> {
    std::str::from_utf8(bytes)
        .map(OsString::from)
        .map_err(|error| {
            OrbitError::Execution(format!("git listed a branch that is not Unicode: {error}"))
        })
}
