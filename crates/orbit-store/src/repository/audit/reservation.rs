//! Concrete repository for audit reservations (`audit_reservations`): the
//! record a mutating tool call makes before it runs, under the execution id
//! of its final `audit_events` row.
//!
//! Reached through [`Snapshot::audit_reservation`] (read-only) and
//! [`Tx::audit_reservation`] (read-write inside [`crate::Store::write`]). The
//! connection-level writers are shared with the narrow append path
//! (`append_at_path` in `event/insert.rs`).

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::marker::PhantomData;

use crate::contract::{AuditReservation, AuditReservationParams};
use crate::driver::sqlite::codec::stamp;
use crate::store::{Snapshot, Tx};

/// The columns a reservation is inserted with. `records_steps` is always
/// set: this binary records the call's commits as steps.
const INSERT_COLUMNS: &str = "execution_id, created_at, tool_name, entry_point, role, \
     workspace_id, task_id, job_run_id, activity_id, pid, pid_start_time, peer_pid, host, target, \
     destination_workspace_id, records_steps";

/// The columns [`reservation_from_row`] reads, in order.
const COLUMNS: &str = "execution_id, created_at, tool_name, entry_point, role, workspace_id, \
     task_id, job_run_id, activity_id, pid, pid_start_time, peer_pid, host, target, unresolved_at, \
     destination_workspace_id, records_steps";

/// Concrete audit-reservation repository scoped to a [`Snapshot`] (read-only)
/// or a [`Tx`] (read-write).
pub struct AuditReservationRepository<'a, Access> {
    conn: &'a Connection,
    _access: PhantomData<&'a Access>,
}

impl<'a, 's> AuditReservationRepository<'a, Snapshot<'s>> {
    pub(crate) fn for_snapshot(snapshot: &'a Snapshot<'s>) -> Self {
        Self {
            conn: snapshot.connection(),
            _access: PhantomData,
        }
    }
}

impl<'a, 'tx> AuditReservationRepository<'a, Tx<'tx>> {
    pub(crate) fn for_tx(tx: &'a Tx<'tx>) -> Self {
        Self {
            conn: tx.connection(),
            _access: PhantomData,
        }
    }

    /// Record one reservation, stamped now. A second reservation under the
    /// same execution id is refused by the primary key, and a write that
    /// inserts no row is an error.
    pub fn insert(&self, params: &AuditReservationParams) -> Result<(), OrbitError> {
        insert_on_connection(self.conn, params)
    }

    /// Delete the reservation under `execution_id`; whether one was there.
    pub fn delete(&self, execution_id: &str) -> Result<bool, OrbitError> {
        delete_on_connection(self.conn, execution_id)
    }

    /// Consume the reservation a completing call made: exactly one row must
    /// go, or the enclosing transaction is refused.
    pub fn consume(&self, execution_id: &str) -> Result<(), OrbitError> {
        consume_on_connection(self.conn, execution_id)
    }

    /// Stamp the reservation under `execution_id` unresolved at `at`, unless
    /// it is already stamped; whether this call stamped it.
    pub fn mark_unresolved(
        &self,
        execution_id: &str,
        at: DateTime<Utc>,
    ) -> Result<bool, OrbitError> {
        self.conn
            .execute(
                "UPDATE audit_reservations SET unresolved_at = ?2
                 WHERE execution_id = ?1 AND unresolved_at IS NULL",
                params![execution_id, stamp(at)],
            )
            .map(|updated| updated > 0)
            .map_err(sqlite_store_error)
    }
}

impl<Access> AuditReservationRepository<'_, Access> {
    /// The reservation under `execution_id`, if one is held.
    pub fn get(&self, execution_id: &str) -> Result<Option<AuditReservation>, OrbitError> {
        get_on_connection(self.conn, execution_id)
    }

    /// Every held reservation, oldest first.
    pub fn list(&self) -> Result<Vec<AuditReservation>, OrbitError> {
        let mut statement = self
            .conn
            .prepare(&format!(
                "SELECT {COLUMNS} FROM audit_reservations ORDER BY created_at, execution_id"
            ))
            .map_err(sqlite_store_error)?;
        let rows = statement
            .query_map([], reservation_from_row)
            .map_err(sqlite_store_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)
    }
}

/// The reservation under `execution_id` on `conn`, if one is held.
pub(crate) fn get_on_connection(
    conn: &Connection,
    execution_id: &str,
) -> Result<Option<AuditReservation>, OrbitError> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM audit_reservations WHERE execution_id = ?1"),
        [execution_id],
        reservation_from_row,
    )
    .optional()
    .map_err(sqlite_store_error)
}

pub(crate) fn insert_on_connection(
    conn: &Connection,
    params: &AuditReservationParams,
) -> Result<(), OrbitError> {
    conn.execute(
        &format!(
            "INSERT INTO audit_reservations ({INSERT_COLUMNS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 1)"
        ),
        params![
            params.execution_id,
            stamp(Utc::now()),
            params.tool_name,
            params.entry_point,
            params.role,
            params.workspace_id,
            params.task_id,
            params.job_run_id,
            params.activity_id,
            i64::from(params.pid),
            params.pid_start_time,
            params.peer_pid.map(i64::from),
            params.host,
            params.target,
            params.destination_workspace_id,
        ],
    )
    .map_err(sqlite_store_error)
    .and_then(|inserted| exactly_one(inserted, "reserve the audit record", &params.execution_id))
}

/// Delete the reservation a completing call made, refusing unless exactly
/// one row went. A missing reservation means the record this completion
/// would settle is not the one the call reserved.
pub(crate) fn consume_on_connection(
    conn: &Connection,
    execution_id: &str,
) -> Result<(), OrbitError> {
    conn.execute(
        "DELETE FROM audit_reservations WHERE execution_id = ?1",
        [execution_id],
    )
    .map_err(sqlite_store_error)
    .and_then(|deleted| exactly_one(deleted, "consume the audit reservation", execution_id))
}

/// Positive evidence for a one-row audit write: anything but one changed row
/// is an error, so the enclosing transaction rolls back.
pub(crate) fn exactly_one(
    changed: usize,
    what: &str,
    execution_id: &str,
) -> Result<(), OrbitError> {
    if changed == 1 {
        Ok(())
    } else {
        Err(OrbitError::Store(format!(
            "could not {what} for execution '{execution_id}': the write changed {changed} rows, \
             not one"
        )))
    }
}

pub(crate) fn delete_on_connection(
    conn: &Connection,
    execution_id: &str,
) -> Result<bool, OrbitError> {
    conn.execute(
        "DELETE FROM audit_reservations WHERE execution_id = ?1",
        [execution_id],
    )
    .map(|deleted| deleted > 0)
    .map_err(sqlite_store_error)
}

fn reservation_from_row(row: &Row<'_>) -> rusqlite::Result<AuditReservation> {
    let created_at = crate::parse_timestamp_column(&row.get::<_, String>(1)?, 1)?;
    let pid: i64 = row.get(9)?;
    let peer_pid: Option<i64> = row.get(11)?;
    let unresolved_at = row
        .get::<_, Option<String>>(14)?
        .map(|at| crate::parse_timestamp_column(&at, 14))
        .transpose()?;
    Ok(AuditReservation {
        reservation: AuditReservationParams {
            execution_id: row.get(0)?,
            tool_name: row.get(2)?,
            entry_point: row.get(3)?,
            role: row.get(4)?,
            workspace_id: row.get(5)?,
            task_id: row.get(6)?,
            job_run_id: row.get(7)?,
            activity_id: row.get(8)?,
            pid: u32::try_from(pid).unwrap_or(0),
            pid_start_time: row.get(10)?,
            peer_pid: peer_pid.and_then(|pid| u32::try_from(pid).ok()),
            host: row.get(12)?,
            target: row.get(13)?,
            destination_workspace_id: row.get(15)?,
        },
        created_at,
        unresolved_at,
        records_steps: row.get::<_, Option<i64>>(16)?.is_some_and(|flag| flag != 0),
    })
}
