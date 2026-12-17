//! Telling a failure caused by running out of file descriptors from any other.
//!
//! The cause seldom survives as a typed error: every layer between the failed
//! open and the caller wraps it in prose, and SQLite drops the errno from a
//! refused open altogether. Surfaces that turn such a failure into a short
//! plain reason ask here, so they agree on what counts as one.

/// A short plain reason for a check that could not run because the process
/// ran out of file descriptors. It names the condition and the remedy, not
/// the read that failed.
pub const SHORTAGE_REASON: &str = "too many files are open; retry in a moment";

/// Whether `message` reports that this process or the system ran out of file
/// descriptors (`EMFILE`, `ENFILE`), or reports a refused database open while
/// the process has none to spare right now.
pub fn exhausted_in(message: &str) -> bool {
    message.contains("Too many open files")
        || message.contains("os error 24")
        || message.contains("os error 23")
        || (message.contains("unable to open database file") && exhausted_now())
}

/// Whether this process cannot open a descriptor right now. SQLite reports a
/// refused open as `unable to open database file` and drops the errno, so
/// asking the process is the only way to tell an exhausted descriptor table
/// from a missing or unreadable database.
#[cfg(unix)]
pub fn exhausted_now() -> bool {
    std::fs::File::open("/dev/null")
        .is_err_and(|error| matches!(error.raw_os_error(), Some(libc::EMFILE | libc::ENFILE)))
}

/// Whether this process cannot open a descriptor right now; never known off
/// Unix.
#[cfg(not(unix))]
pub fn exhausted_now() -> bool {
    false
}
