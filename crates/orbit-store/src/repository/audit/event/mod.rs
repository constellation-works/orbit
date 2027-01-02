//! Concrete repository for command audit events (`audit_events`).
//!
//! Reached through [`Snapshot::audit_event`] (read-only) and
//! [`Tx::audit_event`] (read-write inside [`crate::Store::write`]).
//!
//! L-0009: callers should reach audit data via `orbit audit list --json` —
//! `<workspace>/.orbit/orbit.db` (and -shm/-wal siblings) is an abandoned
//! leftover from pre-two-root binaries, not a mirror of the canonical global
//! `~/.orbit/orbit.db`. The CLI and runtime always use the global store.
//!
//! `row` hydrates full event rows; `insert` writes them (and owns the narrow
//! migration-free `append_at_path` path for foreign-generation readers and
//! checkout-rebind recovery); `queries` reads by id or filter and prunes;
//! `stats` and `aggregates` back the reporting surfaces.

mod aggregates;
mod insert;
mod queries;
mod row;
mod stats;

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use rusqlite::Connection;
use rusqlite::types::ToSql;
use std::marker::PhantomData;

use crate::contract::{AuditEventInsertParams, AuditInvocationFields};
use crate::store::{Snapshot, Tx};

pub(crate) use insert::{
    append_at_path, complete_reserved_at_path, insert_on_connection, reserve_at_path,
};
pub(crate) use row::{AUDIT_EVENT_COLUMNS, audit_event_from_row};

type SqlParams = Vec<Box<dyn ToSql>>;

/// Concrete command audit-event repository scoped to a [`Snapshot`] (read-only)
/// or a [`Tx`] (read-write).
pub struct AuditEventRepository<'a, Access> {
    conn: &'a Connection,
    _access: PhantomData<&'a Access>,
}

impl<'a, 's> AuditEventRepository<'a, Snapshot<'s>> {
    pub(crate) fn for_snapshot(snapshot: &'a Snapshot<'s>) -> Self {
        Self {
            conn: snapshot.connection(),
            _access: PhantomData,
        }
    }
}

impl<'a, 'tx> AuditEventRepository<'a, Tx<'tx>> {
    pub(crate) fn for_tx(tx: &'a Tx<'tx>) -> Self {
        Self {
            conn: tx.connection(),
            _access: PhantomData,
        }
    }

    /// Insert one canonical audit row inside the caller's write transaction.
    pub fn insert(&self, params: &AuditEventInsertParams) -> Result<(), OrbitError> {
        insert::insert_on_connection(self.conn, params, AuditInvocationFields::default())
    }

    /// Insert one canonical audit row with the transport-neutral invocation
    /// fields carried by a tool session.
    pub fn insert_with_invocation(
        &self,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError> {
        insert::insert_on_connection(self.conn, params, invocation)
    }
}

/// Shared `timestamp >= since` then `tool_name = tool` predicates and their
/// bind parameters, so list, counts and duration samples select one population.
/// Callers append further predicates numbering binds from `params.len() + 1`.
fn since_tool_filter(
    since: Option<&DateTime<Utc>>,
    tool: Option<&str>,
) -> (Vec<String>, SqlParams) {
    let mut conditions = Vec::new();
    let mut params: SqlParams = Vec::new();
    if let Some(since) = since {
        conditions.push(format!("timestamp >= ?{}", params.len() + 1));
        params.push(Box::new(since.to_rfc3339()));
    }
    if let Some(tool) = tool {
        conditions.push(format!("tool_name = ?{}", params.len() + 1));
        params.push(Box::new(tool.to_string()));
    }
    (conditions, params)
}

/// `WHERE a AND b`, or the empty string when there are no predicates.
fn where_clause(conditions: &[String]) -> String {
    if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    }
}

fn param_refs(params: &SqlParams) -> Vec<&dyn ToSql> {
    params.iter().map(|b| b.as_ref()).collect()
}
