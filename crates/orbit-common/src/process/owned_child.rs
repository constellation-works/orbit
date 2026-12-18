//! Ownership and safe teardown of a spawned process-group leader.

use std::io;
use std::process::{Child, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use super::identity::{KernelLiveness, probe_process_group_liveness};

const POLL_INTERVAL: Duration = Duration::from_millis(20);

#[cfg(unix)]
const GROUP_DRAIN_BUDGET: Duration = Duration::from_secs(1);

/// Own a child from spawn until its leader and remaining group are cleaned up.
///
/// Unless [`Self::mark_reaped`] was called, dropping this handle kills the
/// group, reaps the leader and waits at most one second for the group to drain.
/// On non-Unix platforms only the direct child is killed.
#[derive(Debug)]
pub struct OwnedChild {
    child: Child,
    reaped: bool,
}

impl OwnedChild {
    /// Adopt a spawned child. On Unix the caller must have spawned it as its
    /// own process-group leader, for example with `Command::process_group(0)`.
    pub fn from_spawned(child: Child) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    /// The leader's process ID.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Whether this handle's child has already been reaped or disarmed.
    pub fn is_reaped(&self) -> bool {
        self.reaped
    }

    /// Signal the owned group, unless cleanup was marked complete.
    ///
    /// Never signals the caller's group or a PID now belonging to another
    /// group. On non-Unix platforms this does nothing.
    ///
    /// # Errors
    /// Returns an OS signal error other than an already-absent group.
    pub fn signal_group(&self, signal: i32) -> io::Result<()> {
        if self.reaped {
            return Ok(());
        }
        Self::signal_spawned_group(self.pid(), signal)
    }

    /// Borrow the child for pipe setup or waiting. After reaping it, finish
    /// any descendant cleanup and call [`Self::mark_reaped`].
    pub fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    /// Poll whether the child has exited without blocking. When an exit status
    /// is observed, mark this handle reaped so subsequent cleanup never signals
    /// its former PID or process group.
    ///
    /// # Errors
    /// Returns an OS wait error from `Child::try_wait`.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.mark_reaped();
        }
        Ok(status)
    }

    /// Poll until the child exits or `timeout` passes, marking this handle
    /// reaped when an exit status is observed. See [`wait_child_exit`].
    ///
    /// # Errors
    /// Returns an OS wait error from `Child::try_wait`.
    pub fn wait_exit(
        &mut self,
        timeout: Duration,
        poll_interval: Duration,
    ) -> io::Result<Option<ExitStatus>> {
        let status = wait_child_exit(&mut self.child, timeout, poll_interval)?;
        if status.is_some() {
            self.mark_reaped();
        }
        Ok(status)
    }

    /// Send TERM, wait for the child and its original group for `grace`, then
    /// kill and reap. A child that leaves the group is still killed and reaped.
    ///
    /// # Errors
    /// Returns a child wait error; ownership remains armed on failure.
    pub fn terminate(&mut self, grace: Duration) -> io::Result<()> {
        self.terminate_with_signal(15, grace, POLL_INTERVAL)
    }

    /// Like [`Self::terminate`], with the caller's termination signal and poll
    /// interval. This preserves supervisors that forward INT or TERM.
    ///
    /// # Errors
    /// Returns a child wait error; ownership remains armed on failure.
    pub fn terminate_with_signal(
        &mut self,
        signal: i32,
        grace: Duration,
        poll_interval: Duration,
    ) -> io::Result<()> {
        if !self.reaped {
            terminate_child(&mut self.child, signal, grace, poll_interval)?;
            self.mark_reaped();
        }
        Ok(())
    }

    /// Kill the group, reap the leader, and wait a bounded time for the group.
    /// Cleanup errors are best effort, as they are on drop.
    pub fn kill_and_reap(&mut self) {
        if !self.reaped {
            kill_and_reap_child(&mut self.child);
            self.mark_reaped();
        }
    }

    /// Disarm cleanup after reaping the leader and cleaning up descendants.
    /// No subsequent operation on this handle signals its former PID.
    pub fn mark_reaped(&mut self) {
        self.reaped = true;
    }

    /// Signal a group known to have been led by a spawned child. This adapter
    /// also supports cleanup of descendants after their leader was reaped.
    /// Ownership-aware callers should prefer [`Self::signal_group`].
    ///
    /// # Errors
    /// Returns an OS signal error other than an already-absent group.
    pub fn signal_spawned_group(leader: u32, signal: i32) -> io::Result<()> {
        #[cfg(unix)]
        {
            let Some(leader) = libc::pid_t::try_from(leader).ok().filter(|pid| *pid > 1) else {
                return Ok(());
            };
            // SAFETY: these calls only query or signal process groups; they do
            // not dereference caller memory. Never target our own group or a
            // reused PID that no longer leads the spawned group.
            let own = unsafe { libc::getpgrp() };
            if leader == own {
                return Ok(());
            }
            let current = unsafe { libc::getpgid(leader) };
            if current > 1 && current != leader {
                return Ok(());
            }
            if unsafe { libc::killpg(leader, signal) } == -1 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error);
                }
            }
        }
        #[cfg(not(unix))]
        let _ = (leader, signal);
        Ok(())
    }
}

impl From<Child> for OwnedChild {
    fn from(child: Child) -> Self {
        Self::from_spawned(child)
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        self.kill_and_reap();
    }
}

/// Poll `child` for an exit status without sending any signal. Each round makes
/// a nonblocking `try_wait` check, then sleeps for `poll_interval` clamped to
/// the time left in `timeout`. A check always runs first, so a zero `timeout`
/// still reports an exit that has already happened. Returns `Ok(Some(status))`
/// once the child has exited and `Ok(None)` when `timeout` expires with no
/// observed exit. On `Ok(None)` the child keeps running; the caller owns any
/// teardown (kill, reap and group drain) its policy requires.
///
/// # Errors
/// Returns an OS wait error from `Child::try_wait`.
pub fn wait_child_exit(
    child: &mut Child,
    timeout: Duration,
    poll_interval: Duration,
) -> io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        thread::sleep(poll_interval.min(remaining));
    }
}

/// Kill the child's group and the child, reap it, then drain the group.
fn kill_and_reap_child(child: &mut Child) {
    let pid = child.id();
    let _ = OwnedChild::signal_spawned_group(pid, 9);
    let _ = child.kill();
    let _ = child.wait();
    #[cfg(unix)]
    drain_group(pid);
}

/// Signal the child's group, wait up to `grace` for the child and its group to
/// exit, then kill and reap.
fn terminate_child(
    child: &mut Child,
    signal: i32,
    grace: Duration,
    poll_interval: Duration,
) -> io::Result<()> {
    #[cfg(unix)]
    {
        let pid = child.id();
        let _ = OwnedChild::signal_spawned_group(pid, signal);
        let deadline = Instant::now() + grace;
        loop {
            // An empty original group does not imply the child exited:
            // it may have joined another group that we must not signal.
            if child.try_wait()?.is_some() && group_exited(pid) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(poll_interval);
        }
    }
    #[cfg(not(unix))]
    let _ = (signal, grace, poll_interval);
    kill_and_reap_child(child);
    Ok(())
}

#[cfg(unix)]
fn group_exited(pid: u32) -> bool {
    let pgid = libc::pid_t::try_from(pid).unwrap_or(0);
    probe_process_group_liveness(pgid) == KernelLiveness::Exited
}

#[cfg(unix)]
fn drain_group(pid: u32) {
    let deadline = Instant::now() + GROUP_DRAIN_BUDGET;
    while !group_exited(pid) {
        let _ = OwnedChild::signal_spawned_group(pid, 9);
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(POLL_INTERVAL);
    }
}
