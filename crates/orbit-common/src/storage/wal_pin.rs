//! Hold a database's WAL sidecars open for a sandboxed child.
//!
//! The type is always available. [`SqliteWalPin::pin`] keeps a connection
//! only in a build that includes SQLite; the Orbit binary does.

use std::path::Path;

use crate::OrbitError;

/// A live connection that keeps one WAL database's sidecars linked.
///
/// Linux and macOS plugin sandboxes bind the database, WAL, and shared-memory
/// files that exist when the child starts. Dropping the last connection can
/// unlink an empty sidecar and leave the grant on a stale inode. Holding this
/// value until the child exits keeps that file set in place. The connection
/// does not hold a transaction.
#[derive(Debug)]
pub struct SqliteWalPin {
    #[cfg(feature = "sqlite")]
    _lease: super::sqlite::WalFileSetLease,
}

impl SqliteWalPin {
    /// Open `path` in WAL mode and hold it until this value is dropped.
    ///
    /// Returns `Ok(None)` when this build has no SQLite, when `path` is
    /// missing or not a regular file, when the open is read-only, or when WAL
    /// mode cannot be selected. The caller then does not widen the sandbox.
    pub fn pin(path: &Path) -> Result<Option<Self>, OrbitError> {
        #[cfg(feature = "sqlite")]
        {
            Ok(super::sqlite::pin_wal_file_set(path)?.map(|lease| Self { _lease: lease }))
        }
        #[cfg(not(feature = "sqlite"))]
        {
            let _ = path;
            Ok(None)
        }
    }
}
