//! A bounded runner for the isolated test child [STD-03 §R15, §R17–18].
//!
//! One path serves both routes: a plain child (stdout and stderr on pipes) and a
//! child with stdin and stderr on a pseudo-terminal. Output is drained while the
//! child is waited for, each stream keeps at most [`ChildLimits::output_limit`]
//! bytes, the wait and the drain share one deadline, and the child leads its own
//! process group that is killed and reaped on every exit path, including a
//! panic in the caller.

use orbit_common::process::CapturedOutput;
#[cfg(unix)]
use orbit_common::process::OwnedChild;
use orbit_common::process::output_capture::OUTPUT_TRUNCATED_MARKER;
use std::fmt;
use std::process::Command;
use std::time::Duration;

/// Serializes PTY creation against child spawns in this process.
#[cfg(unix)]
static SPAWN_WINDOW: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(unix)]
const POLL: Duration = Duration::from_millis(10);

/// How long one isolated child may run, and how much of each stream is kept.
#[derive(Clone, Copy, Debug)]
pub(super) struct ChildLimits {
    /// Covers the child's exit and the end of both output streams.
    pub(super) deadline: Duration,
    /// Bytes retained per stream; later bytes are read and discarded.
    pub(super) output_limit: usize,
}

impl ChildLimits {
    /// The limits an isolated test child runs under: the repository's hang
    /// guard for a re-executed child, and a quarter-megabyte per stream.
    pub(super) const ISOLATED: Self = Self {
        deadline: orbit_common::test_env::CHILD_TEST_DEADLINE,
        output_limit: 256 * 1024,
    };
}

/// Why a bounded run produced no exit status, with what the child had printed.
#[derive(Debug)]
pub(super) struct ChildFailure {
    pub(super) reason: String,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

impl fmt::Display for ChildFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.reason,
            String::from_utf8_lossy(&self.stdout),
            String::from_utf8_lossy(&self.stderr)
        )
    }
}

/// Stops the drain threads when the runner unwinds or returns.
#[cfg(unix)]
struct StopOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);

#[cfg(unix)]
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// One output stream read on its own thread.
#[cfg(unix)]
struct Drain {
    /// Set once the stream reached end-of-file or failed.
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: std::thread::JoinHandle<Vec<u8>>,
}

#[cfg(unix)]
impl Drain {
    fn finish(self) -> Vec<u8> {
        self.thread.join().unwrap_or_default()
    }
}

/// Whether `stream` lost bytes to the retention limit.
pub(super) fn is_truncated(stream: &[u8]) -> bool {
    stream.ends_with(OUTPUT_TRUNCATED_MARKER)
}

/// Run `command` to completion within `limits`.
///
/// With `terminal`, the child's stdin and stderr are the slave of a fresh
/// pseudo-terminal, so it looks like a person at a terminal, and its stderr is
/// what the master side reads. Stdout stays a pipe either way.
///
/// # Errors
///
/// A [`ChildFailure`] when the child cannot start, when it or either output
/// stream is still open at the deadline (a stalled child, or a descendant that
/// retains the pipe or terminal), or when waiting fails. The child's process
/// group is killed and reaped before this returns.
#[cfg(unix)]
pub(super) fn run_bounded(
    command: &mut Command,
    terminal: bool,
    limits: ChildLimits,
) -> Result<CapturedOutput, ChildFailure> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, PoisonError};
    use std::time::Instant;

    let fail = |reason: String| ChildFailure {
        reason,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let _stop_on_drop = StopOnDrop(Arc::clone(&stop));
    let mut master = None;
    command.stdout(Stdio::piped()).process_group(0);
    // `openpty` returns inheritable descriptors until `open_pty` marks them
    // close-on-exec. A concurrent run that forks inside that window would keep
    // the slave open forever, so PTY creation and spawning share one lock.
    let spawn_window = SPAWN_WINDOW.lock().unwrap_or_else(PoisonError::into_inner);
    if terminal {
        let (master_end, slave) = open_pty().map_err(&fail)?;
        let stdin = slave
            .try_clone()
            .map_err(|error| fail(format!("clone PTY slave: {error}")))?;
        command.stdin(stdin).stderr(slave);
        master = Some(master_end);
    } else {
        command.stdin(Stdio::null()).stderr(Stdio::piped());
    }
    let spawned = command.spawn();
    drop(spawn_window);
    // Close this side's slave handles, held by `command`, so the master side
    // reads end-of-file once the child and its descendants close theirs.
    command.stdin(Stdio::null()).stderr(Stdio::null());
    let mut child = OwnedChild::from_spawned(
        spawned.map_err(|error| fail(format!("spawn isolated child: {error}")))?,
    );
    let taken_stdout = child.child_mut().stdout.take();
    let taken_stderr = child.child_mut().stderr.take();
    let stdout = match taken_stdout {
        Some(pipe) => spawn_drain(pipe, limits.output_limit, &stop),
        None => return Err(fail("isolated child has no stdout pipe".to_string())),
    };
    let stderr = match (master, taken_stderr) {
        (Some(master), _) => spawn_drain(master, limits.output_limit, &stop),
        (None, Some(pipe)) => spawn_drain(pipe, limits.output_limit, &stop),
        (None, None) => return Err(fail("isolated child has no stderr stream".to_string())),
    };
    let (stdout, stderr) = match (stdout, stderr) {
        (Ok(stdout), Ok(stderr)) => (stdout, stderr),
        (Err(error), _) | (_, Err(error)) => return Err(fail(error)),
    };

    let started = Instant::now();
    let mut status = None;
    let outcome = loop {
        if status.is_none() {
            match child.child_mut().try_wait() {
                Ok(exited) => status = exited,
                Err(error) => break Err(format!("wait for isolated child: {error}")),
            }
        }
        let drained = stdout.done.load(Ordering::SeqCst) && stderr.done.load(Ordering::SeqCst);
        if status.is_some() && drained {
            break Ok(());
        }
        if started.elapsed() >= limits.deadline {
            break Err(match status {
                None => format!(
                    "isolated child still running after {:?}; killed",
                    limits.deadline
                ),
                Some(status) => format!(
                    "isolated child exited ({status}) but its output did not reach end-of-file \
                     within {:?}: a descendant retains the pipe or terminal; killed",
                    limits.deadline
                ),
            });
        }
        std::thread::sleep(POLL);
    };
    // Every exit path: kill the group, reap the leader, stop and join the drains.
    child.kill_and_reap();
    stop.store(true, Ordering::SeqCst);
    let stdout = stdout.finish();
    let stderr = stderr.finish();
    match (outcome, status) {
        (Ok(()), Some(status)) => Ok(CapturedOutput {
            status,
            stdout,
            stderr,
        }),
        (Ok(()), None) => Err(ChildFailure {
            reason: "isolated child ended without an exit status".to_string(),
            stdout,
            stderr,
        }),
        (Err(reason), _) => Err(ChildFailure {
            reason,
            stdout,
            stderr,
        }),
    }
}

/// Read `stream` without blocking, keeping at most `limit` bytes, until it ends
/// or `stop` is set. Waiting on `poll(2)` readiness wakes as soon as bytes
/// arrive (including small macOS PTY chunks) while waking every [`POLL`] to
/// observe `stop`, so a terminal a descendant still holds open cannot outlast
/// `stop`.
#[cfg(unix)]
fn spawn_drain<S>(
    mut stream: S,
    limit: usize,
    stop: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<Drain, String>
where
    S: std::io::Read + std::os::fd::AsFd + Send + 'static,
{
    use orbit_common::process::output_capture::BoundedOutputCapture;
    use std::io::ErrorKind;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    orbit_common::process::pipe::set_nonblocking(stream.as_fd())
        .map_err(|error| format!("make an output stream non-blocking: {error}"))?;
    let done = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(stop);
    let finished = Arc::clone(&done);
    let thread = std::thread::spawn(move || {
        let mut capture = BoundedOutputCapture::new(limit);
        let mut buffer = [0u8; 8192];
        let mut waited_ready = false;
        while !stop.load(Ordering::SeqCst) {
            match stream.read(&mut buffer) {
                // A closed PTY slave reads as EIO on Linux and EOF elsewhere.
                Ok(0) => {
                    finished.store(true, Ordering::SeqCst);
                    break;
                }
                Ok(read) => {
                    waited_ready = false;
                    capture.push(&buffer[..read]);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    if waited_ready {
                        // Guard against a kernel reporting readiness (e.g.
                        // POLLHUP without POLLIN) while read still returns
                        // EAGAIN, so the drain thread never hot-spins.
                        std::thread::sleep(POLL);
                    }
                    match wait_readable(stream.as_fd(), &stop) {
                        Ok(true) => waited_ready = true,
                        Ok(false) => break,
                        Err(_) => {
                            finished.store(true, Ordering::SeqCst);
                            break;
                        }
                    }
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => {
                    finished.store(true, Ordering::SeqCst);
                    break;
                }
            }
        }
        capture.into_bytes()
    });
    Ok(Drain { done, thread })
}

/// Wait until `fd` is readable (or reports hang-up or error), waking at most
/// every [`POLL`] to observe `stop`. Returns `Ok(true)` when the descriptor is
/// ready for a read attempt, `Ok(false)` when `stop` fired, or `Err` on a
/// non-interrupt `poll` failure.
#[cfg(unix)]
fn wait_readable(
    fd: std::os::fd::BorrowedFd<'_>,
    stop: &std::sync::atomic::AtomicBool,
) -> std::io::Result<bool> {
    use std::io::{Error, ErrorKind};
    use std::os::fd::AsRawFd;
    use std::sync::atomic::Ordering;

    let timeout_ms = libc::c_int::try_from(POLL.as_millis()).unwrap_or(10);
    while !stop.load(Ordering::SeqCst) {
        let mut poll_fd = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `poll_fd` points to one initialized `pollfd` for the live
        // descriptor borrowed by `fd`; `poll` waits at most `timeout_ms`
        // without mutating unrelated descriptors.
        let rc = unsafe { libc::poll(&mut poll_fd, 1, timeout_ms) };
        if rc > 0 {
            return Ok(true);
        }
        if rc == 0 {
            continue;
        }
        let error = Error::last_os_error();
        if error.kind() != ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(false)
}

/// Open a pseudo-terminal pair: `(master, slave)`.
#[cfg(unix)]
fn open_pty() -> Result<(std::fs::File, std::fs::File), String> {
    use std::os::fd::{AsRawFd, FromRawFd};

    let mut master_fd = -1;
    let mut slave_fd = -1;
    // SAFETY: openpty initializes both valid out-pointers on success; the
    // name, termios and window-size arguments may be null.
    let opened = unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if opened != 0 {
        return Err(format!("open PTY: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: openpty succeeded, so `master_fd` is an open descriptor no other
    // handle owns; this File takes sole ownership and closes it.
    let master = unsafe { std::fs::File::from_raw_fd(master_fd) };
    // SAFETY: openpty succeeded, so `slave_fd` is the distinct, open slave of
    // that pair that no other handle owns; this File takes sole ownership.
    let slave = unsafe { std::fs::File::from_raw_fd(slave_fd) };
    // `openpty` leaves both descriptors inheritable. Without close-on-exec, a
    // child another test spawns meanwhile would keep the slave open and the
    // master would never read end-of-file. The spawned child still receives
    // its own duplicates as stdin and stderr.
    for file in [&master, &slave] {
        // SAFETY: `file` owns an open descriptor; F_SETFD only sets its flags.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(format!(
                "mark PTY close-on-exec: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok((master, slave))
}

/// The non-Unix route: pipes only, bounded by the shared supervisor. A terminal
/// child is Unix-only.
#[cfg(not(unix))]
pub(super) fn run_bounded(
    command: &mut Command,
    terminal: bool,
    limits: ChildLimits,
) -> Result<CapturedOutput, ChildFailure> {
    assert!(!terminal, "terminal fixtures are unix-only");
    orbit_common::process::bounded::run_bounded_capped_complete_typed(
        command,
        limits.deadline,
        limits.output_limit,
    )
    .map_err(|error| ChildFailure {
        reason: match error {
            orbit_common::process::bounded::BoundedRunError::Spawn(error) => {
                format!("spawn isolated child: {error}")
            }
            orbit_common::process::bounded::BoundedRunError::Run(error) => error.to_string(),
        },
        stdout: Vec::new(),
        stderr: Vec::new(),
    })
}
