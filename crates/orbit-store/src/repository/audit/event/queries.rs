//! Audit-event reads by id or filter, and retention pruning.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::telemetry::AuditEvent;
use rusqlite::{OptionalExtension, params};

use super::row::{AUDIT_EVENT_COLUMNS, audit_event_from_row};
use super::{AuditEventRepository, SqlParams, param_refs, since_tool_filter, where_clause};
use crate::contract::{AuditEventFilter, AuditReservationParams};
use crate::repository::audit::{self, call_key, step};
use crate::repository::plugin_load_refusal;
use crate::store::Tx;

impl AuditEventRepository<'_, Tx<'_>> {
    /// Delete audit rows with `timestamp < older_than` (except those held by
    /// an open step or a standing plugin load refusal), and the plugin load
    /// refusals that ended before it.
    pub fn prune(&self, older_than: &DateTime<Utc>) -> Result<usize, OrbitError> {
        let cutoff = older_than.to_rfc3339();
        let held = audit::held_from_pruning(self.conn)?;
        step::delete_steps_of_rows_before(self.conn, &cutoff)?;
        call_key::delete_claims_of_rows_before(self.conn, &cutoff)?;
        plugin_load_refusal::delete_ended_before(self.conn, &cutoff)?;
        let count = self
            .conn
            .execute(
                &format!("DELETE FROM audit_events WHERE timestamp < ?1 AND NOT {held}"),
                params![cutoff],
            )
            .map_err(sqlite_store_error)?;

        Ok(count)
    }
}

impl<Access> AuditEventRepository<'_, Access> {
    /// Whether a durable audit event already records this execution.
    /// Recovery uses the unique execution key to make audit replay idempotent.
    pub fn execution_exists(&self, execution_id: &str) -> Result<bool, OrbitError> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM audit_events WHERE execution_id = ?1)",
                [execution_id],
                |row| row.get(0),
            )
            .map_err(sqlite_store_error)
    }

    /// Whether the call that made `reservation` already wrote its row: the
    /// same tool and entry point, from the same process on the same host.
    /// A row under the same execution id from another tool, entry point,
    /// process or host does not count.
    pub fn completes_reservation(
        &self,
        reservation: &AuditReservationParams,
    ) -> Result<bool, OrbitError> {
        self.conn
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM audit_events
                     WHERE execution_id = ?1 AND tool_name = ?2 AND subcommand = ?3
                       AND pid = ?4 AND host IS ?5)",
                params![
                    reservation.execution_id,
                    reservation.tool_name,
                    reservation.entry_point,
                    i64::from(reservation.pid),
                    reservation.host,
                ],
                |row| row.get(0),
            )
            .map_err(sqlite_store_error)
    }

    /// Number of audit rows matching `filter`.
    pub fn count_filtered(&self, filter: &AuditEventFilter) -> Result<i64, OrbitError> {
        let (conditions, param_values) = filter_conditions(filter);
        let where_clause = where_clause(&conditions);
        let sql = format!("SELECT COUNT(*) FROM audit_events {where_clause}");
        let param_refs = param_refs(&param_values);
        self.conn
            .query_row(&sql, param_refs.as_slice(), |row| row.get(0))
            .map_err(sqlite_store_error)
    }

    /// Audit rows matching `filter`, newest first.
    pub fn list(&self, filter: &AuditEventFilter) -> Result<Vec<AuditEvent>, OrbitError> {
        let (conditions, mut param_values) = filter_conditions(filter);
        let where_clause = where_clause(&conditions);

        let limit = if filter.limit == 0 {
            1000
        } else {
            filter.limit
        };

        let sql = format!(
            "SELECT {AUDIT_EVENT_COLUMNS} \
             FROM audit_events {where_clause} ORDER BY id DESC LIMIT ?{} OFFSET ?{}",
            param_values.len() + 1,
            param_values.len() + 2
        );

        param_values.push(Box::new(limit as i64));
        param_values.push(Box::new(filter.offset as i64));

        let mut stmt = self.conn.prepare(&sql).map_err(sqlite_store_error)?;

        let param_refs = param_refs(&param_values);

        let rows = stmt
            .query_map(param_refs.as_slice(), audit_event_from_row)
            .map_err(sqlite_store_error)?;

        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)
    }

    /// One audit row by its database id.
    pub fn get(&self, id: i64) -> Result<Option<AuditEvent>, OrbitError> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {AUDIT_EVENT_COLUMNS} FROM audit_events WHERE id = ?1"
            ))
            .map_err(sqlite_store_error)?;

        let result = stmt
            .query_row(params![id], audit_event_from_row)
            .optional()
            .map_err(sqlite_store_error)?;

        Ok(result)
    }

    /// The final rows of calls with a step that has no receipt, oldest
    /// first: whether that step's change was made is unknown, so the row
    /// and its steps are kept from pruning until the step settles or the
    /// owner records what they found.
    pub fn held_by_unknown_steps(&self) -> Result<Vec<AuditEvent>, OrbitError> {
        let sql = format!(
            "SELECT {AUDIT_EVENT_COLUMNS} FROM audit_events \
             WHERE execution_id IS NOT NULL AND {} ORDER BY timestamp, id",
            step::HELD_BY_PREPARED_STEP
        );
        let mut stmt = self.conn.prepare(&sql).map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map([], audit_event_from_row)
            .map_err(sqlite_store_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)
    }

    /// Requested audit rows, newest first, optionally scoped to a workspace.
    /// Missing or pruned IDs are omitted.
    pub fn list_by_ids(
        &self,
        ids: &[i64],
        workspace_id: Option<&str>,
    ) -> Result<Vec<AuditEvent>, OrbitError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }

        let placeholders = (1..=ids.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let workspace_filter = workspace_id.map_or_else(String::new, |_| {
            format!(" AND workspace_id = ?{}", ids.len() + 1)
        });
        let sql = format!(
            "SELECT {AUDIT_EVENT_COLUMNS} FROM audit_events \
             WHERE id IN ({placeholders}){workspace_filter} ORDER BY id DESC"
        );

        let mut param_values: Vec<Box<dyn rusqlite::types::ToSql>> = ids
            .iter()
            .map(|id| Box::new(*id) as Box<dyn rusqlite::types::ToSql>)
            .collect();
        if let Some(workspace_id) = workspace_id {
            param_values.push(Box::new(workspace_id.to_string()));
        }
        let param_refs: Vec<&dyn rusqlite::types::ToSql> =
            param_values.iter().map(|value| value.as_ref()).collect();
        let mut stmt = self.conn.prepare(&sql).map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(param_refs.as_slice(), audit_event_from_row)
            .map_err(sqlite_store_error)?;

        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)
    }
}

fn filter_conditions(filter: &AuditEventFilter) -> (Vec<String>, SqlParams) {
    let (mut conditions, mut param_values) =
        since_tool_filter(filter.since.as_ref(), filter.tool_name.as_deref());
    if let Some(ref target_type) = filter.target_type {
        conditions.push(format!("target_type = ?{}", param_values.len() + 1));
        param_values.push(Box::new(target_type.clone()));
    }
    if let Some(ref target_id) = filter.target_id {
        conditions.push(format!("target_id = ?{}", param_values.len() + 1));
        param_values.push(Box::new(target_id.clone()));
    }
    if let Some(ref status) = filter.status {
        conditions.push(format!("status = ?{}", param_values.len() + 1));
        param_values.push(Box::new(status.to_string()));
    }
    if let Some(ref role) = filter.role {
        conditions.push(format!("role = ?{}", param_values.len() + 1));
        param_values.push(Box::new(role.clone()));
    }
    if let Some(ref workspace_id) = filter.workspace_id {
        conditions.push(format!("workspace_id = ?{}", param_values.len() + 1));
        param_values.push(Box::new(workspace_id.clone()));
    }
    if let Some(ref machine_id) = filter.caller_machine_id {
        conditions.push(format!("caller_machine_id = ?{}", param_values.len() + 1));
        param_values.push(Box::new(machine_id.clone()));
    }
    if let Some(ref machine_id) = filter.process_machine_id {
        conditions.push(format!("process_machine_id = ?{}", param_values.len() + 1));
        param_values.push(Box::new(machine_id.clone()));
    }
    if let Some(transport) = filter.transport {
        conditions.push(format!("transport = ?{}", param_values.len() + 1));
        param_values.push(Box::new(transport.to_string()));
    }
    if let Some(capability) = filter.capability {
        conditions.push(format!(
            "EXISTS (SELECT 1 FROM json_each(COALESCE(capabilities_json, '[]')) \
             WHERE json_each.value = ?{})",
            param_values.len() + 1
        ));
        param_values.push(Box::new(capability.to_string()));
    }
    if let Some(ref origin_session_id) = filter.origin_session_id {
        // One session can be recorded in clear and as its digest.
        let session = origin_session_id.trim();
        let digest =
            orbit_types::identity::session_id_digest(session).unwrap_or_else(|| session.to_owned());
        conditions.push(format!(
            "origin_session_id IN (?{}, ?{})",
            param_values.len() + 1,
            param_values.len() + 2
        ));
        param_values.push(Box::new(session.to_owned()));
        param_values.push(Box::new(digest));
    }
    if let Some(ref mcp_call_id) = filter.mcp_call_id {
        conditions.push(format!("mcp_call_id = ?{}", param_values.len() + 1));
        param_values.push(Box::new(mcp_call_id.clone()));
    }
    if let Some(ref job_run_id) = filter.job_run_id {
        conditions.push(format!("job_run_id = ?{}", param_values.len() + 1));
        param_values.push(Box::new(job_run_id.clone()));
    }
    if let Some(ref lease_id) = filter.lease_id {
        conditions.push(format!("lease_id = ?{}", param_values.len() + 1));
        param_values.push(Box::new(lease_id.clone()));
    }
    if let Some(before_id) = filter.before_id {
        conditions.push(format!("id < ?{}", param_values.len() + 1));
        param_values.push(Box::new(before_id));
    }
    if filter.exclude_unverified_success {
        conditions
            .push("NOT (COALESCE(role, '') = 'unverified' AND status = 'success')".to_string());
    }
    (conditions, param_values)
}
