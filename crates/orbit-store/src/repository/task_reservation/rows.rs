//! Reservation SQL: row ids, scoped expiry, conflict detection, the insert
//! transaction and row mapping.

use chrono::{Duration, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::{OptionalExtension, params};
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};

use super::notices::{self, LeaseOverlapNotice};
use crate::contract::TaskReservationKind;
use crate::store::Tx;
use crate::{
    ActiveTaskReservation, ExpiredTaskReservation, ReleasedTaskReservation, Store,
    TaskLockConflict, TaskLockHolder, TaskReservationReleaseReason, TaskReservationReserveParams,
    TaskReservationReserveResult, TaskReservationScope,
};

static ROW_ID_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// `files`-scope rows that hold their paths: every task reservation and every
/// granted hard lease. An advisory lease blocks nothing and a queued lease
/// request holds nothing, so no overlap reader or listing sees either.
/// Written as "not advisory" so a mode this binary does not know still blocks.
pub(super) const HOLDS_PATHS: &str =
    "mode != 'advisory' AND (queue_kind IS NULL OR queue_kind != 'request')";

/// `files`-scope rows taken for tasks, as opposed to path leases.
pub(super) const TASK_RESERVATION_ROWS: &str = "kind = 'task_reservation'";

/// `files`-scope rows held by a lease principal.
pub(super) const LEASE_ROWS: &str = "kind = 'lease'";

#[derive(Debug, Clone)]
pub(super) struct ReservationRow {
    reservation_id: String,
    workspace_id: Option<String>,
    task_ids_json: String,
    files_json: String,
    actor: String,
    created_at: String,
    expires_at: String,
    pub(super) released_at: Option<String>,
    owner_run_id: Option<String>,
    owner_metadata_json: Option<String>,
    kind: String,
}

impl ReservationRow {
    pub(super) fn into_active(self) -> Result<ActiveTaskReservation, OrbitError> {
        Ok(ActiveTaskReservation {
            reservation_id: self.reservation_id,
            kind: TaskReservationKind::parse(&self.kind),
            workspace_id: self.workspace_id,
            task_ids: parse_string_list(&self.task_ids_json)?,
            files: parse_string_list(&self.files_json)?,
            actor: self.actor,
            created_at: self.created_at,
            expires_at: self.expires_at,
            owner_run_id: self.owner_run_id,
            owner_metadata: parse_owner_metadata(self.owner_metadata_json)?,
        })
    }

    pub(super) fn into_released(
        self,
        released_at: String,
        release_reason: TaskReservationReleaseReason,
        release_metadata_json: Option<String>,
    ) -> Result<ReleasedTaskReservation, OrbitError> {
        Ok(ReleasedTaskReservation {
            reservation_id: self.reservation_id,
            workspace_id: self.workspace_id,
            task_ids: parse_string_list(&self.task_ids_json)?,
            files: parse_string_list(&self.files_json)?,
            actor: self.actor,
            created_at: self.created_at,
            expires_at: self.expires_at,
            released_at,
            owner_run_id: self.owner_run_id,
            owner_metadata: parse_owner_metadata(self.owner_metadata_json)?,
            release_reason,
            release_metadata_json,
        })
    }
}

impl Store {
    /// Run a read-only query on one [`Store::read`] snapshot.
    pub(super) fn read_snapshot<T>(
        &self,
        op: impl FnOnce(&rusqlite::Connection) -> Result<T, OrbitError>,
    ) -> Result<T, OrbitError> {
        let snapshot = self.read()?;
        op(snapshot.connection())
    }
}

/// Mint a reservation or claim row id that cannot collide with another
/// caller's. The wall clock alone is not enough: two agents reserving in the
/// same nanosecond tick (or on a clock that fails and reads as 0) would both
/// produce the same primary key and one would abort on the UNIQUE constraint
/// instead of getting a reservation. The process id separates processes and
/// the sequence separates threads within one.
pub(super) fn unique_row_id(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let sequence = ROW_ID_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}{nanos}-{}-{sequence}", std::process::id())
}

/// Expire, conflict-check, and insert one file reservation inside a caller's
/// transaction.
///
/// [`Store::reserve_task_reservation`] is this function plus its own
/// transaction. The task/reservation commit boundary calls it *inside* the
/// transaction that also decides the commit, so a reservation and the task
/// transition it authorizes are one durable decision rather than two
/// independently committed writes.
pub(crate) fn reserve_files_in_tx(
    tx: &Tx<'_>,
    params: &TaskReservationReserveParams,
) -> Result<TaskReservationReserveResult, OrbitError> {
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
    if !conflicts.is_empty() {
        return Ok(TaskReservationReserveResult {
            reserved: false,
            reservation_id: None,
            expires_at: None,
            reserved_files: Vec::new(),
            conflicts,
            expired_reservations,
        });
    }

    let reservation_id = unique_row_id("reservation-");
    let created_at = now;
    let expires_at = (Utc::now() + Duration::seconds(params.ttl_seconds as i64)).to_rfc3339();
    let task_ids_json = serialize_string_list(&params.task_ids)?;
    let files_json = serialize_string_list(&params.stored_files)?;
    let owner_metadata_json = params
        .owner_metadata
        .as_ref()
        .map(serialize_owner_metadata)
        .transpose()?;

    tx.connection()
        .execute(
            "INSERT INTO task_reservations(
                reservation_id,
                workspace_orbit_dir,
                workspace_id,
                task_ids_json,
                files_json,
                actor,
                created_at,
                expires_at,
                released_at,
                owner_run_id,
                owner_metadata_json,
                release_reason,
                release_metadata_json,
                scope
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, ?10, NULL, NULL, 'files')",
            params![
                reservation_id,
                params.workspace_orbit_dir,
                params.workspace_id.as_deref(),
                task_ids_json,
                files_json,
                params.actor,
                created_at,
                expires_at,
                params.owner_run_id.as_deref(),
                owner_metadata_json.as_deref(),
            ],
        )
        .map_err(sqlite_store_error)?;

    notices::append_lease_overlaps(
        tx,
        &LeaseOverlapNotice {
            orbit_dir: &params.workspace_orbit_dir,
            workspace_id: params.workspace_id.as_deref(),
            holder: &reservation_id,
            paths: &params.stored_files,
            kind: "overlap",
            payload: json!({"reservation_id": reservation_id, "task_ids": params.task_ids, "owner_run_id": params.owner_run_id}),
            event_key: &format!("reservation:{reservation_id}"),
            landing: None,
        },
    )?;
    Ok(TaskReservationReserveResult {
        reserved: true,
        reservation_id: Some(reservation_id),
        expires_at: Some(expires_at),
        reserved_files: params.stored_files.clone(),
        conflicts: Vec::new(),
        expired_reservations,
    })
}

/// Mark every TTL-expired row in `scope` released, returning what was expired.
///
/// [ORB-10709] Expiry is per-dimension so a file-reservation call never reports
/// an expired workspace claim as one of *its* expirations: the two dimensions
/// have separate audit vocabularies, and a caller emits events for whatever
/// this returns. For the same reason a `files` call expires task reservations
/// only; leases expire through [`expire_leases`].
pub(super) fn expire_reservations_in_scope(
    tx: &Tx<'_>,
    workspace_orbit_dir: &str,
    workspace_id: Option<&str>,
    now: &str,
    scope: TaskReservationScope,
) -> Result<Vec<ExpiredTaskReservation>, OrbitError> {
    let filter = match scope {
        TaskReservationScope::Files => format!(
            "{} AND {TASK_RESERVATION_ROWS}",
            reservation_scope_clause(scope, workspace_id)
        ),
        TaskReservationScope::WorkspaceClaim => reservation_scope_clause(scope, workspace_id),
    };
    expire_rows(tx, workspace_orbit_dir, workspace_id, now, &filter)
}

/// Mark every TTL-expired lease released, returning what was expired.
pub(super) fn expire_leases(
    tx: &Tx<'_>,
    workspace_orbit_dir: &str,
    workspace_id: Option<&str>,
    now: &str,
) -> Result<Vec<ExpiredTaskReservation>, OrbitError> {
    let filter = format!(
        "{} AND {LEASE_ROWS}",
        reservation_scope_clause(TaskReservationScope::Files, workspace_id)
    );
    let expired = expire_rows(tx, workspace_orbit_dir, workspace_id, now, &filter)?;
    for lease in &expired {
        notices::append_lease_notice(
            tx,
            &lease.reservation_id,
            "expired",
            &json!({"expired_at": lease.expired_at}),
            "expired",
        )?;
    }
    Ok(expired)
}

/// `filter` binds ?1 and ?2 as [`reservation_scope_clause`] does.
fn expire_rows(
    tx: &Tx<'_>,
    workspace_orbit_dir: &str,
    workspace_id: Option<&str>,
    now: &str,
    filter: &str,
) -> Result<Vec<ExpiredTaskReservation>, OrbitError> {
    let sql = format!(
        "SELECT reservation_id, expires_at
         FROM task_reservations
         WHERE {filter}
           AND released_at IS NULL
           AND expires_at <= ?3
         ORDER BY expires_at ASC, reservation_id ASC"
    );
    let mut stmt = tx.connection().prepare(&sql).map_err(sqlite_store_error)?;
    let rows = stmt
        .query_map(params![workspace_id, workspace_orbit_dir, now], |row| {
            Ok(ExpiredTaskReservation {
                reservation_id: row.get(0)?,
                expired_at: row.get(1)?,
            })
        })
        .map_err(sqlite_store_error)?;
    let expired_reservations = rows
        .collect::<Result<Vec<_>, _>>()
        .map_err(sqlite_store_error)?;

    if !expired_reservations.is_empty() {
        let sql = format!(
            "UPDATE task_reservations
             SET released_at = ?3,
                 release_reason = ?4
             WHERE {filter}
               AND released_at IS NULL
               AND expires_at <= ?3"
        );
        tx.connection()
            .execute(
                &sql,
                params![
                    workspace_id,
                    workspace_orbit_dir,
                    now,
                    TaskReservationReleaseReason::TtlExpired.as_str(),
                ],
            )
            .map_err(sqlite_store_error)?;
    }

    Ok(expired_reservations)
}

/// The task reservations and hard leases whose paths block `requested_files`.
/// Advisory leases never conflict.
pub(super) fn find_reservation_conflicts(
    tx: &Tx<'_>,
    workspace_orbit_dir: &str,
    workspace_id: Option<&str>,
    now: &str,
    requested_files: &[String],
) -> Result<Vec<TaskLockConflict>, OrbitError> {
    let mut conflicts = Vec::new();
    visit_reservation_conflicts(
        tx,
        workspace_orbit_dir,
        workspace_id,
        now,
        requested_files,
        &mut |conflict| conflicts.push(conflict),
    )?;
    conflicts.sort_by(|left, right| {
        left.file
            .cmp(&right.file)
            .then(left.held_by_id.cmp(&right.held_by_id))
    });
    Ok(conflicts)
}

/// Hand each task reservation and hard lease blocking `requested_files` to
/// `visit`, oldest holder first, without collecting them: a lease answer keeps
/// only the prefix it can show.
pub(super) fn visit_reservation_conflicts(
    tx: &Tx<'_>,
    workspace_orbit_dir: &str,
    workspace_id: Option<&str>,
    now: &str,
    requested_files: &[String],
    visit: &mut dyn FnMut(TaskLockConflict),
) -> Result<(), OrbitError> {
    let requested_files: BTreeSet<String> = requested_files.iter().cloned().collect();
    if requested_files.is_empty() {
        return Ok(());
    }

    let sql = format!(
        "SELECT reservation_id, files_json, kind
         FROM task_reservations
         WHERE {}
           AND {HOLDS_PATHS}
           AND released_at IS NULL
           AND expires_at > ?3
         ORDER BY created_at ASC, reservation_id ASC",
        reservation_scope_clause(TaskReservationScope::Files, workspace_id),
    );
    let lock_modes = tx.lock_modes().clone();
    let mut stmt = tx.connection().prepare(&sql).map_err(sqlite_store_error)?;
    let rows = stmt
        .query_map(params![workspace_id, workspace_orbit_dir, now], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(sqlite_store_error)?;

    for row in rows {
        let (reservation_id, files_json, kind) = row.map_err(sqlite_store_error)?;
        let held_by = match TaskReservationKind::parse(&kind) {
            TaskReservationKind::TaskReservation => TaskLockHolder::Reservation,
            TaskReservationKind::Lease => TaskLockHolder::Lease,
        };
        let reserved_files = parse_string_list(&files_json)?;
        for requested_file in &requested_files {
            if reserved_files
                .iter()
                .any(|held_file| lock_modes.selectors_block(requested_file, held_file))
            {
                visit(TaskLockConflict {
                    file: requested_file.clone(),
                    held_by,
                    held_by_id: reservation_id.clone(),
                });
            }
        }
    }
    Ok(())
}

/// The workspace predicate, narrowed to one coordination dimension.
///
/// Parameter contract for every caller: ?1 is workspace_id, ?2 is
/// workspace_orbit_dir. V2 callers see workspace-bound rows plus legacy
/// NULL-workspace rows for the same orbit dir; legacy callers see all rows
/// scoped to that orbit dir.
///
/// The arm is chosen here, from the same `Option` the caller binds, because
/// SQLite cannot fold `?1 IS NOT NULL` at prepare time and then refuses every
/// `idx_task_reservations_*` index. Callers still bind `?1` when it is absent:
/// an unreferenced parameter below the highest index is legal. `?3` and later
/// stay the caller's own parameters.
///
/// [ORB-10709] `scope` is a required argument rather than a default so every
/// query site has to state which dimension it reads. File reservations and
/// workspace claims share this table and must never see each other's rows; a
/// forgotten filter would let a claim block the worker reservations it exists
/// to leave alone, so the compiler asks the question at each call site.
pub(super) fn reservation_scope_clause(
    scope: TaskReservationScope,
    workspace_id: Option<&str>,
) -> String {
    // `as_str()` is a closed set of 'static literals, never caller input.
    // Presence, not the id text, chooses the arm; the caller binds the same
    // `Option` as `?1`.
    let workspace = match workspace_id {
        Some(_) => "(workspace_id = ?1 OR (workspace_id IS NULL AND workspace_orbit_dir = ?2))",
        None => "workspace_orbit_dir = ?2",
    };
    format!("{workspace} AND scope = '{}'", scope.as_str())
}

pub(super) fn select_reservation_columns() -> &'static str {
    "reservation_id, workspace_id, task_ids_json, files_json, actor, created_at, expires_at,
     released_at, owner_run_id, owner_metadata_json, kind"
}

pub(super) fn reservation_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ReservationRow> {
    Ok(ReservationRow {
        reservation_id: row.get(0)?,
        workspace_id: row.get(1)?,
        task_ids_json: row.get(2)?,
        files_json: row.get(3)?,
        actor: row.get(4)?,
        created_at: row.get(5)?,
        expires_at: row.get(6)?,
        released_at: row.get(7)?,
        owner_run_id: row.get(8)?,
        owner_metadata_json: row.get(9)?,
        kind: row.get(10)?,
    })
}

pub(super) fn load_reservation_row(
    tx: &Tx<'_>,
    workspace_orbit_dir: &str,
    workspace_id: Option<&str>,
    reservation_id: &str,
) -> Result<Option<ReservationRow>, OrbitError> {
    let sql = format!(
        "SELECT {}
         FROM task_reservations
         WHERE {}
           AND {TASK_RESERVATION_ROWS}
           AND reservation_id = ?3",
        select_reservation_columns(),
        reservation_scope_clause(TaskReservationScope::Files, workspace_id),
    );
    tx.connection()
        .query_row(
            &sql,
            params![workspace_id, workspace_orbit_dir, reservation_id],
            reservation_row,
        )
        .optional()
        .map_err(sqlite_store_error)
}

pub(super) fn load_active_reservations_by_owner(
    tx: &Tx<'_>,
    workspace_orbit_dir: &str,
    workspace_id: Option<&str>,
    owner_run_id: &str,
) -> Result<Vec<ReservationRow>, OrbitError> {
    let sql = format!(
        "SELECT {}
         FROM task_reservations
         WHERE {}
           AND owner_run_id = ?3
           AND released_at IS NULL
         ORDER BY created_at ASC, reservation_id ASC",
        select_reservation_columns(),
        reservation_scope_clause(TaskReservationScope::Files, workspace_id),
    );
    let mut stmt = tx.connection().prepare(&sql).map_err(sqlite_store_error)?;
    let rows = stmt
        .query_map(
            params![workspace_id, workspace_orbit_dir, owner_run_id],
            reservation_row,
        )
        .map_err(sqlite_store_error)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(sqlite_store_error)
}

pub(super) fn find_owned_reservation_conflicts(
    tx: &Tx<'_>,
    workspace_orbit_dir: &str,
    workspace_id: Option<&str>,
    now: &str,
    requested_files: &[String],
    limit: usize,
) -> Result<Vec<ActiveTaskReservation>, OrbitError> {
    let requested_files: BTreeSet<String> = requested_files.iter().cloned().collect();
    if requested_files.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }

    let sql = format!(
        "SELECT {}
         FROM task_reservations
         WHERE {}
           AND released_at IS NULL
           AND expires_at > ?3
           AND owner_run_id IS NOT NULL
         ORDER BY created_at ASC, reservation_id ASC",
        select_reservation_columns(),
        reservation_scope_clause(TaskReservationScope::Files, workspace_id),
    );
    let lock_modes = tx.lock_modes().clone();
    let mut stmt = tx.connection().prepare(&sql).map_err(sqlite_store_error)?;
    let rows = stmt
        .query_map(
            params![workspace_id, workspace_orbit_dir, now],
            reservation_row,
        )
        .map_err(sqlite_store_error)?;

    let mut reservations = Vec::new();
    for row in rows {
        let row = row.map_err(sqlite_store_error)?;
        let reserved_files = parse_string_list(&row.files_json)?;
        let overlaps = requested_files.iter().any(|requested_file| {
            reserved_files
                .iter()
                .any(|held_file| lock_modes.selectors_block(requested_file, held_file))
        });
        if overlaps {
            reservations.push(row.into_active()?);
            if reservations.len() >= limit {
                break;
            }
        }
    }
    Ok(reservations)
}

pub(super) fn parse_string_list(raw: &str) -> Result<Vec<String>, OrbitError> {
    serde_json::from_str(raw)
        .map_err(|error| OrbitError::Store(format!("deserialize reservation string list: {error}")))
}

/// Parse the `owner_metadata_json` TEXT column once, where a reservation
/// record is constructed from a row. Every in-process carrier past this
/// edge holds the typed struct.
pub(super) fn parse_owner_metadata(
    raw: Option<String>,
) -> Result<Option<orbit_types::task::ReservationOwnerMetadata>, OrbitError> {
    raw.map(|raw| {
        orbit_types::task::ReservationOwnerMetadata::parse_owner_metadata(&raw).map_err(|error| {
            OrbitError::Store(format!("deserialize reservation owner metadata: {error}"))
        })
    })
    .transpose()
}

pub(super) fn serialize_owner_metadata(
    metadata: &orbit_types::task::ReservationOwnerMetadata,
) -> Result<String, OrbitError> {
    metadata.encode_owner_metadata().map_err(|error| {
        OrbitError::Store(format!("serialize reservation owner metadata: {error}"))
    })
}

pub(super) fn serialize_string_list(values: &[String]) -> Result<String, OrbitError> {
    let unique = values.iter().cloned().collect::<BTreeSet<_>>();
    serde_json::to_string(&unique.into_iter().collect::<Vec<_>>())
        .map_err(|error| OrbitError::Store(format!("serialize reservation string list: {error}")))
}
