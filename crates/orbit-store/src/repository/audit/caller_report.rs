//! Concrete repository for caller reports (`caller_reports`): what a run's
//! caller said about one invocation that ran in the caller, as the run's host
//! stored it. Kept apart from `audit_events`, so every reader of recorded
//! rows reads only what Orbit recorded itself.
//!
//! Reached through [`Snapshot::caller_report`] (read-only) and
//! [`Tx::caller_report`] (read-write inside [`crate::Store::write`]).

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::telemetry::AuditEventStatus;
use rusqlite::types::ToSql;
use rusqlite::{Connection, Row, params};
use std::marker::PhantomData;

use crate::contract::{CallerReport, CallerReportFilter, CallerReportParams, CallerReportStored};
use crate::now_string;
use crate::store::{Snapshot, Tx};

/// The columns a report is stored and read with, after `id` and `timestamp`.
const COLUMNS: &str = "execution_id, report_scope, report_key, command, subcommand, tool_name, \
     target_type, target_id, role, status, exit_code, duration_ms, working_directory, \
     arguments_json, error_message, host, pid, peer_pid, workspace_id, task_id, job_run_id, \
     activity_id";

/// Concrete caller-report repository scoped to a [`Snapshot`] (read-only) or
/// a [`Tx`] (read-write).
pub struct CallerReportRepository<'a, Access> {
    conn: &'a Connection,
    _access: PhantomData<&'a Access>,
}

impl<'a, 's> CallerReportRepository<'a, Snapshot<'s>> {
    pub(crate) fn for_snapshot(snapshot: &'a Snapshot<'s>) -> Self {
        Self {
            conn: snapshot.connection(),
            _access: PhantomData,
        }
    }
}

impl<'a, 'tx> CallerReportRepository<'a, Tx<'tx>> {
    pub(crate) fn for_tx(tx: &'a Tx<'tx>) -> Self {
        Self {
            conn: tx.connection(),
            _access: PhantomData,
        }
    }

    /// Store `report`, stamped now, unless a report under the same scope and
    /// key is already stored.
    pub fn insert(&self, report: &CallerReportParams) -> Result<CallerReportStored, OrbitError> {
        let inserted = self
            .conn
            .execute(
                &format!(
                    "INSERT INTO caller_reports (timestamp, {COLUMNS})
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                             ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23)
                     ON CONFLICT(report_scope, report_key) DO NOTHING"
                ),
                params![
                    now_string(),
                    report.execution_id,
                    report.report_scope,
                    report.report_key,
                    report.command,
                    report.subcommand,
                    report.tool_name,
                    report.target_type,
                    report.target_id,
                    report.role,
                    report.status.to_string(),
                    report.exit_code,
                    report.duration_ms,
                    report.working_directory,
                    report.arguments_json,
                    report.error_message,
                    report.host,
                    i64::from(report.pid),
                    report.peer_pid.map(i64::from),
                    report.workspace_id,
                    report.task_id,
                    report.job_run_id,
                    report.activity_id,
                ],
            )
            .map_err(sqlite_store_error)?;
        Ok(if inserted == 1 {
            CallerReportStored::Stored
        } else {
            CallerReportStored::AlreadyStored
        })
    }

    /// Delete reports stored before `older_than`; how many went.
    pub fn prune(&self, older_than: &DateTime<Utc>) -> Result<usize, OrbitError> {
        self.conn
            .execute(
                "DELETE FROM caller_reports WHERE timestamp < ?1",
                params![older_than.to_rfc3339()],
            )
            .map_err(sqlite_store_error)
    }
}

impl<Access> CallerReportRepository<'_, Access> {
    /// Reports `filter` selects, newest first.
    pub fn list(&self, filter: &CallerReportFilter) -> Result<Vec<CallerReport>, OrbitError> {
        let (mut conditions, mut values) =
            since_tool(filter.since.as_ref(), filter.tool_name.as_deref());
        if let Some(before_id) = filter.before_id {
            conditions.push(format!("id < ?{}", values.len() + 1));
            values.push(Box::new(before_id));
        }
        let limit = if filter.limit == 0 {
            -1
        } else {
            i64::try_from(filter.limit).unwrap_or(i64::MAX)
        };
        let sql = format!(
            "SELECT id, timestamp, {COLUMNS} FROM caller_reports {} ORDER BY id DESC LIMIT ?{}",
            where_clause(&conditions),
            values.len() + 1
        );
        values.push(Box::new(limit));
        let refs: Vec<&dyn ToSql> = values.iter().map(AsRef::as_ref).collect();
        let mut statement = self.conn.prepare(&sql).map_err(sqlite_store_error)?;
        let rows = statement
            .query_map(refs.as_slice(), report_from_row)
            .map_err(sqlite_store_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)
    }

    /// How many reports were stored since `since`, for `tool` when named.
    pub fn count(
        &self,
        since: Option<&DateTime<Utc>>,
        tool: Option<&str>,
    ) -> Result<i64, OrbitError> {
        let (conditions, values) = since_tool(since, tool);
        let sql = format!(
            "SELECT COUNT(*) FROM caller_reports {}",
            where_clause(&conditions)
        );
        let refs: Vec<&dyn ToSql> = values.iter().map(AsRef::as_ref).collect();
        self.conn
            .query_row(&sql, refs.as_slice(), |row| row.get(0))
            .map_err(sqlite_store_error)
    }
}

type SqlParams = Vec<Box<dyn ToSql>>;

fn since_tool(since: Option<&DateTime<Utc>>, tool: Option<&str>) -> (Vec<String>, SqlParams) {
    let mut conditions = Vec::new();
    let mut values: SqlParams = Vec::new();
    if let Some(since) = since {
        conditions.push(format!("timestamp >= ?{}", values.len() + 1));
        values.push(Box::new(since.to_rfc3339()));
    }
    if let Some(tool) = tool {
        conditions.push(format!("tool_name = ?{}", values.len() + 1));
        values.push(Box::new(tool.to_string()));
    }
    (conditions, values)
}

fn where_clause(conditions: &[String]) -> String {
    if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    }
}

fn report_from_row(row: &Row<'_>) -> rusqlite::Result<CallerReport> {
    let timestamp = crate::parse_timestamp_column(&row.get::<_, String>(1)?, 1)?;
    let status_raw: String = row.get(11)?;
    let status = status_raw.parse::<AuditEventStatus>().map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            11,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{error} ({status_raw})"),
            )),
        )
    })?;
    let pid: i64 = row.get(18)?;
    let peer_pid: Option<i64> = row.get(19)?;
    Ok(CallerReport {
        id: row.get(0)?,
        timestamp,
        report: CallerReportParams {
            execution_id: row.get(2)?,
            report_scope: row.get(3)?,
            report_key: row.get(4)?,
            command: row.get(5)?,
            subcommand: row.get(6)?,
            tool_name: row.get(7)?,
            target_type: row.get(8)?,
            target_id: row.get(9)?,
            role: row.get(10)?,
            status,
            exit_code: row.get(12)?,
            duration_ms: row.get(13)?,
            working_directory: row.get(14)?,
            arguments_json: row.get(15)?,
            error_message: row.get(16)?,
            host: row.get(17)?,
            pid: u32::try_from(pid).unwrap_or(0),
            peer_pid: peer_pid.and_then(|pid| u32::try_from(pid).ok()),
            workspace_id: row.get(20)?,
            task_id: row.get(21)?,
            job_run_id: row.get(22)?,
            activity_id: row.get(23)?,
        },
    })
}
