//! Operator credentials for processes no login shell starts [ORB-15154].
//!
//! CLI jobs, the clock tick, the web service and `orbit mcp serve` can lack
//! the variables a login shell exports (a dedicated worker token, say). Every
//! run they start would then lack those variables whatever `execution.env.pass`
//! says. The operator keeps the values in one owner-only file beside the
//! global `config.toml`. Each caller admits from it only the names that
//! workspace's effective `execution.env.pass` lists and the sources its crews'
//! `env` entries read. Callers pass the values as child-environment data and
//! report only names. The unit file never contains a secret.

use std::io::Read;
use std::path::{Path, PathBuf};

use crate::OrbitError;
use crate::fs::{io, path};

/// File name of the clock environment file under the global Orbit root.
pub const CLOCK_ENV_FILE_NAME: &str = "clock.env";

/// Upper bound on the file size read; a credential file is a few lines.
const MAX_ENV_FILE_BYTES: u64 = 64 * 1024;

/// Why a crew's `file:` credential source supplies no value. Describes the
/// file's state only, never its contents; the caller names the crew and path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecretFileError {
    /// Nothing exists at the path.
    #[error("the file does not exist")]
    Missing,
    /// The path is a symlink, which could redirect the read elsewhere.
    #[error("refusing a symlink; point the config at the real file")]
    Symlink,
    /// The path exists but is not a regular file.
    #[error("it is not a regular file")]
    NotRegular,
    /// Group or others can read the file.
    #[error("refusing mode {mode:03o}: it lets other users read it; run `chmod 600`")]
    Shared {
        /// The permission bits found.
        mode: u32,
    },
    /// Another user owns the file.
    #[error("refusing it: it is not owned by the user running this process")]
    ForeignOwner,
    /// The file holds nothing but whitespace.
    #[error("the file is empty")]
    Empty,
    /// The file could not be opened or read.
    #[error("it cannot be read: {0}")]
    Unreadable(String),
}

/// Name-only state of `clock.env` under the global Orbit root. Never carries
/// secret values or file contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClockEnvFileState {
    /// No file exists at the expected path.
    Missing,
    /// The file is masked by the agent sandbox's `/dev/null` bind mount.
    Hidden,
    /// The file exists and passes owner-only checks, with no recognizable
    /// non-empty variable assignments (blank lines, comments, or empty values only).
    Empty,
    /// The file exists and passes owner-only checks, with at least one
    /// non-empty assignment. `matched_names` lists only the requested names
    /// holding non-empty values.
    Present {
        /// Requested variable names that hold non-empty values in the file.
        matched_names: Vec<String>,
    },
    /// The file exists but cannot be opened, read, or fails owner-only safety
    /// checks. `reason` never holds file contents or secret values.
    Unreadable {
        /// Non-secret explanation of the refusal or I/O failure.
        reason: String,
    },
}

/// The clock environment file for a global Orbit root.
pub fn clock_env_file_path(global_root: &Path) -> PathBuf {
    global_root.join(CLOCK_ENV_FILE_NAME)
}

/// The `pass` entries the file at `path` holds a non-empty value for, parsed
/// without touching the process environment. `Ok(None)` when the file does not
/// exist or is the agent sandbox's `/dev/null` mask. Fails closed for a file that
/// is a symlink, not a regular file, owned by another user, or readable by group
/// or others.
pub fn read_env_file(
    path: &Path,
    pass: &[String],
) -> Result<Option<Vec<(String, String)>>, OrbitError> {
    if is_null_device_mask(path) {
        return Ok(None);
    }
    let file = match io::open_read_only_no_follow(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(OrbitError::Io(format!(
                "cannot open {}: {error}",
                path.display()
            )));
        }
    };
    let metadata = file
        .metadata()
        .map_err(|error| OrbitError::Io(format!("cannot stat {}: {error}", path.display())))?;
    if !metadata.is_file() {
        return Err(OrbitError::InvalidInput(format!(
            "{} must be a regular file",
            path.display()
        )));
    }
    require_owner_only(path, &metadata)?;
    let mut text = String::new();
    file.take(MAX_ENV_FILE_BYTES)
        .read_to_string(&mut text)
        .map_err(|error| OrbitError::Io(format!("cannot read {}: {error}", path.display())))?;
    Ok(Some(parse_env_text(&text, pass)))
}

/// Whether `path` is the character device `/dev/null` itself. The agent sandbox
/// hides `clock.env` by binding `/dev/null` over it, so reads yield nothing and
/// no operator repair applies: it is treated as absent. Nothing is read from it.
/// A symlink to `/dev/null` is not the mask and stays refused, as does any other
/// device or non-regular file.
#[cfg(unix)]
fn is_null_device_mask(path: &Path) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    metadata.file_type().is_char_device()
        && std::fs::metadata("/dev/null").is_ok_and(|null| null.rdev() == metadata.rdev())
}

#[cfg(not(unix))]
fn is_null_device_mask(_path: &Path) -> bool {
    false
}

/// Whether the effective user alone can modify this owner configuration entry.
#[cfg(unix)]
pub fn owner_controlled(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid reads the process credentials without preconditions.
    metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o022 == 0
}

/// Protected role loading needs an ownership check on this platform.
#[cfg(not(unix))]
pub fn owner_controlled(_metadata: &std::fs::Metadata) -> bool {
    false
}

/// Read one credential from an owner-only file: the contents, with trailing
/// newlines (and carriage returns) trimmed. `path` may start with `~/`, which
/// expands to the invoking user's home directory.
///
/// Applies the same checks as the clock environment file, and fails closed for
/// a symlink, a non-regular file, a file owned by another user, one readable
/// by group or others, and a missing or empty one. The value never appears in
/// an error.
pub fn read_secret_file(env: &crate::Env, path: &str) -> Result<String, SecretFileError> {
    let path = expand_home(env, path);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() => return Err(SecretFileError::Symlink),
        Ok(metadata) if !metadata.is_file() => return Err(SecretFileError::NotRegular),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(SecretFileError::Missing);
        }
        Err(error) => return Err(SecretFileError::Unreadable(error.to_string())),
    }
    // `O_NOFOLLOW` closes the race between the check above and this open.
    let file = io::open_read_only_no_follow(&path)
        .map_err(|error| SecretFileError::Unreadable(error.to_string()))?;
    let metadata = file
        .metadata()
        .map_err(|error| SecretFileError::Unreadable(error.to_string()))?;
    if !metadata.is_file() {
        return Err(SecretFileError::NotRegular);
    }
    secret_file_permissions(&metadata)?;
    let mut text = String::new();
    file.take(MAX_ENV_FILE_BYTES)
        .read_to_string(&mut text)
        .map_err(|error| SecretFileError::Unreadable(error.to_string()))?;
    let value = text.trim_end_matches(['\n', '\r']);
    if value.trim().is_empty() {
        return Err(SecretFileError::Empty);
    }
    Ok(value.to_string())
}

/// `path` with a leading `~/` replaced by the home directory. A path that
/// cannot be expanded is returned as written and reads as missing.
fn expand_home(env: &crate::Env, path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => {
            path::home_dir(env).map_or_else(|_| PathBuf::from(path), |home| home.join(rest))
        }
        None => PathBuf::from(path),
    }
}

#[cfg(unix)]
fn secret_file_permissions(metadata: &std::fs::Metadata) -> Result<(), SecretFileError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let mode = metadata.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(SecretFileError::Shared { mode });
    }
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    #[cfg(feature = "test-support")]
    let uid = TEST_EFFECTIVE_UID.with(|value| value.get().unwrap_or(uid));
    if metadata.uid() != uid {
        return Err(SecretFileError::ForeignOwner);
    }
    Ok(())
}

#[cfg(all(unix, feature = "test-support"))]
thread_local! {
    static TEST_EFFECTIVE_UID: std::cell::Cell<Option<libc::uid_t>> =
        const { std::cell::Cell::new(None) };
}

/// Run an ownership check with a simulated effective uid on the current thread.
#[cfg(all(unix, feature = "test-support"))]
pub fn with_test_effective_uid<T>(uid: libc::uid_t, operation: impl FnOnce() -> T) -> T {
    struct Restore(Option<libc::uid_t>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_EFFECTIVE_UID.with(|value| value.set(self.0));
        }
    }
    let previous = TEST_EFFECTIVE_UID.with(|value| value.replace(Some(uid)));
    let _restore = Restore(previous);
    operation()
}

#[cfg(not(unix))]
fn secret_file_permissions(_metadata: &std::fs::Metadata) -> Result<(), SecretFileError> {
    Ok(())
}

#[cfg(unix)]
fn require_owner_only(path: &Path, metadata: &std::fs::Metadata) -> Result<(), OrbitError> {
    match secret_file_permissions(metadata) {
        Ok(()) => Ok(()),
        Err(SecretFileError::Shared { mode }) => Err(OrbitError::InvalidInput(format!(
            "refusing {}: mode {mode:03o} lets other users read it; run `chmod 600 {}`",
            path.display(),
            path.display()
        ))),
        Err(SecretFileError::ForeignOwner) => Err(OrbitError::InvalidInput(format!(
            "refusing {}: it is not owned by the user running this process",
            path.display()
        ))),
        Err(error) => Err(OrbitError::InvalidInput(format!(
            "refusing {}: {error}",
            path.display()
        ))),
    }
}

#[cfg(not(unix))]
fn require_owner_only(_path: &Path, _metadata: &std::fs::Metadata) -> Result<(), OrbitError> {
    Ok(())
}

/// Parse `NAME=value` lines, keeping only names in `pass`.
///
/// Blank lines and `#` comments are skipped, as is a leading `export `. A value
/// may be wrapped in one pair of single or double quotes; nothing is expanded.
/// Empty values and `ORBIT_` names are dropped: the latter are never
/// credentials and the child-environment builder refuses the privileged ones
/// anyway. A repeated name keeps its last value.
pub fn parse_env_text(text: &str, pass: &[String]) -> Vec<(String, String)> {
    let mut parsed: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let Some((name, value)) = parse_env_entry(line) else {
            continue;
        };
        if !pass.iter().any(|allowed| allowed == name) {
            continue;
        }
        parsed.retain(|(existing, _)| existing != name);
        if !value.is_empty() {
            parsed.push((name.to_string(), value.to_string()));
        }
    }
    parsed
}

/// Extract one `(NAME, unquoted_value)` pair from a `clock.env` line, skipping
/// blank lines, comments, lines without `=`, empty names, and `ORBIT_` names.
fn parse_env_entry(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
    let (name, value) = line.split_once('=')?;
    let name = name.trim();
    if name.is_empty() || name.starts_with("ORBIT_") {
        return None;
    }
    Some((name, unquote(value.trim())))
}

fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
        {
            return inner;
        }
    }
    value
}

/// Load child-environment defaults for the `pass` names the clock environment
/// file holds and the process lacks. A non-empty ambient value wins.
///
/// This only reads the environment and is safe for multithreaded callers.
/// Callers must pass the returned values as child-environment data and report
/// only their names; no credential is exported into the ambient process.
pub fn load_clock_env(
    env: &crate::Env,
    global_root: &Path,
    pass: &[String],
) -> Result<Vec<(String, String)>, OrbitError> {
    Ok(read_env_file(&clock_env_file_path(global_root), pass)?
        .unwrap_or_default()
        .into_iter()
        .filter(|(name, _)| env.var(name).is_none_or(|held| held.is_empty()))
        .collect())
}

/// Names `pass` lists that the clock environment file holds a value for, or
/// `None` when the file is absent. Used to report on the file without
/// supplying its values to children. A refused or unreadable file is an error.
pub fn clock_env_file_names(
    global_root: &Path,
    pass: &[String],
) -> Result<Option<Vec<String>>, OrbitError> {
    Ok(read_env_file(&clock_env_file_path(global_root), pass)?
        .map(|entries| entries.into_iter().map(|(name, _)| name).collect()))
}

/// Inspect `clock.env` under `global_root` without returning secret values.
///
/// Uses the same `O_NOFOLLOW`, regular-file, owner-only, size-cap, and
/// assignment-parsing rules as [`read_env_file`], while distinguishing a
/// missing file, the sandbox `/dev/null` mask, an empty/comment-only file, a
/// file with non-empty assignments, and a refused or unreadable file.
pub fn inspect_clock_env_file(global_root: &Path, names: &[String]) -> ClockEnvFileState {
    inspect_clock_env_file_at(&clock_env_file_path(global_root), names)
}

/// Inspect the env file at `path` without returning secret values.
fn inspect_clock_env_file_at(path: &Path, names: &[String]) -> ClockEnvFileState {
    if is_null_device_mask(path) {
        return ClockEnvFileState::Hidden;
    }
    let file = match io::open_read_only_no_follow(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ClockEnvFileState::Missing;
        }
        Err(error) => {
            return ClockEnvFileState::Unreadable {
                reason: format!("cannot open {}: {error}", path.display()),
            };
        }
    };
    let metadata = match file.metadata() {
        Ok(metadata) => metadata,
        Err(error) => {
            return ClockEnvFileState::Unreadable {
                reason: format!("cannot stat {}: {error}", path.display()),
            };
        }
    };
    if !metadata.is_file() {
        return ClockEnvFileState::Unreadable {
            reason: format!("{} must be a regular file", path.display()),
        };
    }
    if let Err(error) = require_owner_only(path, &metadata) {
        return ClockEnvFileState::Unreadable {
            reason: error.to_string(),
        };
    }
    let mut text = String::new();
    if let Err(error) = file.take(MAX_ENV_FILE_BYTES).read_to_string(&mut text) {
        return ClockEnvFileState::Unreadable {
            reason: format!("cannot read {}: {error}", path.display()),
        };
    }
    let mut active_names: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for line in text.lines() {
        let Some((name, value)) = parse_env_entry(line) else {
            continue;
        };
        if value.is_empty() {
            active_names.remove(name);
        } else {
            active_names.insert(name);
        }
    }
    if active_names.is_empty() {
        return ClockEnvFileState::Empty;
    }
    let matched_names = active_names
        .into_iter()
        .filter(|name| names.iter().any(|wanted| wanted == name))
        .map(str::to_string)
        .collect();
    ClockEnvFileState::Present { matched_names }
}
