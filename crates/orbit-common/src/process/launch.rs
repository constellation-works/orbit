//! Starting a child whose process ID is recorded before it runs anything.

use std::io;
use std::process::{Child, Command};

/// Stands for the process ID of a child that ended before it could write one.
#[cfg(unix)]
const NO_CHILD: u32 = 0;

/// Writes down the process ID of a child that has not run anything yet.
pub type RecordChild<'a> = &'a (dyn Fn(u32) -> io::Result<()> + Sync);

/// How a caller-built [`Command`] is started.
#[derive(Clone, Copy, Default)]
pub struct Launch<'a> {
    record: Option<RecordChild<'a>>,
}

impl<'a> Launch<'a> {
    /// Start the child with nothing recorded.
    pub fn plain() -> Self {
        Self::default()
    }

    /// Hold the child before it executes its program until `record` returned.
    ///
    /// `record` runs on a helper thread. When it fails, the child exits and
    /// the start returns its error. When this process dies first, the child
    /// exits by itself: no unrecorded child ever runs its program.
    ///
    /// Until then the child holds a copy of every descriptor this process has
    /// open, so a slow `record` also delays whoever waits for one of its file
    /// locks, and the end of a start made at the same time.
    pub fn recorded(record: RecordChild<'a>) -> Self {
        Self {
            record: Some(record),
        }
    }

    /// Start `command`. It is taken by value because holding the child adds a
    /// step to the command that is good for one start.
    ///
    /// # Errors
    /// Returns the spawn error, or the error of the record.
    pub fn spawn(self, mut command: Command) -> io::Result<Child> {
        match self.record {
            None => command.spawn(),
            Some(record) => spawn_recorded(command, record),
        }
    }
}

impl std::fmt::Debug for Launch<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Launch")
            .field("recorded", &self.record.is_some())
            .finish()
    }
}

/// The parent's end of a held child: one byte that tells it to run its program
/// or to exit.
///
/// The answer is always written. Closing the pipe would not do: a child that
/// another thread forked in the meantime has a copy of this end and is held
/// itself, so two failed starts would wait for each other.
#[cfg(unix)]
struct Release {
    go: io::PipeWriter,
    answer: u8,
}

#[cfg(unix)]
impl Release {
    const REFUSE: u8 = 0;

    const RUN: u8 = 1;

    /// Refuses unless [`run`](Self::run) is called, on a panic too.
    fn new(go: io::PipeWriter) -> Self {
        Self {
            go,
            answer: Self::REFUSE,
        }
    }

    fn run(mut self) {
        self.answer = Self::RUN;
    }
}

#[cfg(unix)]
impl Drop for Release {
    fn drop(&mut self) {
        use std::io::Write as _;

        // A child that is gone by now needs no answer.
        let _ = self.go.write_all(&[self.answer]);
    }
}

#[cfg(unix)]
fn spawn_recorded(mut command: Command, record: RecordChild<'_>) -> io::Result<Child> {
    use std::io::{Read as _, Write as _};
    use std::os::fd::AsRawFd as _;
    use std::os::unix::process::CommandExt as _;

    let (pid_reader, mut pid_writer) = io::pipe()?;
    let (go_reader, go_writer) = io::pipe()?;
    let (pid_in, pid_out) = (pid_reader.as_raw_fd(), pid_writer.as_raw_fd());
    let (go_in, go_out) = (go_reader.as_raw_fd(), go_writer.as_raw_fd());
    let parent = std::process::id();
    // SAFETY: the closure runs in the forked child and makes only
    // async-signal-safe calls on descriptors the child owns copies of.
    unsafe {
        command.pre_exec(move || {
            // The parent's ends, of no use here.
            libc::close(pid_in);
            libc::close(go_out);
            hold_until_released(pid_out, go_in, parent)
        });
    }
    // Both pipes stay open here until both sides are done with them. Neither
    // side waits for one to close: another held child may have copies.
    std::thread::scope(|scope| {
        let mut pid_reader = &pid_reader;
        let recorder =
            std::thread::Builder::new().spawn_scoped(scope, move || -> io::Result<()> {
                let release = Release::new(go_writer);
                let mut pid = [0u8; 4];
                pid_reader.read_exact(&mut pid)?;
                let pid = u32::from_ne_bytes(pid);
                if pid == NO_CHILD {
                    return Ok(());
                }
                record(pid)?;
                release.run();
                Ok(())
            })?;
        // This thread forks: Linux ties a parent-death signal to the thread
        // that created the child.
        let spawned = command.spawn();
        // Read only if the child ended before it could name itself; the spawn
        // error then says why.
        let _ = pid_writer.write_all(&NO_CHILD.to_ne_bytes());
        let recorded = recorder
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("recording the child panicked")));
        // The child of a failed record has already exited without running.
        recorded.and(spawned)
    })
}

/// Tell the parent this child's process ID, then wait for its answer. Fails
/// unless that is [`Release::RUN`], and when the parent is gone.
#[cfg(unix)]
fn hold_until_released(pid_out: i32, go_in: i32, parent: u32) -> io::Result<()> {
    /// How soon the child notices a dead parent whose pipe end another held
    /// child still has open.
    const PARENT_CHECK_MS: i32 = 100;

    // SAFETY: plain system calls on this process's own descriptors and buffers.
    unsafe {
        let pid = libc::getpid().to_ne_bytes();
        // So few bytes are written whole or not at all.
        uninterrupted(|| libc::write(pid_out, pid.as_ptr().cast(), pid.len()))?;
        loop {
            let mut ready = libc::pollfd {
                fd: go_in,
                events: libc::POLLIN,
                revents: 0,
            };
            if uninterrupted(|| libc::poll(&mut ready, 1, PARENT_CHECK_MS) as isize)? > 0 {
                let mut go = Release::REFUSE;
                uninterrupted(|| libc::read(go_in, (&raw mut go).cast(), 1))?;
                if go == Release::RUN {
                    return Ok(());
                }
                return Err(io::Error::from_raw_os_error(libc::ECANCELED));
            }
            if libc::getppid() as u32 != parent {
                return Err(io::Error::from_raw_os_error(libc::ECANCELED));
            }
        }
    }
}

/// Repeat a system call for as long as a signal interrupts it.
#[cfg(unix)]
fn uninterrupted(mut call: impl FnMut() -> isize) -> io::Result<isize> {
    loop {
        let result = call();
        if result >= 0 {
            return Ok(result);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(not(unix))]
fn spawn_recorded(mut command: Command, record: RecordChild<'_>) -> io::Result<Child> {
    let mut child = command.spawn()?;
    if let Err(error) = record(child.id()) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok(child)
}
