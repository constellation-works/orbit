//! Host-forwarded writes use SSH stream-local forwarding between private
//! sockets. Neither end exposes the attribution channel on a TCP listener.

use orbit_common::fs::io::create_private_dir;
use orbit_common::security::token::random_hex;
use orbit_common::{EnvSnapshot, OrbitError};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

use crate::press_binding::{prepare_dir, press_dir};

/// Suffix between a Unix home directory and its owner-only runtime directory.
const RUN_SUBPATH: &str = "/.orbit/run/";

/// Compact per-socket directory prefix inside `~/.orbit/run`, keeping
/// `<home>/.orbit/run/fw-<8 hex>/s` compact.
const SOCKET_SUBDIR_PREFIX: &str = "fw-";

/// Random bytes (rendered as 8 lowercase hex digits) per socket directory.
const SOCKET_ID_BYTES: usize = 4;

const SOCKET_FILE_NAME: &str = "s";

const SOCKET_SUFFIX: &str = "/s";

pub(crate) struct PrivateSocketDirectory(PathBuf);

impl PrivateSocketDirectory {
    fn create(env: &EnvSnapshot) -> Result<Self, OrbitError> {
        let run = press_dir(env)?;
        let candidate = run
            .join(format!(
                "{SOCKET_SUBDIR_PREFIX}{}",
                "0".repeat(SOCKET_ID_BYTES * 2)
            ))
            .join(SOCKET_FILE_NAME);
        check_socket_length(&candidate)?;
        prepare_dir(&run)?;
        let mut last_error = None;
        for _ in 0..8 {
            let dir = run.join(format!(
                "{SOCKET_SUBDIR_PREFIX}{}",
                random_hex(SOCKET_ID_BYTES)?
            ));
            match create_private_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    last_error = Some(error);
                }
                Err(error) => {
                    return Err(OrbitError::Io(format!(
                        "create private dashboard forward directory: {error}"
                    )));
                }
            }
        }
        Err(OrbitError::Io(format!(
            "create private dashboard forward directory: {}",
            last_error.map_or_else(String::new, |error| error.to_string())
        )))
    }

    fn socket(&self) -> PathBuf {
        self.0.join(SOCKET_FILE_NAME)
    }
}

impl Drop for PrivateSocketDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.socket());
        let _ = std::fs::remove_dir(&self.0);
    }
}

/// The mode on the directory protects the endpoint even on systems that
/// ignore Unix socket file permissions. Check the kernel peer identity too.
pub(crate) struct OwnerListener(pub(crate) tokio::net::UnixListener);

impl axum::serve::Listener for OwnerListener {
    type Io = UnixStream;

    type Addr = tokio::net::unix::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        // SAFETY: geteuid reads this process's effective user ID.
        let owner = unsafe { libc::geteuid() };
        loop {
            let (stream, address) = axum::serve::Listener::accept(&mut self.0).await;
            if stream.peer_cred().is_ok_and(|peer| peer.uid() == owner) {
                return (stream, address);
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

/// Owns the SSH process and local private endpoint for the HTTP connection.
pub(crate) struct WriteTunnel {
    ssh: Child,
    _directory: PrivateSocketDirectory,
}

impl Drop for WriteTunnel {
    fn drop(&mut self) {
        // Also enabled on the child as a backstop for cancellation/runtime
        // shutdown. Tokio reaps dropped children on its process driver.
        let _ = self.ssh.start_kill();
    }
}

// A pathname socket needs a trailing NUL in the platform's sun_path buffer.
fn check_socket_length(path: &Path) -> Result<(), OrbitError> {
    // SAFETY: an all-zero sockaddr_un is a valid uninitialized address buffer.
    let address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let capacity = address.sun_path.len();
    let length = path.as_os_str().as_bytes().len();
    if length >= capacity {
        return Err(OrbitError::InvalidInput(format!(
            "private dashboard forward socket path is too long ({length} bytes; maximum {}); restart the dashboard with HOME set to a shorter absolute path containing its Orbit state",
            capacity - 1
        )));
    }
    Ok(())
}

pub(crate) fn bind(
    env: &EnvSnapshot,
) -> Result<(UnixListener, PrivateSocketDirectory, String), OrbitError> {
    let dir = PrivateSocketDirectory::create(env)?;
    let path = dir.socket();
    let rendered = path
        .to_str()
        .filter(|rendered| valid_path(rendered))
        .map(str::to_owned)
        .ok_or_else(|| {
            OrbitError::InvalidInput(
                "private dashboard forward path cannot be forwarded over ssh".to_string(),
            )
        })?;
    let listener = UnixListener::bind(&path)
        .and_then(|listener| {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            listener.set_nonblocking(true)?;
            Ok(listener)
        })
        .map_err(|error| OrbitError::Io(format!("bind private dashboard forward: {error}")))?;
    Ok((listener, dir, rendered))
}

/// Constrain a peer's advertised value to Orbit's `~/.orbit/run` socket
/// namespace and keep path traversal, SSH argument separators and percent
/// expansion out of `-L`.
pub(crate) fn valid_path(path: &str) -> bool {
    let Some((home, tail)) = path.rsplit_once(RUN_SUBPATH) else {
        return false;
    };
    if !valid_home_prefix(home) {
        return false;
    }
    tail.strip_prefix(SOCKET_SUBDIR_PREFIX)
        .and_then(|tail| tail.strip_suffix(SOCKET_SUFFIX))
        .is_some_and(|id| {
            id.len() == SOCKET_ID_BYTES * 2
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        })
}

pub(crate) async fn connect(
    env: &EnvSnapshot,
    program: &str,
    ssh_host: &str,
    options: &[String],
    remote_path: &str,
) -> Result<(UnixStream, WriteTunnel), String> {
    if !valid_path(remote_path) {
        return Err("invalid private dashboard socket path".into());
    }
    let directory = PrivateSocketDirectory::create(env).map_err(|error| error.to_string())?;
    let local_path = directory.socket();
    let local_rendered = local_path
        .to_str()
        .filter(|rendered| valid_path(rendered))
        .ok_or_else(|| {
            "local private dashboard forward path cannot be forwarded over ssh".to_string()
        })?;
    let mut command = Command::new(program);
    command
        .args([
            "-N",
            "-T",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "ControlPath=none",
            "-o",
            "StreamLocalBindMask=0177",
            "-o",
            "ForwardAgent=no",
        ])
        .args(options)
        .arg("-L")
        .arg(format!("{local_rendered}:{remote_path}"))
        .args(["--", ssh_host])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let ssh = command
        .spawn()
        .map_err(|error| format!("start ssh: {error}"))?;
    let mut tunnel = WriteTunnel {
        ssh,
        _directory: directory,
    };
    let stream = wait_until_bound(&local_path, &mut tunnel.ssh).await?;
    Ok((stream, tunnel))
}

async fn wait_until_bound(path: &Path, ssh: &mut Child) -> Result<UnixStream, String> {
    loop {
        if let Some(status) = ssh
            .try_wait()
            .map_err(|error| format!("wait for ssh: {error}"))?
        {
            return Err(format!(
                "ssh exited before binding the private forward: {status}"
            ));
        }
        match UnixStream::connect(path).await {
            Ok(stream) => return Ok(stream),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) => {}
            Err(error) => return Err(error.to_string()),
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn valid_home_prefix(home: &str) -> bool {
    let Some(rest) = home.strip_prefix('/') else {
        return false;
    };
    !rest.is_empty()
        && !rest.ends_with('/')
        && rest
            .bytes()
            .all(|byte| !byte.is_ascii_control() && !matches!(byte, b':' | b'%'))
        && rest
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}
