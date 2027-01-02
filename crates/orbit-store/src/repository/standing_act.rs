//! Concrete repository over the operator's standing-act database
//! (`standing-acts.db`).

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::path::Path;

use crate::contract::{StandingAct, StandingActFields};
use crate::driver::sqlite::codec::stamp;
use crate::driver::sqlite::standing_act::StandingActDb;

const COLUMNS: &str = "id, enabled, line, cwd, branch, resident_only, require_approval, \
     timeout_seconds, created_at, created_by, updated_at, updated_by";

/// Concrete repository for the standing-act database.
#[derive(Debug)]
pub struct StandingActStore {
    db: StandingActDb,
}

impl StandingActStore {
    /// Open (creating and migrating on first use) the database at `path`.
    pub fn open(path: &Path) -> Result<Self, OrbitError> {
        Ok(Self {
            db: StandingActDb::open(path)?,
        })
    }

    /// Open the existing database at `path` to read it.
    pub fn open_read_only(path: &Path) -> Result<Self, OrbitError> {
        Ok(Self {
            db: StandingActDb::open_read_only(path)?,
        })
    }

    /// Every standing act, on or off, in id order.
    pub fn list(&self) -> Result<Vec<StandingAct>, OrbitError> {
        let mut statement = self
            .db
            .connection()
            .prepare(&format!("SELECT {COLUMNS} FROM standing_acts ORDER BY id"))
            .map_err(sqlite_store_error)?;
        statement
            .query_map([], act_from_row)
            .map_err(sqlite_store_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)
    }

    /// Whether the host ever added a standing act, removed ones included.
    pub fn ever_added(&self) -> Result<bool, OrbitError> {
        self.db
            .connection()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_sequence WHERE name = 'standing_acts')",
                [],
                |row| row.get(0),
            )
            .map_err(sqlite_store_error)
    }

    /// Add an act as `actor` at `now`.
    pub fn add(
        &self,
        fields: &StandingActFields,
        actor: &str,
        now: DateTime<Utc>,
    ) -> Result<StandingAct, OrbitError> {
        self.db.immediate(|connection| {
            connection
                .execute(
                    "INSERT INTO standing_acts
                         (enabled, line, cwd, branch, resident_only, require_approval,
                          timeout_seconds, created_at, created_by, updated_at, updated_by)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?8, ?9)",
                    params![
                        fields.enabled,
                        fields.line,
                        fields.cwd,
                        fields.branch,
                        fields.resident_only,
                        fields.require_approval,
                        stored_seconds(fields.timeout_seconds)?,
                        stamp(now),
                        actor,
                    ],
                )
                .map_err(sqlite_store_error)?;
            stored_act(connection, connection.last_insert_rowid())
        })
    }

    /// Replace act `id` with what `change` makes of it, as `actor` at `now`.
    /// The read, the change's checks and the write are one transaction.
    pub fn update(
        &self,
        id: i64,
        actor: &str,
        now: DateTime<Utc>,
        change: impl FnOnce(StandingActFields) -> Result<StandingActFields, OrbitError>,
    ) -> Result<StandingAct, OrbitError> {
        self.db.immediate(|connection| {
            let fields = change(stored_act(connection, id)?.fields)?;
            connection
                .execute(
                    "UPDATE standing_acts
                     SET enabled = ?2, line = ?3, cwd = ?4, branch = ?5, resident_only = ?6,
                         require_approval = ?7, timeout_seconds = ?8, updated_at = ?9,
                         updated_by = ?10
                     WHERE id = ?1",
                    params![
                        id,
                        fields.enabled,
                        fields.line,
                        fields.cwd,
                        fields.branch,
                        fields.resident_only,
                        fields.require_approval,
                        stored_seconds(fields.timeout_seconds)?,
                        stamp(now),
                        actor,
                    ],
                )
                .map_err(sqlite_store_error)?;
            stored_act(connection, id)
        })
    }

    /// Remove act `id` and return what it was.
    pub fn remove(&self, id: i64) -> Result<StandingAct, OrbitError> {
        self.db.immediate(|connection| {
            let act = stored_act(connection, id)?;
            connection
                .execute("DELETE FROM standing_acts WHERE id = ?1", [id])
                .map_err(sqlite_store_error)?;
            Ok(act)
        })
    }
}

fn stored_act(connection: &Connection, id: i64) -> Result<StandingAct, OrbitError> {
    connection
        .query_row(
            &format!("SELECT {COLUMNS} FROM standing_acts WHERE id = ?1"),
            [id],
            act_from_row,
        )
        .optional()
        .map_err(sqlite_store_error)?
        .ok_or_else(|| OrbitError::InvalidInput(format!("no standing act has id {id}")))
}

fn stored_seconds(seconds: Option<u64>) -> Result<Option<i64>, OrbitError> {
    seconds
        .map(i64::try_from)
        .transpose()
        .map_err(|_| OrbitError::InvalidInput("the time limit is too large".to_string()))
}

fn act_from_row(row: &Row<'_>) -> rusqlite::Result<StandingAct> {
    Ok(StandingAct {
        id: row.get(0)?,
        fields: StandingActFields {
            enabled: row.get(1)?,
            line: row.get(2)?,
            cwd: row.get(3)?,
            branch: row.get(4)?,
            resident_only: row.get(5)?,
            require_approval: row.get(6)?,
            timeout_seconds: row
                .get::<_, Option<i64>>(7)?
                .map(u64::try_from)
                .transpose()
                .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(7, i64::MIN))?,
        },
        created_at: crate::parse_timestamp_column(&row.get::<_, String>(8)?, 8)?,
        created_by: row.get(9)?,
        updated_at: crate::parse_timestamp_column(&row.get::<_, String>(10)?, 10)?,
        updated_by: row.get(11)?,
    })
}
