//! Concrete repository for call keys (`audit_call_keys`): the key a caller
//! gave one call, claimed in the transaction that reserves the call, and
//! what is known of that call.
//!
//! Reached through [`Snapshot::audit_call_key`] (read-only) and
//! [`Tx::audit_call_key`] (read-write inside [`crate::Store::write`]). The
//! claim's connection-level writer is shared with the narrow reserve path
//! (`reserve_at_path` in `event/insert.rs`).

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::telemetry::{AuditEventStatus, AuditOwnerFinding};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::marker::PhantomData;

use crate::contract::{AuditCallKey, AuditCallKeyClaim, AuditCallScope, AuditCallState};
use crate::now_string;
use crate::store::{Snapshot, Tx};

/// The columns [`claim_from_row`] reads, in order.
const COLUMNS: &str = "origin, run_id, workspace_id, call_key, tool_name, input_digest, \
     execution_id, claimed_at";

/// Concrete call-key repository scoped to a [`Snapshot`] (read-only) or a
/// [`Tx`] (read-write).
pub struct AuditCallKeyRepository<'a, Access> {
    conn: &'a Connection,
    _access: PhantomData<&'a Access>,
}

impl<'a, 's> AuditCallKeyRepository<'a, Snapshot<'s>> {
    pub(crate) fn for_snapshot(snapshot: &'a Snapshot<'s>) -> Self {
        Self {
            conn: snapshot.connection(),
            _access: PhantomData,
        }
    }
}

impl<'a, 'tx> AuditCallKeyRepository<'a, Tx<'tx>> {
    pub(crate) fn for_tx(tx: &'a Tx<'tx>) -> Self {
        Self {
            conn: tx.connection(),
            _access: PhantomData,
        }
    }

    /// Claim `key` for the call reserved under `execution_id`, in the
    /// transaction that reserves it. A key already claimed in its scope is
    /// refused with [`OrbitError::CallKeyClaimed`], which names the call that
    /// claimed it, so the enclosing transaction rolls back and this call
    /// does not run.
    pub fn claim(&self, key: &AuditCallKey, execution_id: &str) -> Result<(), OrbitError> {
        claim_on_connection(self.conn, key, execution_id)
    }
}

impl<Access> AuditCallKeyRepository<'_, Access> {
    /// The claim of `key` in `scope`, with what is known of its call.
    pub fn get(
        &self,
        scope: &AuditCallScope,
        key: &str,
    ) -> Result<Option<AuditCallKeyClaim>, OrbitError> {
        get_on_connection(self.conn, scope, key)
    }

    /// The newest `limit` claims in `scope`, newest first, each with what is
    /// known of its call.
    pub fn list(
        &self,
        scope: &AuditCallScope,
        limit: usize,
    ) -> Result<Vec<AuditCallKeyClaim>, OrbitError> {
        let mut statement = self
            .conn
            .prepare(&format!(
                "SELECT {COLUMNS} FROM audit_call_keys
                 WHERE origin = ?1 AND run_id = ?2 AND workspace_id = ?3
                 ORDER BY claimed_at DESC, execution_id DESC LIMIT ?4"
            ))
            .map_err(sqlite_store_error)?;
        let claims = statement
            .query_map(
                params![
                    scope.origin,
                    scope.run_id,
                    scope.workspace_id,
                    i64::try_from(limit).unwrap_or(i64::MAX)
                ],
                claim_from_row,
            )
            .map_err(sqlite_store_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)?;
        claims
            .into_iter()
            .map(|(key, execution_id, claimed_at)| {
                with_state(self.conn, key, execution_id, claimed_at)
            })
            .collect()
    }
}

/// Claim `key` for `execution_id` on `conn`; see
/// [`AuditCallKeyRepository::claim`].
pub(crate) fn claim_on_connection(
    conn: &Connection,
    key: &AuditCallKey,
    execution_id: &str,
) -> Result<(), OrbitError> {
    let inserted = conn
        .execute(
            "INSERT INTO audit_call_keys
                 (origin, run_id, workspace_id, call_key, tool_name, input_digest, execution_id,
                  claimed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(origin, run_id, workspace_id, call_key) DO NOTHING",
            params![
                key.scope.origin,
                key.scope.run_id,
                key.scope.workspace_id,
                key.key,
                key.tool_name,
                key.input_digest,
                execution_id,
                now_string(),
            ],
        )
        .map_err(sqlite_store_error)?;
    if inserted == 1 {
        return Ok(());
    }
    let first = get_on_connection(conn, &key.scope, &key.key)?.ok_or_else(|| {
        OrbitError::Store(format!(
            "call key '{}' was neither claimed nor found claimed",
            key.key
        ))
    })?;
    let reused = first.key.tool_name == key.tool_name && first.key.input_digest == key.input_digest;
    let message = if reused {
        format!(
            "call key '{}' was already used for this call of tool '{}' (execution {}, {}); it \
             did not run again",
            key.key, first.key.tool_name, first.execution_id, first.state
        )
    } else {
        format!(
            "call key '{}' is bound to another call (tool '{}', execution {}); this call did not \
             run",
            key.key, first.key.tool_name, first.execution_id
        )
    };
    Err(OrbitError::CallKeyClaimed {
        reused,
        execution_id: first.execution_id,
        message,
    })
}

/// The claim of `key` in `scope` on `conn`, with what is known of its call.
fn get_on_connection(
    conn: &Connection,
    scope: &AuditCallScope,
    key: &str,
) -> Result<Option<AuditCallKeyClaim>, OrbitError> {
    let claim = conn
        .query_row(
            &format!(
                "SELECT {COLUMNS} FROM audit_call_keys
                 WHERE origin = ?1 AND run_id = ?2 AND workspace_id = ?3 AND call_key = ?4"
            ),
            params![scope.origin, scope.run_id, scope.workspace_id, key],
            claim_from_row,
        )
        .optional()
        .map_err(sqlite_store_error)?;
    claim
        .map(|(key, execution_id, claimed_at)| with_state(conn, key, execution_id, claimed_at))
        .transpose()
}

/// Delete the claims of the calls whose rows fall before `cutoff`, ahead of
/// pruning those rows: a claim goes with its call's final row. A call still
/// reserved has no row, and a row kept from pruning (by a prepared step or a
/// standing plugin load refusal) keeps its claim.
pub(crate) fn delete_claims_of_rows_before(
    conn: &Connection,
    cutoff: &str,
) -> Result<usize, OrbitError> {
    let held = super::held_from_pruning(conn)?;
    conn.execute(
        &format!(
            "DELETE FROM audit_call_keys WHERE execution_id IN (
                 SELECT execution_id FROM audit_events
                 WHERE timestamp < ?1 AND NOT {held})"
        ),
        [cutoff],
    )
    .map_err(sqlite_store_error)
}

/// Delete the claims of the calls whose final rows were just pruned.
pub(crate) fn delete_claims_of(
    conn: &Connection,
    execution_ids: &[String],
) -> Result<(), OrbitError> {
    let mut statement = conn
        .prepare("DELETE FROM audit_call_keys WHERE execution_id = ?1")
        .map_err(sqlite_store_error)?;
    for execution_id in execution_ids {
        statement
            .execute([execution_id])
            .map_err(sqlite_store_error)?;
    }
    Ok(())
}

/// One claim row: the key, the execution id it names and when it was
/// claimed.
fn claim_from_row(row: &Row<'_>) -> rusqlite::Result<(AuditCallKey, String, DateTime<Utc>)> {
    Ok((
        AuditCallKey {
            scope: AuditCallScope {
                origin: row.get(0)?,
                run_id: row.get(1)?,
                workspace_id: row.get(2)?,
            },
            key: row.get(3)?,
            tool_name: row.get(4)?,
            input_digest: row.get(5)?,
        },
        row.get(6)?,
        crate::parse_timestamp_column(&row.get::<_, String>(7)?, 7)?,
    ))
}

/// A stored claim with what is known of its call: its reservation when one is
/// held, otherwise its final row.
fn with_state(
    conn: &Connection,
    key: AuditCallKey,
    execution_id: String,
    claimed_at: DateTime<Utc>,
) -> Result<AuditCallKeyClaim, OrbitError> {
    let state = call_state(conn, &execution_id)?;
    Ok(AuditCallKeyClaim {
        key,
        execution_id,
        claimed_at,
        state,
    })
}

/// What is known of the call under `execution_id`.
fn call_state(conn: &Connection, execution_id: &str) -> Result<AuditCallState, OrbitError> {
    let reservation: Option<Option<String>> = conn
        .query_row(
            "SELECT unresolved_at FROM audit_reservations WHERE execution_id = ?1",
            [execution_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(sqlite_store_error)?;
    match reservation {
        Some(Some(_)) => return Ok(AuditCallState::Unresolved),
        Some(None) => return Ok(AuditCallState::Pending),
        None => {}
    }
    let row: Option<(String, Option<String>, bool)> = conn
        .query_row(
            &format!(
                "SELECT status, owner_finding, {} FROM audit_events WHERE execution_id = ?1",
                super::step::HELD_BY_PREPARED_STEP
            ),
            [execution_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(sqlite_store_error)?;
    let Some((status, owner_finding, unsettled)) = row else {
        return Ok(AuditCallState::Unknown);
    };
    let status = status
        .parse::<AuditEventStatus>()
        .map_err(OrbitError::Store)?;
    if unsettled {
        return Ok(AuditCallState::Unsettled { status });
    }
    Ok(AuditCallState::Completed {
        status,
        owner_finding: owner_finding
            .map(|finding| finding.parse::<AuditOwnerFinding>())
            .transpose()
            .map_err(OrbitError::Store)?,
    })
}
