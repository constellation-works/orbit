//! Bounded header reads through the connection's SQLite-owned file handle.

use rusqlite::{Connection, ffi};
use std::path::Path;

use super::errors::sqlite_operation_error;
use crate::OrbitError;

const DATABASE_MAGIC: &[u8] = b"SQLite format 3\0";

const DATABASE_HEADER_BYTES: usize = 20;

const WAL_FILE_FORMAT: u8 = 2;

/// Inspect a freshly opened, exclusively owned connection before any SQL runs.
///
/// Do not open a second ordinary file descriptor here: closing it could cancel
/// another connection's POSIX locks. SQLite retains ownership of this handle,
/// including its VFS's close coordination. No pager/schema read is requested.
pub(super) fn database_uses_wal(connection: &Connection, path: &Path) -> Result<bool, OrbitError> {
    let file = main_file(connection, path)?;
    // SAFETY: the pointer is borrowed from the live connection (see
    // `main_file`). A VFS without a readable main file is refused rather than
    // falling back to a pathname open.
    let read = unsafe { file.as_ref().and_then(|file| file.pMethods.as_ref()) }
        .and_then(|methods| methods.xRead)
        .ok_or_else(|| no_main_file_method(path, "readable"))?;
    let mut header = [0_u8; DATABASE_HEADER_BYTES];
    // SAFETY: xRead belongs to this live file; the buffer has exactly the
    // requested 20 writable bytes, and the nonnegative offset is zero.
    let status = unsafe { read(file, header.as_mut_ptr().cast(), 20, 0) };
    match status {
        // Preserve the previous short/truncated/non-SQLite header policy:
        // SQLite's first actual query supplies the database-format diagnosis.
        ffi::SQLITE_IOERR_SHORT_READ => Ok(false),
        ffi::SQLITE_OK => Ok(header.starts_with(DATABASE_MAGIC)
            && (header[18] == WAL_FILE_FORMAT || header[19] == WAL_FILE_FORMAT)),
        status => Err(header_error(path, status)),
    }
}

/// Take SQLite's own SHARED lock on the connection's main database file,
/// without starting a transaction. Returns `Ok(false)` while another
/// connection holds a conflicting lock, so the caller can retry.
///
/// A WAL database's last writer deletes the `-wal` and `-shm` on close only
/// after it wins the EXCLUSIVE lock on this file, which no SHARED holder
/// allows. Holding it therefore freezes the sidecar set an observation has
/// just inspected until the connection's own first read has opened it; without
/// it the writer can close in between and that read would recreate both files.
/// The lock is taken through the VFS handle, so SQLite's in-process lock
/// bookkeeping stays coherent, and the pager releases or retains it as usual.
pub(super) fn try_lock_shared(connection: &Connection, path: &Path) -> Result<bool, OrbitError> {
    let file = main_file(connection, path)?;
    // SAFETY: as in `database_uses_wal`; xLock belongs to this live file.
    let lock = unsafe { file.as_ref().and_then(|file| file.pMethods.as_ref()) }
        .and_then(|methods| methods.xLock)
        .ok_or_else(|| no_main_file_method(path, "lockable"))?;
    // SAFETY: `file` is the connection's live main-file handle, which this
    // thread exclusively drives; SHARED is a valid lock level for it.
    let status = unsafe { lock(file, ffi::SQLITE_LOCK_SHARED) };
    match status {
        ffi::SQLITE_OK => Ok(true),
        ffi::SQLITE_BUSY => Ok(false),
        status => Err(sqlite_status_error(
            path,
            "lock SQLite database for observation",
            status,
        )),
    }
}

/// The connection's SQLite-owned main-file handle.
fn main_file(connection: &Connection, path: &Path) -> Result<*mut ffi::sqlite3_file, OrbitError> {
    let mut file = std::ptr::null_mut::<ffi::sqlite3_file>();
    // SAFETY: the fresh connection remains alive and is not shared or running
    // statements/callbacks. FILE_POINTER writes one borrowed sqlite3_file pointer
    // into `file`; we neither detach nor close that SQLite-owned handle.
    let status = unsafe {
        ffi::sqlite3_file_control(
            connection.handle(),
            c"main".as_ptr(),
            ffi::SQLITE_FCNTL_FILE_POINTER,
            std::ptr::from_mut(&mut file).cast(),
        )
    };
    if status != ffi::SQLITE_OK {
        return Err(header_error(path, status));
    }
    Ok(file)
}

fn no_main_file_method(path: &Path, capability: &str) -> OrbitError {
    OrbitError::Store(format!(
        "cannot inspect SQLite database '{}': its VFS has no {capability} main-file handle",
        path.display()
    ))
}

fn header_error(path: &Path, status: i32) -> OrbitError {
    sqlite_status_error(path, "read SQLite-owned database header", status)
}

fn sqlite_status_error(path: &Path, action: &str, status: i32) -> OrbitError {
    sqlite_operation_error(
        Some(path),
        action,
        &rusqlite::Error::SqliteFailure(ffi::Error::new(status), None),
    )
}
