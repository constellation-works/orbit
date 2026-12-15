//! A bounded runner for the isolated test child [STD-03 §R15, §R17–18].
//!
//! One path serves both routes: a plain child (stdout and stderr on pipes) and a
//! child with stdin and stderr on a pseudo-terminal. Output is drained while the
//! child is waited for, each stream keeps at most [`ChildLimits::output_limit`]
//! bytes, the wait and the drain share one deadline, and the child leads its own
//! process group that is killed and reaped on every exit path, including a
//! panic in the caller.

#![cfg_attr(
    all(test, unix),
    expect(
        clippy::arbitrary_source_item_ordering,
        reason = "the test module stays last (STD-12 R20); clippy's group order would move it up"
    )
)]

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
/// or `stop` is set. A read on a non-blocking descriptor never parks the thread,
/// so a terminal a descendant still holds open cannot outlast `stop`.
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
        while !stop.load(Ordering::SeqCst) {
            match stream.read(&mut buffer) {
                // A closed PTY slave reads as EIO on Linux and EOF elsewhere.
                Ok(0) => {
                    finished.store(true, Ordering::SeqCst);
                    break;
                }
                Ok(read) => {
                    capture.push(&buffer[..read]);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => std::thread::sleep(POLL),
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const SHORT: ChildLimits = ChildLimits {
        deadline: Duration::from_secs(2),
        output_limit: 1024,
    };

    const QUICK: ChildLimits = ChildLimits {
        deadline: Duration::from_millis(500),
        ..SHORT
    };

    fn sh(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    /// Whether `pid` is gone: no such process, or only a zombie awaiting its
    /// reaper.
    fn process_gone(pid: u32) -> bool {
        let pid = libc::pid_t::try_from(pid).expect("pid fits");
        // SAFETY: signal 0 only probes for the process.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        }
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit(')')
                .next()
                .is_some_and(|rest| rest.trim_start().starts_with('Z'))
        })
    }

    /// The pid the child printed for its background descendant, once it is gone.
    fn assert_descendant_swept(failure: &ChildFailure) {
        let pid: u32 = String::from_utf8_lossy(&failure.stdout)
            .trim()
            .parse()
            .unwrap_or_else(|_| panic!("the child prints its descendant's pid:\n{failure}"));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !process_gone(pid) {
            assert!(
                std::time::Instant::now() < deadline,
                "descendant {pid} survived the failed run"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Both routes return the exit status and both streams, and keep at most
    /// the limit per stream, marked, without blocking a child that writes more.
    #[test]
    fn both_routes_return_status_and_capped_output() {
        for terminal in [false, true] {
            let output = run_bounded(
                &mut sh("test -t 2 && echo tty >&2; echo out; exit 3"),
                terminal,
                SHORT,
            )
            .expect("child finishes");
            assert_eq!(output.status.code(), Some(3), "terminal={terminal}");
            assert_eq!(output.stdout, b"out\n", "terminal={terminal}");
            assert_eq!(
                String::from_utf8_lossy(&output.stderr).contains("tty"),
                terminal,
                "only the terminal route gives the child a terminal"
            );

            let flood = "head -c 200000 /dev/zero | tr '\\0' x; \
                         head -c 200000 /dev/zero | tr '\\0' y >&2";
            let output = run_bounded(&mut sh(flood), terminal, SHORT).expect("noisy child ends");
            for stream in [&output.stdout, &output.stderr] {
                assert!(is_truncated(stream), "terminal={terminal}: marked");
                assert!(
                    stream.len() <= SHORT.output_limit + OUTPUT_TRUNCATED_MARKER.len(),
                    "terminal={terminal}: {} bytes kept",
                    stream.len()
                );
            }
        }
    }

    /// A stalled child, then one that exits but leaves a descendant holding the
    /// pipe or terminal: each fails at the deadline with what it printed, and
    /// the whole group is killed and reaped.
    #[test]
    fn stalled_or_retained_streams_fail_at_the_deadline_and_sweep_the_group() {
        let started = std::time::Instant::now();
        let stalled = run_bounded(
            &mut sh("sleep 600 & echo $!; echo seen >&2; wait"),
            false,
            QUICK,
        )
        .expect_err("a stalled child must fail");
        assert!(stalled.reason.contains("still running"), "{stalled}");
        assert!(String::from_utf8_lossy(&stalled.stderr).contains("seen"));
        assert_descendant_swept(&stalled);

        // The shell exits; the background sleep keeps the stream open.
        for terminal in [false, true] {
            let retained = run_bounded(&mut sh("sleep 600 & echo $!; exit 0"), terminal, QUICK)
                .expect_err("a retained stream must fail");
            assert!(
                retained.reason.contains("did not reach end-of-file"),
                "terminal={terminal}: {retained}"
            );
            assert_descendant_swept(&retained);
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "bounded by the deadline, not by the descendants"
        );
    }
}
