//! Starting a child whose process ID is recorded before it runs anything.

use std::io;
use std::process::{Child, Command};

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

#[cfg(unix)]
fn spawn_recorded(mut command: Command, record: RecordChild<'_>) -> io::Result<Child> {
    use std::io::{Read as _, Write as _};
    use std::os::fd::AsRawFd as _;
    use std::os::unix::process::CommandExt as _;

    let (mut pid_reader, pid_writer) = io::pipe()?;
    let (go_reader, mut go_writer) = io::pipe()?;
    let (pid_in, pid_out) = (pid_reader.as_raw_fd(), pid_writer.as_raw_fd());
    let (go_in, go_out) = (go_reader.as_raw_fd(), go_writer.as_raw_fd());
    let parent = std::process::id();
    // SAFETY: the closure runs in the forked child and makes only
    // async-signal-safe calls on descriptors the child owns copies of.
    unsafe {
        command.pre_exec(move || {
            // The parent's ends: with a copy left open here, the child would
            // never see the parent close them.
            libc::close(pid_in);
            libc::close(go_out);
            hold_until_released(pid_out, go_in, parent)
        });
    }
    std::thread::scope(|scope| {
        let recorder =
            std::thread::Builder::new().spawn_scoped(scope, move || -> io::Result<()> {
                let mut pid = [0u8; 4];
                // No process ID: the child ended before this point, and the spawn
                // error says why.
                if pid_reader.read_exact(&mut pid).is_err() {
                    return Ok(());
                }
                record(u32::from_ne_bytes(pid))?;
                // A child that is gone by now needs no release.
                let _ = go_writer.write_all(&[1]);
                Ok(())
            })?;
        // This thread forks: Linux ties a parent-death signal to the thread
        // that created the child.
        let spawned = command.spawn();
        drop((pid_writer, go_reader));
        let recorded = recorder
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("recording the child panicked")));
        // The child of a failed record has already exited without running.
        recorded.and(spawned)
    })
}

/// Tell the parent this child's process ID, then wait for its release. Fails
/// when the parent closes the pipe or is gone.
#[cfg(unix)]
fn hold_until_released(pid_out: i32, go_in: i32, parent: u32) -> io::Result<()> {
    /// How soon the child notices a dead parent whose pipe end another held
    /// child still has open.
    const PARENT_CHECK_MS: i32 = 100;

    // SAFETY: plain system calls on this process's own descriptors and buffers.
    unsafe {
        let pid = libc::getpid().to_ne_bytes();
        if libc::write(pid_out, pid.as_ptr().cast(), pid.len()) != pid.len() as isize {
            return Err(io::Error::last_os_error());
        }
        loop {
            let mut ready = libc::pollfd {
                fd: go_in,
                events: libc::POLLIN,
                revents: 0,
            };
            if libc::poll(&mut ready, 1, PARENT_CHECK_MS) > 0 {
                let mut go = 0u8;
                return match libc::read(go_in, (&raw mut go).cast(), 1) {
                    1 => Ok(()),
                    _ => Err(io::Error::from_raw_os_error(libc::ECANCELED)),
                };
            }
            if libc::getppid() as u32 != parent {
                return Err(io::Error::from_raw_os_error(libc::ECANCELED));
            }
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
