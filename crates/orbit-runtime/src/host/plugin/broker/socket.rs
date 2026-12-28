//! Where a run's broker socket lives (design §4.1).
//!
//! `cw_sandbox::broker::RunSocket` creates, sweeps and removes one `0700`
//! directory per run, holding `broker.sock` and an `owner` file naming the
//! host process. Orbit names the parent, `<global_root>/state/plugin-broker/`,
//! which is host-owned `0700` and appears in no agent write grant, so no agent
//! can replace or unlink another run's socket.
//!
//! A socket path that does not fit `sun_path` is refused rather than moved:
//! Bubblewrap gives the agent a private `/tmp`, and macOS agents can write the
//! shared temporary roots.

use cw_sandbox::broker::{Kept, RunSocket, Sweep};
use orbit_common::OrbitError;
use orbit_common::fs::io::PrivateDirError;
use std::error::Error as _;
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

/// The broker root, relative to the global root.
pub(super) const BROKER_DIR: &str = "state/plugin-broker";

/// Owner-only mode for the broker root.
const DIR_MODE: u32 = 0o700;

/// Create a fresh run directory under `global_root`, after sweeping the ones
/// whose host process is gone.
///
/// Each directory on the way is created without following links, then
/// re-inspected: a symlink standing in for `state` or `state/plugin-broker`
/// is refused, as is a broker root another user owns.
pub(super) fn create(global_root: &Path) -> Result<RunSocket, OrbitError> {
    let root = trusted_global_root(global_root)?;
    let broker_root = create_broker_root(&root)?;
    let socket = RunSocket::create(&broker_root).map_err(broker_error)?;
    log_kept(socket.swept());
    Ok(socket)
}

/// Remove run directories whose owning host process is gone.
///
/// A host that exits normally removes its own directory. One that was killed
/// (a cancelled run's worker receives SIGTERM, then SIGKILL) cannot, so the
/// canceller and every later broker start sweep here. A directory is removed
/// only when its owner is confirmed gone and it holds nothing but this user's
/// socket and owner file; [`RunSocket::sweep_orphaned`] states the whole rule.
pub fn sweep_orphaned(global_root: &Path) {
    let Ok(root) = trusted_global_root(global_root) else {
        return;
    };
    let broker_root = root.join(BROKER_DIR);
    // The crate follows a link another trusted user placed above the parent.
    // Orbit creates `state` itself, so a link there is never its own.
    let is_real_dir =
        fs::symlink_metadata(root.join("state")).is_ok_and(|metadata| metadata.is_dir());
    if is_real_dir {
        log_kept(&RunSocket::sweep_orphaned(&broker_root));
    }
}

/// An Orbit error for a refusal of the crate's broker. The crate keeps the
/// operating-system cause on `source`; Orbit's errors are text, so it is
/// written behind the crate's sentence.
pub(super) fn broker_error(error: cw_sandbox::Error) -> OrbitError {
    let mut message = format!("plugin broker: {error}");
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    match error {
        cw_sandbox::Error::SocketPath { .. } => OrbitError::InvalidInput(format!(
            "{message}. Use a shorter global root; the broker never moves its socket to a \
             temporary directory"
        )),
        cw_sandbox::Error::Parent { .. } => OrbitError::PolicyDenied(message),
        _ => OrbitError::Execution(message),
    }
}

/// Log each run directory a sweep left without confirming a running owner.
fn log_kept(sweep: &Sweep) {
    for (dir, kept) in &sweep.kept {
        match kept {
            // It is being created right now.
            Kept::NoOwnerRecord => {}
            Kept::OwnerUnknown { pid } => tracing::debug!(
                target: "orbit.plugin_broker",
                dir = %dir.display(),
                owner_pid = pid,
                "kept a plugin broker directory whose owner could not be described"
            ),
            Kept::Failed { kind } => tracing::warn!(
                target: "orbit.plugin_broker",
                dir = %dir.display(),
                error = %kind,
                "could not remove an orphaned plugin broker directory"
            ),
            Kept::BadOwnerRecord | Kept::NotOurs => tracing::warn!(
                target: "orbit.plugin_broker",
                dir = %dir.display(),
                reason = ?kept,
                "kept a plugin broker directory the sweep could not prove orphaned"
            ),
        }
    }
}

/// The configured global root, resolved without writing anything. Aliasing in
/// the root itself is the operator's layout; everything beneath it is checked.
fn trusted_global_root(global_root: &Path) -> Result<PathBuf, OrbitError> {
    if !global_root.is_absolute()
        || !global_root
            .components()
            .all(|component| matches!(component, Component::RootDir | Component::Normal(_)))
    {
        return Err(OrbitError::InvalidInput(format!(
            "plugin broker root `{}` must be an absolute path without traversal",
            global_root.display()
        )));
    }
    let root = global_root
        .canonicalize()
        .map_err(|error| path_error("resolve plugin broker root", global_root, error))?;
    if !root.is_dir() {
        return Err(OrbitError::InvalidInput(format!(
            "plugin broker root `{}` is not a directory",
            global_root.display()
        )));
    }
    Ok(root)
}

/// Create `state/plugin-broker` one component at a time under `root`, never
/// writing through an existing link.
fn create_broker_root(root: &Path) -> Result<PathBuf, OrbitError> {
    let dir = orbit_common::fs::io::create_private_dir_chain(root, Path::new(BROKER_DIR)).map_err(
        |error| match error {
            PrivateDirError::Symlink { path } => OrbitError::PolicyDenied(format!(
                "plugin broker refuses symlinked directory `{}`",
                path.display()
            )),
            PrivateDirError::NotDirectory { path } => OrbitError::PolicyDenied(format!(
                "plugin broker refuses non-directory path `{}`",
                path.display()
            )),
            PrivateDirError::ForeignOwner { path, uid } => {
                // SAFETY: `geteuid` only reads the calling process's credentials.
                let euid = unsafe { libc::geteuid() };
                OrbitError::PolicyDenied(format!(
                    "plugin broker root `{}` is owned by uid {uid}, not this host (uid {euid})",
                    path.display()
                ))
            }
            PrivateDirError::Io { path, source } => {
                path_error("create plugin broker root", &path, source)
            }
        },
    )?;
    let metadata = fs::symlink_metadata(&dir)
        .map_err(|error| path_error("inspect plugin broker root", &dir, error))?;
    if metadata.mode() & 0o777 != DIR_MODE {
        fs::set_permissions(&dir, fs::Permissions::from_mode(DIR_MODE))
            .map_err(|error| path_error("restrict plugin broker root", &dir, error))?;
    }
    Ok(dir)
}

fn path_error(action: &str, path: &Path, error: io::Error) -> OrbitError {
    OrbitError::Execution(format!("{action} `{}`: {error}", path.display()))
}
