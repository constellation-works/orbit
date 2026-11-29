//! The `Store` reservation API: inspect, list, check, reserve, release and
//! owned-conflict queries.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::rows::{
    HOLDS_PATHS, TASK_RESERVATION_ROWS, find_owned_reservation_conflicts,
    find_reservation_conflicts, load_active_reservations_by_owner, load_reservation_row,
    parse_string_list, reservation_row, reserve_files_in_tx, select_reservation_columns,
};
use super::{expire_reservations_in_scope, reservation_scope_clause};
use crate::{
    ActiveTaskReservation, ExpiredTaskReservation, Store, TaskReservationCheckParams,
    TaskReservationCheckResult, TaskReservationListResult, TaskReservationOwnedConflictsParams,
    TaskReservationOwnedConflictsResult, TaskReservationRecord,
    TaskReservationReleaseByOwnerParams, TaskReservationReleaseByOwnerResult,
    TaskReservationReleaseParams, TaskReservationReleaseResult, TaskReservationReserveParams,
    TaskReservationReserveResult, TaskReservationScope,
};

impl Store {
    /// Inspect active path holders, task reservations and hard leases, through
    /// a pooled read connection. Unlike the operational list/check paths, this
    /// does not opportunistically mark expired rows released, which keeps
    /// `orbit doctor` strictly read-only.
    pub fn inspect_active_task_reservations(
        &self,
        workspace_orbit_dir: &str,
        workspace_id: Option<&str>,
    ) -> Result<Vec<ActiveTaskReservation>, OrbitError> {
        self.with_read_connection(|conn| {
            let now = crate::now_string();
            let sql = format!(
                "SELECT {}
                 FROM task_reservations
                 WHERE {}
                   AND {HOLDS_PATHS}
                   AND released_at IS NULL
                   AND expires_at > ?3
                 ORDER BY created_at ASC, reservation_id ASC",
                select_reservation_columns(),
                reservation_scope_clause(TaskReservationScope::Files, workspace_id),
            );
            let mut stmt = conn.prepare(&sql).map_err(sqlite_store_error)?;
            let rows = stmt
                .query_map(
                    params![workspace_id, workspace_orbit_dir, now],
                    reservation_row,
                )
                .map_err(sqlite_store_error)?;

            let mut reservations = Vec::new();
            for row in rows {
                reservations.push(row.map_err(sqlite_store_error)?.into_active()?);
            }
            Ok(reservations)
        })
    }

    /// Every task reservation, active or released, oldest first, through a
    /// pooled read connection. Leases are not task reservations.
    /// Like [`Self::inspect_active_task_reservations`] it never expires or
    /// releases rows, so history aggregates stay strictly read-only.
    pub fn list_task_reservation_history(
        &self,
        workspace_orbit_dir: &str,
        workspace_id: Option<&str>,
    ) -> Result<Vec<TaskReservationRecord>, OrbitError> {
        self.with_read_connection(|conn| {
            let sql = format!(
                "SELECT reservation_id, task_ids_json, files_json, created_at, released_at,
                        owner_run_id
                 FROM task_reservations
                 WHERE {}
                   AND {TASK_RESERVATION_ROWS}
                 ORDER BY created_at ASC, reservation_id ASC",
                reservation_scope_clause(TaskReservationScope::Files, workspace_id),
            );
            let mut stmt = conn.prepare(&sql).map_err(sqlite_store_error)?;
            let rows = stmt
                .query_map(params![workspace_id, workspace_orbit_dir], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                    ))
                })
                .map_err(sqlite_store_error)?;
            let mut records = Vec::new();
            for row in rows {
                let (reservation_id, task_ids_json, files_json, created_at, released_at, owner) =
                    row.map_err(sqlite_store_error)?;
                records.push(TaskReservationRecord {
                    reservation_id,
                    task_ids: parse_string_list(&task_ids_json)?,
                    files: parse_string_list(&files_json)?,
                    created_at,
                    released_at,
                    owner_run_id: owner,
                });
            }
            Ok(records)
        })
    }

    /// Read one active reservation by id through a pooled read connection,
    /// with the same visibility as [`Self::inspect_active_task_reservations`]:
    /// scoped to the workspace, not released, not expired, and never mutating.
    /// `None` when the reservation is gone, released, expired, or belongs to
    /// another workspace.
    pub fn inspect_active_task_reservation(
        &self,
        workspace_orbit_dir: &str,
        workspace_id: Option<&str>,
        reservation_id: &str,
    ) -> Result<Option<ActiveTaskReservation>, OrbitError> {
        self.with_read_connection(|conn| {
            let now = crate::now_string();
            let sql = format!(
                "SELECT {}
                 FROM task_reservations
                 WHERE {}
                   AND {HOLDS_PATHS}
                   AND reservation_id = ?4
                   AND released_at IS NULL
                   AND expires_at > ?3",
                select_reservation_columns(),
                reservation_scope_clause(TaskReservationScope::Files, workspace_id),
            );
            conn.query_row(
                &sql,
                params![workspace_id, workspace_orbit_dir, now, reservation_id],
                reservation_row,
            )
            .optional()
            .map_err(sqlite_store_error)?
            .map(super::rows::ReservationRow::into_active)
            .transpose()
        })
    }

    pub fn list_active_task_reservations(
        &self,
        workspace_orbit_dir: &str,
        workspace_id: Option<&str>,
    ) -> Result<TaskReservationListResult, OrbitError> {
        self.with_transaction_behavior(TransactionBehavior::Immediate, |tx| {
            let now = crate::now_string();
            let expired_reservations = expire_reservations_in_scope(
                tx,
                workspace_orbit_dir,
                workspace_id,
                &now,
                TaskReservationScope::Files,
            )?;
            let sql = format!(
                "SELECT {}
                 FROM task_reservations
                 WHERE {}
                   AND {HOLDS_PATHS}
                   AND released_at IS NULL
                   AND expires_at > ?3
                 ORDER BY created_at ASC, reservation_id ASC",
                select_reservation_columns(),
                reservation_scope_clause(TaskReservationScope::Files, workspace_id),
            );
            let mut stmt = tx.tx.prepare(&sql).map_err(sqlite_store_error)?;
            let rows = stmt
                .query_map(
                    params![workspace_id, workspace_orbit_dir, now],
                    reservation_row,
                )
                .map_err(sqlite_store_error)?;

            let mut reservations = Vec::new();
            for row in rows {
                reservations.push(row.map_err(sqlite_store_error)?.into_active()?);
            }

            Ok(TaskReservationListResult {
                reservations,
                expired_reservations,
            })
        })
    }

    pub fn check_task_reservation_conflicts(
        &self,
        params: &TaskReservationCheckParams,
    ) -> Result<TaskReservationCheckResult, OrbitError> {
        self.with_transaction_behavior(TransactionBehavior::Immediate, |tx| {
            let now = crate::now_string();
            let expired_reservations = expire_reservations_in_scope(
                tx,
                &params.workspace_orbit_dir,
                params.workspace_id.as_deref(),
                &now,
                TaskReservationScope::Files,
            )?;
            let conflicts = find_reservation_conflicts(
                tx,
                &params.workspace_orbit_dir,
                params.workspace_id.as_deref(),
                &now,
                &params.requested_files,
            )?;
            Ok(TaskReservationCheckResult {
                conflicts,
                expired_reservations,
            })
        })
    }

    pub fn reserve_task_reservation(
        &self,
        params: &TaskReservationReserveParams,
    ) -> Result<TaskReservationReserveResult, OrbitError> {
        self.with_transaction_behavior(TransactionBehavior::Immediate, |tx| {
            reserve_files_in_tx(tx, params)
        })
    }

    pub fn release_task_reservation(
        &self,
        params: &TaskReservationReleaseParams,
    ) -> Result<TaskReservationReleaseResult, OrbitError> {
        self.with_transaction_behavior(TransactionBehavior::Immediate, |tx| {
            let now = crate::now_string();
            let mut expired_reservations = expire_reservations_in_scope(
                tx,
                &params.workspace_orbit_dir,
                params.workspace_id.as_deref(),
                &now,
                TaskReservationScope::Files,
            )?;
            let existing = load_reservation_row(
                tx,
                &params.workspace_orbit_dir,
                params.workspace_id.as_deref(),
                &params.reservation_id,
            )?;

            let Some(existing) = existing else {
                return Ok(TaskReservationReleaseResult {
                    released: false,
                    released_at: None,
                    reservation: None,
                    expired_reservations,
                });
            };

            if existing.released_at.is_some() {
                return Ok(TaskReservationReleaseResult {
                    released: false,
                    released_at: None,
                    reservation: None,
                    expired_reservations,
                });
            }

            let released_at = crate::now_string();
            let sql = format!(
                "UPDATE task_reservations
                 SET released_at = ?4,
                     release_reason = ?5,
                     release_metadata_json = ?6
                 WHERE {}
                   AND {TASK_RESERVATION_ROWS}
                   AND reservation_id = ?3
                   AND released_at IS NULL",
                reservation_scope_clause(
                    TaskReservationScope::Files,
                    params.workspace_id.as_deref(),
                ),
            );
            let affected = tx
                .tx
                .execute(
                    &sql,
                    params![
                        params.workspace_id.as_deref(),
                        params.workspace_orbit_dir,
                        params.reservation_id,
                        released_at,
                        params.release_reason.as_str(),
                        params.release_metadata_json.as_deref(),
                    ],
                )
                .map_err(sqlite_store_error)?;

            if affected == 0 {
                expired_reservations.push(ExpiredTaskReservation {
                    reservation_id: params.reservation_id.clone(),
                    expired_at: now,
                });
                return Ok(TaskReservationReleaseResult {
                    released: false,
                    released_at: None,
                    reservation: None,
                    expired_reservations,
                });
            }

            Ok(TaskReservationReleaseResult {
                released: true,
                released_at: Some(released_at.clone()),
                reservation: Some(existing.into_released(
                    released_at,
                    params.release_reason,
                    params.release_metadata_json.clone(),
                )?),
                expired_reservations,
            })
        })
    }

    pub fn release_task_reservations_by_owner_run_id(
        &self,
        params: &TaskReservationReleaseByOwnerParams,
    ) -> Result<TaskReservationReleaseByOwnerResult, OrbitError> {
        self.with_transaction_behavior(TransactionBehavior::Immediate, |tx| {
            let now = crate::now_string();
            let expired_reservations = expire_reservations_in_scope(
                tx,
                &params.workspace_orbit_dir,
                params.workspace_id.as_deref(),
                &now,
                TaskReservationScope::Files,
            )?;
            let existing = load_active_reservations_by_owner(
                tx,
                &params.workspace_orbit_dir,
                params.workspace_id.as_deref(),
                &params.owner_run_id,
            )?;
            if existing.is_empty() {
                return Ok(TaskReservationReleaseByOwnerResult {
                    released_reservations: Vec::new(),
                    expired_reservations,
                });
            }

            let released_at = crate::now_string();
            let sql = format!(
                "UPDATE task_reservations
                 SET released_at = ?4,
                     release_reason = ?5,
                     release_metadata_json = ?6
                 WHERE {}
                   AND owner_run_id = ?3
                   AND released_at IS NULL",
                reservation_scope_clause(
                    TaskReservationScope::Files,
                    params.workspace_id.as_deref(),
                ),
            );
            tx.tx
                .execute(
                    &sql,
                    params![
                        params.workspace_id.as_deref(),
                        params.workspace_orbit_dir,
                        params.owner_run_id,
                        released_at,
                        params.release_reason.as_str(),
                        params.release_metadata_json.as_deref(),
                    ],
                )
                .map_err(sqlite_store_error)?;

            let released_reservations = existing
                .into_iter()
                .map(|row| {
                    row.into_released(
                        released_at.clone(),
                        params.release_reason,
                        params.release_metadata_json.clone(),
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(TaskReservationReleaseByOwnerResult {
                released_reservations,
                expired_reservations,
            })
        })
    }

    pub fn list_owned_task_reservation_conflicts(
        &self,
        params: &TaskReservationOwnedConflictsParams,
    ) -> Result<TaskReservationOwnedConflictsResult, OrbitError> {
        self.with_transaction_behavior(TransactionBehavior::Immediate, |tx| {
            let now = crate::now_string();
            let expired_reservations = expire_reservations_in_scope(
                tx,
                &params.workspace_orbit_dir,
                params.workspace_id.as_deref(),
                &now,
                TaskReservationScope::Files,
            )?;
            let reservations = find_owned_reservation_conflicts(
                tx,
                &params.workspace_orbit_dir,
                params.workspace_id.as_deref(),
                &now,
                &params.requested_files,
                params.limit,
            )?;
            Ok(TaskReservationOwnedConflictsResult {
                reservations,
                expired_reservations,
            })
        })
    }
}
