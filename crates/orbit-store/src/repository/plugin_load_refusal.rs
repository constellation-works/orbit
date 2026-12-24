//! Concrete repository for refused plugin loads (`plugin_load_refusals`): the
//! span and repeat count behind the one audit row a standing refusal writes.
//!
//! Reached only through [`Snapshot::plugin_load_refusal`] (read-only) and
//! [`Tx::plugin_load_refusal`] (read-write inside [`crate::Store::write`]).

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::{Connection, Row, params};
use std::marker::PhantomData;

use crate::contract::{PluginLoadRefusal, PluginLoadRefusalReason};
use crate::store::{Snapshot, Tx};

const COLUMNS: &str = "execution_id, plugin_name, check_name, message, claim_json, \
     first_seen_at, last_seen_at, refused_loads, ended_at";

/// The SQL condition, on an `audit_events` row, that keeps it from pruning:
/// the plugin load refusal it began still stands (`ended_at IS NULL`).
pub(crate) const HELD_BY_STANDING_REFUSAL: &str = "EXISTS (SELECT 1 \
     FROM plugin_load_refusals AS held \
     WHERE held.execution_id = audit_events.execution_id AND held.ended_at IS NULL)";

/// Concrete plugin-refusal repository scoped to a [`Snapshot`] (read-only) or
/// a [`Tx`] (read-write).
pub struct PluginLoadRefusalRepository<'a, Access> {
    conn: &'a Connection,
    _access: PhantomData<&'a Access>,
}

impl<'a, 's> PluginLoadRefusalRepository<'a, Snapshot<'s>> {
    pub(crate) fn for_snapshot(snapshot: &'a Snapshot<'s>) -> Self {
        Self {
            conn: snapshot.connection(),
            _access: PhantomData,
        }
    }
}

impl<Access> PluginLoadRefusalRepository<'_, Access> {
    /// Refusals that still stand, oldest first.
    pub fn standing(&self) -> Result<Vec<PluginLoadRefusal>, OrbitError> {
        self.select("ended_at IS NULL", &[])
    }

    /// Refusals a load pass met at or after `since`, or all of them, oldest
    /// first.
    pub fn seen_since(
        &self,
        since: Option<&DateTime<Utc>>,
    ) -> Result<Vec<PluginLoadRefusal>, OrbitError> {
        match since {
            Some(since) => self.select("last_seen_at >= ?1", &[&since.to_rfc3339()]),
            None => self.select("1", &[]),
        }
    }

    fn select(
        &self,
        condition: &str,
        values: &[&dyn rusqlite::types::ToSql],
    ) -> Result<Vec<PluginLoadRefusal>, OrbitError> {
        let mut statement = self
            .conn
            .prepare(&format!(
                "SELECT {COLUMNS} FROM plugin_load_refusals WHERE {condition} \
                 ORDER BY first_seen_at, execution_id"
            ))
            .map_err(sqlite_store_error)?;
        statement
            .query_map(values, refusal_from_row)
            .map_err(sqlite_store_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)
    }
}

impl<'a, 'tx> PluginLoadRefusalRepository<'a, Tx<'tx>> {
    pub(crate) fn for_tx(tx: &'a Tx<'tx>) -> Self {
        Self {
            conn: tx.connection(),
            _access: PhantomData,
        }
    }

    /// Count one more load pass, at `at`, against the standing refusal for
    /// `reason`. `false` when none stands: the caller then writes the audit
    /// row and calls [`Self::begin`] in the same transaction.
    pub fn repeat(
        &self,
        reason: &PluginLoadRefusalReason,
        at: DateTime<Utc>,
    ) -> Result<bool, OrbitError> {
        self.conn
            .execute(
                "UPDATE plugin_load_refusals \
                 SET refused_loads = refused_loads + 1, last_seen_at = MAX(last_seen_at, ?5) \
                 WHERE plugin_name = ?1 AND check_name = ?2 AND message = ?3 \
                   AND claim_json = ?4 AND ended_at IS NULL",
                params![
                    reason.plugin_name,
                    reason.check_name,
                    reason.message,
                    reason.claim_json,
                    at.to_rfc3339(),
                ],
            )
            .map(|updated| updated > 0)
            .map_err(sqlite_store_error)
    }

    /// Record a refusal that began at `at`, under the audit row
    /// `execution_id`.
    pub fn begin(
        &self,
        reason: &PluginLoadRefusalReason,
        execution_id: &str,
        at: DateTime<Utc>,
    ) -> Result<(), OrbitError> {
        self.conn
            .execute(
                "INSERT INTO plugin_load_refusals (execution_id, plugin_name, check_name, \
                 message, claim_json, first_seen_at, last_seen_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![
                    execution_id,
                    reason.plugin_name,
                    reason.check_name,
                    reason.message,
                    reason.claim_json,
                    at.to_rfc3339(),
                ],
            )
            .map_err(sqlite_store_error)?;
        Ok(())
    }

    /// End every standing refusal of `plugin_name` that no load pass has met
    /// since `checked_at`, when the caller found the plugin not refused.
    pub fn end(&self, plugin_name: &str, checked_at: DateTime<Utc>) -> Result<usize, OrbitError> {
        self.conn
            .execute(
                "UPDATE plugin_load_refusals SET ended_at = ?2 \
                 WHERE plugin_name = ?1 AND ended_at IS NULL AND last_seen_at <= ?2",
                params![plugin_name, checked_at.to_rfc3339()],
            )
            .map_err(sqlite_store_error)
    }
}

/// Whether `plugin_load_refusals` exists in this store (migration v122).
pub(crate) fn table_exists(conn: &Connection) -> Result<bool, OrbitError> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master \
         WHERE type = 'table' AND name = 'plugin_load_refusals')",
        [],
        |row| row.get(0),
    )
    .map_err(sqlite_store_error)
}

/// Delete refusals that ended before `cutoff`, as an audit prune drops the
/// rows they began with. A standing refusal stays, however old.
pub(crate) fn delete_ended_before(conn: &Connection, cutoff: &str) -> Result<(), OrbitError> {
    if !table_exists(conn)? {
        return Ok(());
    }
    conn.execute(
        "DELETE FROM plugin_load_refusals WHERE ended_at < ?1",
        params![cutoff],
    )
    .map_err(sqlite_store_error)?;
    Ok(())
}

fn refusal_from_row(row: &Row<'_>) -> rusqlite::Result<PluginLoadRefusal> {
    let ended_at: Option<String> = row.get(8)?;
    Ok(PluginLoadRefusal {
        execution_id: row.get(0)?,
        reason: PluginLoadRefusalReason {
            plugin_name: row.get(1)?,
            check_name: row.get(2)?,
            message: row.get(3)?,
            claim_json: row.get(4)?,
        },
        first_seen_at: crate::parse_timestamp_column(&row.get::<_, String>(5)?, 5)?,
        last_seen_at: crate::parse_timestamp_column(&row.get::<_, String>(6)?, 6)?,
        refused_loads: row.get(7)?,
        ended_at: ended_at
            .map(|raw| crate::parse_timestamp_column(&raw, 8))
            .transpose()?,
    })
}
