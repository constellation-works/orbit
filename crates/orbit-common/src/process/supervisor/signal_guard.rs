//! Process-wide SIGINT/SIGTERM interception for supervised children.

use std::io::{self, Write};
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::OrbitError;

/// Slots for live child process groups. The signal handler walks this table
/// and therefore cannot take a mutex; empty is `0` (never a valid pgid here,
/// because only a verified group leader is ever registered).
const MAX_LIVE_PROCESS_GROUPS: usize = 256;

static HANDLER_INSTALL: OnceLock<Mutex<HandlerInstall>> = OnceLock::new();

/// Signal to re-raise after the last waiter restores the previous disposition.
/// Shared by every waiter, including those starting during termination.
/// Written only from the async-signal-safe handler; swapped to `0` on last drop.
static PENDING_FORWARD: AtomicI32 = AtomicI32::new(0);

static LIVE_PGIDS: [AtomicU32; MAX_LIVE_PROCESS_GROUPS] =
    [const { AtomicU32::new(0) }; MAX_LIVE_PROCESS_GROUPS];

struct HandlerInstall {
    refcount: usize,
    previous: Option<PreviousHandlers>,
}

struct PreviousHandlers {
    sigint: libc::sigaction,
    sigterm: libc::sigaction,
}

/// Process-wide SIGINT/SIGTERM intercept for the duration of one supervised
/// spawn and wait. Install is refcounted: the first live guard swaps in the handlers,
/// and the last drop restores the previous dispositions and re-raises the
/// captured signal so a long-running server's original handler (tokio
/// `ctrl_c` / SIGTERM, or SIG_DFL) still runs. The install mutex is held
/// only for that refcount/sigaction critical section — never across the
/// child's lifetime or across `raise` — so concurrent supervisors overlap.
/// A captured signal stays pending for every overlapping waiter, including
/// new waits, until the last drop clears and forwards it.
///
/// The handler fans the signal out with `killpg`, so a registered id must be
/// a process group this supervisor created — never a bare pid. A pid that is
/// not a live group leader (or is our own group) is not registered; the
/// waiter still learns of the signal through [`Self::take_signal`] and
/// terminates the child itself. Once the child is reaped the slot is released
/// eagerly ([`Self::release_process_group`]) so a reused pid cannot be
/// signalled by a later SIGINT/SIGTERM.
pub(super) struct SignalHandlerGuard {
    slot: Option<usize>,
}

impl SignalHandlerGuard {
    /// Install before spawning: a signal in the spawn/registration window
    /// stays pending until the child is registered and the waiter cleans up.
    pub(super) fn install() -> Result<Self, OrbitError> {
        acquire_handlers()?;
        Ok(Self { slot: None })
    }

    /// Register only a live group leader. The waiter's pending-signal check
    /// also covers signals whose handler ran before this slot was populated.
    pub(super) fn register_process_group(&mut self, child_pid: u32) {
        self.slot = if is_child_process_group_leader(child_pid) {
            register_pgid(child_pid)
        } else {
            None
        };
    }

    /// Stop fanning signals out to the child's group. Call as soon as the
    /// child is reaped: from then on its pid may be reused by an unrelated
    /// process group that the handler must not signal.
    pub(super) fn release_process_group(&mut self) {
        unregister_pgid(self.slot.take());
    }

    pub(super) fn take_signal(&self) -> Option<i32> {
        // Do not consume the pending signal: late waiters must interrupt too,
        // so they cannot defer forwarding until their normal completion.
        let signal = PENDING_FORWARD.load(Ordering::SeqCst);
        (signal != 0).then_some(signal)
    }
}

impl Drop for SignalHandlerGuard {
    fn drop(&mut self) {
        unregister_pgid(self.slot.take());
        release_handlers();
    }
}

enum PreviousDisposition {
    Default,
    Ignore,
    Custom,
}

pub(super) fn signal_message(signal: i32) -> String {
    format!("{}{}", super::INTERRUPTED_SIGNAL_NOTE, signal_name(signal))
}

fn signal_name(signal: i32) -> &'static str {
    match signal {
        libc::SIGINT => "SIGINT",
        libc::SIGTERM => "SIGTERM",
        libc::SIGKILL => "SIGKILL",
        _ => "UNKNOWN",
    }
}

fn acquire_handlers() -> Result<(), OrbitError> {
    let mut state = handler_install()
        .lock()
        .map_err(|_| OrbitError::Execution("signal handler lock poisoned".to_string()))?;

    if state.refcount == 0 {
        let sigint = install_signal_handler(libc::SIGINT)?;
        let sigterm = match install_signal_handler(libc::SIGTERM) {
            Ok(previous) => previous,
            Err(err) => {
                restore_signal_handler(libc::SIGINT, &sigint);
                return Err(err);
            }
        };
        state.previous = Some(PreviousHandlers { sigint, sigterm });
    }

    state.refcount = state
        .refcount
        .checked_add(1)
        .ok_or_else(|| OrbitError::Execution("signal handler refcount overflow".to_string()))?;
    Ok(())
}

fn release_handlers() {
    let pending_raise = {
        let Ok(mut state) = handler_install().lock() else {
            return;
        };
        if state.refcount == 0 {
            return;
        }
        state.refcount -= 1;
        if state.refcount > 0 {
            return;
        }
        let Some(previous) = state.previous.take() else {
            return;
        };
        restore_signal_handler(libc::SIGINT, &previous.sigint);
        restore_signal_handler(libc::SIGTERM, &previous.sigterm);
        let pending = PENDING_FORWARD.swap(0, Ordering::SeqCst);
        pending_forward_action(&previous, pending)
    };

    // Raise with the install mutex released: the previous handler (tokio's
    // pipe write, or SIG_DFL terminate) must not re-enter this lock.
    if let Some((signal, announce)) = pending_raise {
        if announce {
            announce_default_termination(signal);
        }
        // Safety: previous disposition is restored; `raise` delivers `signal`
        // to this process so the original handler or default action runs.
        let _ = unsafe { libc::raise(signal) };
    }
}

fn previous_disposition(action: &libc::sigaction) -> PreviousDisposition {
    // SIG_DFL and SIG_IGN are dispositions even when SA_SIGINFO is set.
    // macOS can retain that flag when exec resets a caught handler to SIG_DFL.
    if action.sa_sigaction == libc::SIG_IGN {
        PreviousDisposition::Ignore
    } else if action.sa_sigaction == libc::SIG_DFL {
        PreviousDisposition::Default
    } else {
        PreviousDisposition::Custom
    }
}

fn pending_forward_action(previous: &PreviousHandlers, pending: i32) -> Option<(i32, bool)> {
    if pending == 0 {
        return None;
    }
    let action = match pending {
        libc::SIGINT => &previous.sigint,
        libc::SIGTERM => &previous.sigterm,
        _ => return None,
    };
    match previous_disposition(action) {
        PreviousDisposition::Ignore => None,
        PreviousDisposition::Default => Some((pending, true)),
        PreviousDisposition::Custom => Some((pending, false)),
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "the supervisor must report termination before the default signal ends the process"
)]
fn announce_default_termination(signal: i32) {
    // SIG_DFL terminates this process, so the wait-result stderr annotation
    // never reaches the CLI. Write the same text to the process stderr first.
    let message = signal_message(signal);
    let mut stderr = io::stderr();
    let _ = stderr.write_all(message.as_bytes());
    let _ = stderr.write_all(b"\n");
    let _ = stderr.flush();
}

fn handler_install() -> &'static Mutex<HandlerInstall> {
    HANDLER_INSTALL.get_or_init(|| {
        Mutex::new(HandlerInstall {
            refcount: 0,
            previous: None,
        })
    })
}

/// A pid may be registered for `killpg` fan-out only while it is alive and
/// leads its own group (`getpgid(pid) == pid`) and that group is not ours.
/// Every Orbit spawn path creates the child with `process_group(0)`, so this
/// holds for a live child; it fails for a pid that was never a leader, for a
/// reaped child whose pid may already belong to someone else, and for a
/// group whose leader exited while members live on.
fn is_child_process_group_leader(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    let pid = pid as libc::pid_t;
    // Safety: `getpgid` and `getpgrp` only query process-table state.
    let (pgid, own_pgid) = unsafe { (libc::getpgid(pid), libc::getpgrp()) };
    pgid == pid && pgid != own_pgid
}

fn register_pgid(pgid: u32) -> Option<usize> {
    if pgid == 0 {
        return None;
    }
    for (index, slot) in LIVE_PGIDS.iter().enumerate() {
        if slot
            .compare_exchange(0, pgid, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return Some(index);
        }
    }
    None
}

fn unregister_pgid(slot: Option<usize>) {
    if let Some(index) = slot {
        LIVE_PGIDS[index].store(0, Ordering::SeqCst);
    }
}

/// This thread's `errno` cell, or null on Unix targets whose libc bindings
/// expose no errno accessor. The accessors are plain TLS pointer reads with
/// no locks or allocation, so calling this from a signal handler is safe.
fn thread_errno() -> *mut libc::c_int {
    #[cfg(any(
        target_os = "linux",
        target_os = "dragonfly",
        target_os = "emscripten",
        target_os = "hurd",
        target_os = "redox"
    ))]
    // SAFETY: libc returns this thread's errno storage.
    unsafe {
        libc::__errno_location()
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "tvos",
        target_os = "watchos",
        target_os = "visionos",
        target_os = "freebsd"
    ))]
    // SAFETY: libc returns this thread's errno storage.
    unsafe {
        libc::__error()
    }
    #[cfg(any(
        target_os = "android",
        target_os = "cygwin",
        target_os = "netbsd",
        target_os = "nuttx"
    ))]
    // SAFETY: libc returns this thread's errno storage.
    unsafe {
        libc::__errno()
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "dragonfly",
        target_os = "emscripten",
        target_os = "hurd",
        target_os = "redox",
        target_os = "macos",
        target_os = "ios",
        target_os = "tvos",
        target_os = "watchos",
        target_os = "visionos",
        target_os = "freebsd",
        target_os = "android",
        target_os = "cygwin",
        target_os = "netbsd",
        target_os = "nuttx"
    )))]
    {
        std::ptr::null_mut()
    }
}

/// Read this thread's `errno` so a signal handler can restore it before
/// returning; `0` when the platform exposes no errno cell.
fn save_errno() -> libc::c_int {
    let errno = thread_errno();
    if errno.is_null() {
        0
    } else {
        // SAFETY: libc returns this thread's live errno cell.
        unsafe { *errno }
    }
}

/// Write back an `errno` captured by [`save_errno`]; no-op when null.
fn restore_errno(saved: libc::c_int) {
    let errno = thread_errno();
    if !errno.is_null() {
        // SAFETY: libc returns this thread's live errno cell.
        unsafe {
            *errno = saved;
        }
    }
}

unsafe extern "C" fn termination_signal_handler(signal: libc::c_int) {
    // Preserve the interrupted thread's `errno` across the fan-out below:
    // `getpgid`/`killpg` fail with `ESRCH` for a group that already exited,
    // and clobbering the cell would make the interrupted thread observe
    // `ESRCH` instead of its own error via `last_os_error()`.
    let saved_errno = save_errno();
    PENDING_FORWARD.store(signal, Ordering::SeqCst);
    // Safety: `getpgrp` is async-signal-safe.
    let own_pgid = unsafe { libc::getpgrp() };
    for slot in &LIVE_PGIDS {
        let pgid = slot.load(Ordering::Relaxed) as libc::pid_t;
        if pgid == 0 || pgid == own_pgid {
            continue;
        }
        // Re-validate at delivery time: the slot was a live child group when
        // it was registered, but a reap that raced this handler frees the pid
        // for reuse. Only a pid that still leads its own group is signalled,
        // and never our own group (that would signal this process and every
        // sibling sharing its group).
        //
        // Safety: `getpgid` is a bare process-table query with no locks or
        // allocation on Linux and macOS, so it is safe from a handler even
        // though POSIX only lists `getpgrp`. `killpg` is async-signal-safe;
        // a group that exits between the check and the call yields `ESRCH`,
        // which is ignored.
        unsafe {
            if libc::getpgid(pgid) != pgid {
                continue;
            }
            libc::killpg(pgid, signal);
        }
    }
    restore_errno(saved_errno);
}

fn install_signal_handler(signal: libc::c_int) -> Result<libc::sigaction, OrbitError> {
    // Safety: sigaction installs a process signal handler. The handler only
    // stores atomics and queries/signals process groups (`getpgrp`,
    // `getpgid`, `killpg`), all safe to call from a handler.
    unsafe {
        let mut new_action: libc::sigaction = std::mem::zeroed();
        new_action.sa_sigaction = termination_signal_handler as *const () as usize;
        new_action.sa_flags = 0;
        libc::sigemptyset(&mut new_action.sa_mask);
        libc::sigaddset(&mut new_action.sa_mask, libc::SIGINT);
        libc::sigaddset(&mut new_action.sa_mask, libc::SIGTERM);

        let mut old_action: libc::sigaction = std::mem::zeroed();
        if libc::sigaction(signal, &new_action, &mut old_action) != 0 {
            return Err(OrbitError::Execution(format!(
                "failed to install signal handler for {}: {}",
                signal_name(signal),
                std::io::Error::last_os_error()
            )));
        }

        Ok(old_action)
    }
}

fn restore_signal_handler(signal: libc::c_int, previous: &libc::sigaction) {
    // Safety: restores the exact handler previously returned by sigaction.
    unsafe {
        libc::sigaction(signal, previous, std::ptr::null_mut());
    }
}
