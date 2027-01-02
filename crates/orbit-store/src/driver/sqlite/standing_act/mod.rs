//! The operator's standing-act SQLite database: its file name, open paths,
//! connection pragmas and ordered schema ledger. The file holds consent to
//! run code, so its caller keeps it in the private decision store directory
//! that every agent and plugin sandbox masks whole, sidecars included.

mod ledger;
pub(crate) mod schema;

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::{open_private, sqlite_store_error};
use rusqlite::{Connection, OpenFlags};
use std::path::Path;

/// File name of the standing-act database.
pub const FILE_NAME: &str = "standing-acts.db";

/// An opened connection to the standing-act database.
#[derive(Debug)]
pub(crate) struct StandingActDb {
    connection: Connection,
}

impl StandingActDb {
    /// Open (creating on first use) and migrate the database at `path` with
    /// owner-only files.
    pub(crate) fn open(path: &Path) -> Result<Self, OrbitError> {
        let connection = open_private(path)?.connection;
        let forward = ledger::migrate(&connection, path)?;
        if forward.is_some_and(|open| !open.writable) {
            connection
                .pragma_update(None, "query_only", true)
                .map_err(sqlite_store_error)?;
        }
        Ok(Self { connection })
    }

    /// Open the existing database at `path` to read, without migrating it.
    pub(crate) fn open_read_only(path: &Path) -> Result<Self, OrbitError> {
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(sqlite_store_error)?;
        ledger::check_read_compatibility(&connection)?;
        Ok(Self { connection })
    }

    pub(crate) fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Run `body` in one `BEGIN IMMEDIATE` transaction, so a check and the
    /// write it guards are atomic against every other connection.
    pub(crate) fn immediate<T>(
        &self,
        body: impl FnOnce(&Connection) -> Result<T, OrbitError>,
    ) -> Result<T, OrbitError> {
        self.connection
            .execute_batch("BEGIN IMMEDIATE")
            .map_err(sqlite_store_error)?;
        let outcome = body(&self.connection).and_then(|value| {
            self.connection
                .execute_batch("COMMIT")
                .map_err(sqlite_store_error)
                .map(|()| value)
        });
        if outcome.is_err() && !self.connection.is_autocommit() {
            // The refusal or write failure is what the caller needs; a failed
            // rollback leaves nothing committed either way.
            let _ = self.connection.execute_batch("ROLLBACK");
        }
        outcome
    }
}
