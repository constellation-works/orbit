//! Low-level child-process spawn. `cw-sandbox` maps each [`InheritedFd`] before `exec`; imports
//! `runner` and `orbit-common`.

use orbit_common::OrbitError;
use std::process::{Child, Command, Stdio};

use crate::runner::{EnvironmentMode, ExecRequest, StdinMode};

/// An already-open descriptor the parent hands a child at a fixed number.
///
/// This is how a credential reaches a child that must not be able to re-open
/// it by path: the mapping is applied between `fork` and `exec`, `dup2` clears
/// close-on-exec on the target, and every descendant that does not close the
/// number inherits it. A descendant that closes it holds nothing, which is the
/// point — identity travels on the descriptor, not on the environment or the
/// process tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InheritedFd {
    /// The parent's descriptor. The caller keeps it open until `spawn`
    /// returns; `exec` closes the parent's own copy in the child.
    pub source: i32,
    /// The number the child sees it at.
    pub target: i32,
}

/// `fds` as `cw-sandbox` maps them, each source duplicated so the command
/// holds its own handle on the object until it is dropped after the spawn.
#[cfg(unix)]
pub(crate) fn held_fds(fds: &[InheritedFd]) -> Result<Vec<cw_sandbox::fd::Inherited>, OrbitError> {
    use std::os::fd::BorrowedFd;

    fds.iter()
        .map(|fd| {
            if fd.source < 0 {
                return Err(OrbitError::InvalidInput(format!(
                    "inherited descriptor {} is not open",
                    fd.source
                )));
            }
            // SAFETY: the caller keeps `source` open until the spawn returns
            // ([`InheritedFd::source`]), and the borrow ends with this line.
            let source = unsafe { BorrowedFd::borrow_raw(fd.source) }.try_clone_to_owned();
            Ok(cw_sandbox::fd::Inherited {
                source: std::sync::Arc::new(source.map_err(|error| {
                    OrbitError::Io(format!(
                        "duplicate inherited descriptor {}: {error}",
                        fd.source
                    ))
                })?),
                target: fd.target,
            })
        })
        .collect()
}

/// Map `fds` into the child before `exec`. Pick targets above the standard
/// streams, which are already in place by then.
#[cfg(unix)]
pub(crate) fn attach_inherited_fds(
    command: &mut Command,
    fds: &[InheritedFd],
) -> Result<(), OrbitError> {
    cw_sandbox::fd::attach(command, &held_fds(fds)?);
    Ok(())
}

/// Descriptor inheritance is a Unix contract; nothing Orbit sandboxes runs
/// anywhere else.
#[cfg(not(unix))]
pub(crate) fn attach_inherited_fds(
    _command: &mut Command,
    _fds: &[InheritedFd],
) -> Result<(), OrbitError> {
    Ok(())
}

/// Build the child process description shared by every spawn path, so a
/// sandbox that confines the child cannot drift from the unconfined one.
pub(crate) fn command(req: &ExecRequest) -> Command {
    command_with_session(req, false)
}

fn command_with_session(req: &ExecRequest, detached: bool) -> Command {
    let mut command = Command::new(&req.program);
    command.args(&req.args).stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    if let Some(current_dir) = &req.current_dir {
        command.current_dir(current_dir);
    }

    // Make the child a process group leader (pgid = pid).  This lets us send
    // SIGKILL to the entire group after the child exits, ensuring that any
    // orphan subprocesses the agent spawned (which may have inherited the
    // stdout/stderr pipe write ends) are also killed.  Without this, those
    // orphans keep the pipes open and `wait_with_output` hangs indefinitely.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        if detached {
            // SAFETY: setsid is async-signal-safe and runs in the child before exec.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        } else {
            command.process_group(0);
        }
    }

    #[cfg(not(unix))]
    let _ = detached;

    if let EnvironmentMode::ClearAndSet(pairs) = &req.environment_mode {
        command.env_clear();
        command.envs(pairs.iter().cloned());
    }

    match req.stdin_mode {
        StdinMode::Inherit => {
            command.stdin(Stdio::inherit());
        }
        StdinMode::Null => {
            command.stdin(Stdio::null());
        }
        StdinMode::Bytes(_) => {
            command.stdin(Stdio::piped());
        }
    }

    command
}

pub(crate) fn spawn(req: &ExecRequest) -> Result<Child, OrbitError> {
    spawn_with_inherited_fds(req, &[])
}

/// Spawn `req` with no Orbit sandbox, handing the child `fds` at their fixed
/// numbers.
///
/// The unconfined counterpart of the sandboxed spawns: a plugin whose
/// manifest opted out of confinement still needs its callback credential, and
/// the credential must not depend on which boundary the host applied.
pub fn spawn_with_inherited_fds(
    req: &ExecRequest,
    fds: &[InheritedFd],
) -> Result<Child, OrbitError> {
    let mut command = command(req);
    attach_inherited_fds(&mut command, fds)?;
    command
        .spawn()
        .map_err(|e| OrbitError::Execution(format!("failed to spawn `{}`: {e}", req.program)))
}

/// Spawn a probe in its own session, retaining a process group for teardown.
pub(crate) fn spawn_probe(req: &ExecRequest) -> Result<Child, OrbitError> {
    command_with_session(req, true)
        .spawn()
        .map_err(|e| OrbitError::Execution(format!("failed to spawn `{}`: {e}", req.program)))
}
