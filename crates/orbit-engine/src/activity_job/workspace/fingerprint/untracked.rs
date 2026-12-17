//! Content identities for untracked paths.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use super::capture::{git_command_error, git_output_raw, git_output_with_stdin};
use crate::activity_job::dispatcher::DispatchError;
use crate::context::VcsEnvironment;

/// Stable identity for an untracked directory that is not a repository with a
/// resolved HEAD. An unborn nested repository and a directory Git listed
/// without its own toplevel share this marker, so two snapshots of the same
/// directory still match.
const OPAQUE_DIRECTORY_IDENTITY: &str = "opaque-directory";

enum UntrackedPathKind {
    Missing,
    Symlink,
    Directory,
    File,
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

pub(super) fn untracked_content_identities(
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
