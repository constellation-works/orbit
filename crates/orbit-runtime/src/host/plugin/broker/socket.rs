//! Where a run's broker socket lives (design §4.1).
//!
//! Each run gets its own `0700` directory,
//! `<global_root>/state/plugin-broker/<token>/`, holding `broker.sock` and an
//! `owner` file naming the host process. The token is random only to avoid
//! collisions; it is not a credential. `state/plugin-broker/` is host-owned
//! `0700` and appears in no agent write grant, so no agent can replace or
//! unlink another run's socket.
//!
//! The path is refused rather than moved when it does not fit `sun_path`:
//! Bubblewrap gives the agent a private `/tmp`, and macOS agents can write the
//! shared temporary roots.

use orbit_common::OrbitError;
use orbit_common::fs::io::{atomic_write_text, open_read_only_no_follow};
use orbit_common::process::ancestry::{
    ProcessPresence, ProcessStartKey, process_presence, process_start_key,
};
use orbit_common::security::token;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

/// The broker root, relative to the global root.
pub(crate) const BROKER_DIR: &str = "state/plugin-broker";

/// The socket's name inside a run's directory.
const SOCKET_NAME: &str = "broker.sock";

/// The file naming the host process that owns a run's directory.
const OWNER_NAME: &str = "owner";

/// Owner-only mode for the broker root and every run directory.
const DIR_MODE: u32 = 0o700;

/// One run's socket directory. [`Self::remove`] deletes it.
#[derive(Debug)]
pub(crate) struct RunSocketDir {
    dir: PathBuf,
    socket: PathBuf,
}

impl RunSocketDir {
    /// Create a fresh run directory under `global_root`.
    ///
    /// The socket path's length is checked before anything is created, and
    /// each directory on the way is created without following links, then
    /// re-inspected: a symlink standing in for `state` or `state/plugin-broker`
    /// is refused, as is a broker root another user owns.
    pub(crate) fn create(global_root: &Path) -> Result<Self, OrbitError> {
        let root = trusted_global_root(global_root)?;
        let token = random_token()?;
        let broker_root = root.join(BROKER_DIR);
        let dir = broker_root.join(&token);
        let socket = dir.join(SOCKET_NAME);
        check_socket_path_length(&socket)?;

        create_broker_root(&root)?;
        sweep_orphaned_in(&broker_root);
        orbit_common::fs::io::create_private_dir(&dir)
            .map_err(|error| path_error("create plugin broker run directory", &dir, error))?;
        let created = Self { dir, socket };
        if let Some(owner) = process_start_key(std::process::id()) {
            atomic_write_text(&created.dir.join(OWNER_NAME), &owner_record(owner)).map_err(
                |error| {
                    let _ = created.remove();
                    path_error("record plugin broker owner", &created.dir, error)
                },
            )?;
        }
        Ok(created)
    }

    pub(crate) fn socket_path(&self) -> &Path {
        &self.socket
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Remove the socket, the owner file and the directory. Anything else
    /// found inside is left in place and reported.
    pub(crate) fn remove(&self) -> io::Result<()> {
        remove_run_dir(&self.dir)
    }
}

/// Why a sweep left a run directory in place.
#[derive(Debug)]
enum Kept {
    /// No owner record yet: the directory is being created right now.
    NoOwnerRecord,
    /// The owner record is not a regular file of this user holding exactly
    /// `<pid> <starttime>` and a newline.
    BadOwnerRecord,
    /// Whether the recorded owner still runs could not be established.
    OwnerUnknown { pid: u32 },
    /// The owner is gone, but the directory or something in it is not what
    /// Orbit creates.
    NotOurs,
    /// The owner is gone and removing the directory failed.
    Failed(io::Error),
}

/// One of the two names Orbit creates in a run directory.
#[derive(Clone, Copy)]
enum Name {
    Owner,
    Socket,
}

/// Remove run directories whose owning host process is gone.
///
/// A host that exits normally removes its own directory. One that was killed
/// (a cancelled run's worker receives SIGTERM, then SIGKILL) cannot, so the
/// canceller and every later broker start sweep here.
///
/// A directory is removed only when its owner is confirmed gone: its `owner`
/// file is a regular file of this user holding exactly `<pid> <starttime>`
/// and a newline, the kernel has no process with that pid or the pid now
/// names a process with another start time, and the directory is this
/// user's and holds nothing but this user's socket and owner file. Anything
/// short of that is left untouched: a directory with no owner record is
/// being created right now, and one whose owner could not be described may
/// belong to a run that is still serving.
pub fn sweep_orphaned(global_root: &Path) {
    let Ok(root) = trusted_global_root(global_root) else {
        return;
    };
    let broker_root = root.join(BROKER_DIR);
    let is_real_dir = fs::symlink_metadata(root.join("state"))
        .is_ok_and(|metadata| metadata.is_dir())
        && fs::symlink_metadata(&broker_root).is_ok_and(|metadata| metadata.is_dir());
    if is_real_dir {
        sweep_orphaned_in(&broker_root);
    }
}

fn sweep_orphaned_in(broker_root: &Path) {
    let Ok(entries) = fs::read_dir(broker_root) else {
        return;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        // A link or a file beside the run directories is not one of them.
        let Ok(metadata) = fs::symlink_metadata(&dir) else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        match sweep_one(&dir, &metadata) {
            Ok(_) | Err(Kept::NoOwnerRecord) => {}
            Err(Kept::OwnerUnknown { pid }) => tracing::debug!(
                target: "orbit.plugin_broker",
                dir = %dir.display(),
                owner_pid = pid,
                "kept a plugin broker directory whose owner could not be described"
            ),
            Err(Kept::Failed(error)) => tracing::warn!(
                target: "orbit.plugin_broker",
                dir = %dir.display(),
                error = %error,
                "could not remove an orphaned plugin broker directory"
            ),
            Err(kept) => tracing::warn!(
                target: "orbit.plugin_broker",
                dir = %dir.display(),
                reason = ?kept,
                "kept a plugin broker directory the sweep could not prove orphaned"
            ),
        }
    }
}

/// Remove one run directory if its owner is confirmed gone: `Ok(true)` when
/// removed, `Ok(false)` when its owner runs, and why it was kept otherwise.
fn sweep_one(dir: &Path, metadata: &fs::Metadata) -> Result<bool, Kept> {
    let Some(owner) = read_owner(dir)? else {
        return Err(Kept::NoOwnerRecord);
    };
    match process_presence(owner.pid) {
        ProcessPresence::Running(running) if running == owner => return Ok(false),
        // Another process has the pid now: the owner itself has ended.
        ProcessPresence::Gone | ProcessPresence::Running(_) => {}
        ProcessPresence::Unknown => return Err(Kept::OwnerUnknown { pid: owner.pid }),
    }
    // Look at everything before anything is unlinked, so a directory that
    // cannot be removed whole keeps its owner record and is reported again.
    if metadata.uid() != effective_uid() {
        return Err(Kept::NotOurs);
    }
    for entry in fs::read_dir(dir).map_err(Kept::Failed)? {
        let entry = entry.map_err(Kept::Failed)?;
        let name = match entry.file_name().to_str() {
            Some(OWNER_NAME) => Name::Owner,
            Some(SOCKET_NAME) => Name::Socket,
            _ => return Err(Kept::NotOurs),
        };
        if !is_own(
            &fs::symlink_metadata(entry.path()).map_err(Kept::Failed)?,
            name,
        ) {
            return Err(Kept::NotOurs);
        }
    }
    remove_run_dir(dir).map_err(Kept::Failed)?;
    Ok(true)
}

/// Whether `metadata` is what Orbit creates under `name`: this user's, and a
/// regular file or a socket. Never a link.
fn is_own(metadata: &fs::Metadata, name: Name) -> bool {
    let kind = metadata.file_type();
    metadata.uid() == effective_uid()
        && match name {
            Name::Owner => kind.is_file(),
            Name::Socket => kind.is_socket(),
        }
}

fn effective_uid() -> u32 {
    // Safety: `geteuid` is a pure query of the calling process.
    unsafe { libc::geteuid() }
}

fn owner_record(owner: ProcessStartKey) -> String {
    format!("{} {}\n", owner.pid, owner.starttime)
}

/// The owner record of a run directory: `Ok(None)` when there is none, and
/// `Err` when what is there is not a record Orbit wrote.
fn read_owner(dir: &Path) -> Result<Option<ProcessStartKey>, Kept> {
    let path = dir.join(OWNER_NAME);
    let file = match open_read_only_no_follow(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Kept::BadOwnerRecord),
    };
    let metadata = file.metadata().map_err(|_| Kept::BadOwnerRecord)?;
    if !is_own(&metadata, Name::Owner) {
        return Err(Kept::BadOwnerRecord);
    }
    const MAX_OWNER_BYTES: u64 = 32; // u32 PID, u64 start time, space and newline
    let mut text = String::new();
    file.take(MAX_OWNER_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|_| Kept::BadOwnerRecord)?;
    if text.len() as u64 > MAX_OWNER_BYTES {
        return Err(Kept::BadOwnerRecord);
    }
    let mut fields = text.split(' ');
    let owner = fields
        .next()
        .and_then(|pid| pid.parse().ok())
        .zip(
            fields
                .next()
                .and_then(|starttime| starttime.strip_suffix('\n'))
                .and_then(|starttime| starttime.parse().ok()),
        )
        .map(|(pid, starttime)| ProcessStartKey { pid, starttime });
    // Written back, the record must be the bytes that were read: no sign, no
    // padding, no field after the start time.
    match owner {
        Some(owner) if owner_record(owner) == text => Ok(Some(owner)),
        _ => Err(Kept::BadOwnerRecord),
    }
}

/// Remove the socket, the owner file and the directory. A name that is not
/// what Orbit creates is left in place, and the directory with it.
fn remove_run_dir(dir: &Path) -> io::Result<()> {
    remove_own(&dir.join(SOCKET_NAME), Name::Socket)?;
    remove_own(&dir.join(OWNER_NAME), Name::Owner)?;
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Unlink one of Orbit's names, unless what is there is not Orbit's: that is
/// left in place, and is an error.
fn remove_own(path: &Path, name: Name) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !is_own(&metadata, name) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("`{}` is not a file Orbit created", path.display()),
        ));
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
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
    use orbit_common::fs::io::PrivateDirError;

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

/// Refuse a socket path that does not fit `sockaddr_un.sun_path` with its
/// terminating NUL (107 bytes on Linux, 103 on macOS).
fn check_socket_path_length(socket: &Path) -> Result<(), OrbitError> {
    use std::os::unix::ffi::OsStrExt;

    // SAFETY: `sockaddr_un` is plain data; all-zero is a valid value.
    let address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let limit = address.sun_path.len() - 1;
    let length = socket.as_os_str().as_bytes().len();
    if length > limit {
        return Err(OrbitError::InvalidInput(format!(
            "plugin broker socket path `{}` is {length} bytes; sun_path allows {limit}. \
             Use a shorter global root; the broker never moves its socket to a temporary \
             directory",
            socket.display()
        )));
    }
    Ok(())
}

fn random_token() -> Result<String, OrbitError> {
    token::random_hex(8)
}

fn path_error(action: &str, path: &Path, error: io::Error) -> OrbitError {
    OrbitError::Execution(format!("{action} `{}`: {error}", path.display()))
}
