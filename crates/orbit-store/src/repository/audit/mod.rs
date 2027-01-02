//! Concrete repositories for command audit events (`audit_events`), the
//! reservations mutating tool calls make before they run
//! (`audit_reservations`), the reports a run's caller makes of calls that ran
//! in the caller (`caller_reports`), the commit steps a reserved call records
//! (`audit_steps`), the keys callers claim for their calls
//! (`audit_call_keys`), and v2 workflow audit envelopes (`v2_audit_events`).

mod bundle_write;
pub(crate) mod call_key;
pub(crate) mod caller_report;
mod effect;
pub(crate) mod event;
pub(crate) mod reservation;
pub(crate) mod step;
pub(crate) mod v2;

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;
use rusqlite::types::ToSql;

use crate::repository::plugin_load_refusal;

pub use call_key::AuditCallKeyRepository;
pub use caller_report::CallerReportRepository;
pub use event::AuditEventRepository;
pub use reservation::AuditReservationRepository;
pub use step::AuditStepRepository;
pub use v2::V2AuditRepository;

/// Tables whose rows accompany an `audit_events` row by `execution_id`.
const PRUNED_COMPANION_TABLES: [&str; 2] = ["audit_steps", "audit_call_keys"];

pub(super) type SqlParams = Vec<Box<dyn ToSql>>;

/// The SQL condition, on an `audit_events` row, that keeps it from pruning:
/// a prepared step of its call ([`step::HELD_BY_PREPARED_STEP`]) or, when
/// this store has `plugin_load_refusals`, a standing plugin load refusal
/// ([`plugin_load_refusal::HELD_BY_STANDING_REFUSAL`]). Parenthesised so
/// every prune, preview and companion cleanup writes `AND NOT {held}` and
/// agrees on which rows stay.
pub(crate) fn held_from_pruning(conn: &Connection) -> Result<String, OrbitError> {
    if plugin_load_refusal::table_exists(conn)? {
        Ok(format!(
            "({} OR {})",
            step::HELD_BY_PREPARED_STEP,
            plugin_load_refusal::HELD_BY_STANDING_REFUSAL
        ))
    } else {
        Ok(format!("({})", step::HELD_BY_PREPARED_STEP))
    }
}

/// Delete the steps and key claims of the calls whose final rows fall before
/// `cutoff`, ahead of pruning those rows. A call still reserved has no final
/// row and is never removed, and a row kept from pruning (by a prepared step
/// or a standing plugin load refusal) keeps its steps and key claim.
pub(crate) fn delete_companions_before(conn: &Connection, cutoff: &str) -> Result<(), OrbitError> {
    let held = held_from_pruning(conn)?;
    for table in PRUNED_COMPANION_TABLES {
        conn.execute(
            &format!(
                "DELETE FROM {table} WHERE execution_id IN (
                     SELECT execution_id FROM audit_events
                     WHERE timestamp < ?1 AND NOT {held})"
            ),
            [cutoff],
        )
        .map_err(sqlite_store_error)?;
    }
    Ok(())
}

/// Delete the steps and key claims of the calls whose final rows were just
/// pruned.
pub(crate) fn delete_companions_of(
    conn: &Connection,
    execution_ids: &[String],
) -> Result<(), OrbitError> {
    if execution_ids.is_empty() {
        return Ok(());
    }
    for table in PRUNED_COMPANION_TABLES {
        let mut statement = conn
            .prepare(&format!("DELETE FROM {table} WHERE execution_id = ?1"))
            .map_err(sqlite_store_error)?;
        for execution_id in execution_ids {
            statement
                .execute([execution_id])
                .map_err(sqlite_store_error)?;
        }
    }
    Ok(())
}

/// Shared `timestamp >= since` then `tool_name = tool` predicates and their
/// bind parameters, so list, counts and duration samples select one population.
/// Callers append further predicates numbering binds from `params.len() + 1`.
pub(super) fn since_tool_filter(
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
pub(super) fn where_clause(conditions: &[String]) -> String {
    if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    }
}

pub(super) fn param_refs(params: &SqlParams) -> Vec<&dyn ToSql> {
    params.iter().map(AsRef::as_ref).collect()
}
