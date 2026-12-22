//! Bounded retries for launching a freshly written executable.
//!
//! A test that copies an executable into a tempdir and immediately spawns it
//! races every other parallel test-process `fork()` in the suite: a sibling
//! spawn can briefly inherit a writable descriptor on *this* file across
//! `fork` before close-on-exec runs, and Linux rejects a concurrent exec of a
//! file that still looks open for writing with `ETXTBSY` (ORB-11340).
//! `retry_executable_busy` absorbs that bounded, load-dependent transient for
//! provider launches and test fixtures. Platforms that never report the
//! transient run the launch once.
//!
//! Always available so provider runtime code and integration tests in sibling
//! crates share one implementation without changing `orbit-common`'s feature
//! set.

use std::io;
use std::time::{Duration, Instant};

/// How long [`retry_executable_busy`] and [`retry_executable_busy_when`] keep
/// retrying before giving up.
const EXEC_BUSY_RETRY_WINDOW: Duration = Duration::from_secs(2);

/// Retry a launch while `is_busy` classifies its error as a transient
/// "executable busy" failure, for up to two seconds and pausing 25ms between
/// attempts. Any other success or error returns at once.
///
/// Use this when the spawn failure is wrapped in a wider error type; the plain
/// `io::Result` form is [`retry_executable_busy`].
pub fn retry_executable_busy_when<T, E>(
    mut operation: impl FnMut() -> Result<T, E>,
    is_busy: impl Fn(&E) -> bool,
) -> Result<T, E> {
    let deadline = Instant::now() + EXEC_BUSY_RETRY_WINDOW;
    loop {
        match operation() {
            Err(error) if is_busy(&error) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            result => return result,
        }
    }
}

/// Retry an executable launch while another process still has its writable
/// descriptor inherited across `fork`.
///
/// The descriptor is close-on-exec, but Linux can reject a concurrent exec
/// with `ETXTBSY` during that short pre-exec window. This is the same bounded
/// transient the production updater handles when it launches a newly written
/// binary; all other errors return immediately.
pub fn retry_executable_busy<T>(operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    retry_executable_busy_when(operation, |error| {
        error.kind() == io::ErrorKind::ExecutableFileBusy
    })
}
