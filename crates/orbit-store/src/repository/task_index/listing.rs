//! Generated-index reads behind bounded task listing.
//!
//! Listing validates the index against every registered envelope first
//! (`repository::task_bundle::TaskIndexSelector`), then lets SQL answer the predicates the
//! composite indexes cover — status, priority, job run, tags, parent,
//! continuation — together with ordering and `LIMIT`, so a page costs the
//! freshness scan plus the selected rows rather than every envelope in the
//! workspace.

use orbit_common::OrbitError;
use orbit_common::fs::io::hold_step;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::task::{TaskStatus, task_id_prefix};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params_from_iter};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::change_stamps::read_task_change_stamps;
use super::partition_id::validate_partition_id;
use super::store::TaskRegistryStore;
use crate::contract::{
    IndexedTaskRow, TaskChangeStamp, TaskIndexFilter, TaskIndexKey, TaskIndexSelection,
};

/// Terminal statuses in the order bound by index queries.
const TERMINAL_STATUSES: [TaskStatus; 3] =
    [TaskStatus::Done, TaskStatus::Archived, TaskStatus::Rejected];

/// Bound at most this many ids per `IN (...)` list; well under SQLite's
/// default variable limit.
pub(crate) const ID_CHUNK: usize = 500;

impl TaskRegistryStore {
    /// Every index row of a workspace with listing and defect projection
    /// fields, for the freshness scan to compare against envelopes.
    pub fn indexed_task_rows_for_workspace(
        &self,
        partition_id: &str,
    ) -> Result<BTreeMap<String, IndexedTaskRow>, OrbitError> {
        self.indexed_task_rows(partition_id, &[])
    }

    /// The index rows of a workspace whose status is one of `statuses`, or
    /// every row when it is empty. The status index selects them, so a
    /// narrowed read never walks the rows it leaves out.
    pub(crate) fn indexed_task_rows(
        &self,
        partition_id: &str,
        statuses: &[TaskStatus],
    ) -> Result<BTreeMap<String, IndexedTaskRow>, OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        let (status_predicate, values) = indexed_status_sql(&partition_id, statuses);
        let conn = self.read()?;
        let task_type = self.task_type_projection(&conn, "i")?;
        // The unary `+` keeps the planner off `(workspace_id, tag, task_id)`
        // for the tag probe. With that index every task row rescanned all of
        // the workspace's tags: about 2.4 s per call on a 4,700-task
        // workspace, against about 15 ms through the `(task_id, tag)` key.
        let mut stmt = conn
            .prepare(&format!(
                "SELECT i.task_id, i.status, i.priority, i.job_run_id, i.created_at, i.updated_at, t.tag, r.target_task_id, {task_type}
                 FROM task_bundle_index i
                 LEFT JOIN task_bundle_tags t ON t.task_id = i.task_id AND +t.workspace_id = i.workspace_id
                 LEFT JOIN task_bundle_relations r ON r.source_task_id = i.task_id AND r.relation_type = 'child_of'
                 WHERE i.workspace_id = ?{status_predicate}"
            ))
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(params_from_iter(values.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    IndexedTaskRow {
                        status: row.get(1)?,
                        priority: row.get(2)?,
                        task_type: row.get(8)?,
                        job_run_id: row.get(3)?,
                        created_at: row.get(4)?,
                        updated_at: row.get(5)?,
                        tags: BTreeSet::new(),
                        child_of_targets: BTreeSet::new(),
                    },
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            })
            .map_err(sqlite_store_error)?;
        // One statement keeps scalar fields, tags and parent targets in the
        // same SQLite snapshot when a writer replaces them in a transaction.
        let mut indexed = BTreeMap::new();
        for row in rows {
            let (task_id, row, tag, parent) = row.map_err(sqlite_store_error)?;
            let entry = indexed.entry(task_id).or_insert(row);
            if let Some(tag) = tag {
                entry.tags.insert(tag);
            }
            if let Some(parent) = parent {
                entry.child_of_targets.insert(parent);
            }
        }
        Ok(indexed)
    }

    /// The index's `task_type` as a selectable expression for `alias`.
    ///
    /// A registry opened read-only may predate the column, which registry
    /// migration 2 adds. It then projects `NULL`, the unset type an
    /// older writer leaves, so the freshness scan treats every row as stale
    /// instead of failing the read.
    pub(super) fn task_type_projection(
        &self,
        conn: &Connection,
        alias: &str,
    ) -> Result<String, OrbitError> {
        if self.index_has_task_type(conn)? {
            Ok(format!("{alias}.task_type"))
        } else {
            Ok("NULL".to_string())
        }
    }

    /// Whether `task_bundle_index` has the `task_type` column. Only a registry
    /// below migration 2 can lack it.
    pub(super) fn index_has_task_type(&self, conn: &Connection) -> Result<bool, OrbitError> {
        if self.db.ledger_version() >= 2 {
            return Ok(true);
        }
        let mut stmt = conn
            .prepare("PRAGMA table_info(task_bundle_index)")
            .map_err(sqlite_store_error)?;
        let columns = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(sqlite_store_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)?;
        Ok(columns.iter().any(|column| column == "task_type"))
    }

    /// Ids the index selects for `filter`, newest first with task ID ascending
    /// for ties; with `terminal_last`, tasks in a terminal status follow the
    /// rest in that same order. `limit` bounds the ids; the total is the number
    /// of rows the filter matched regardless of it.
    ///
    /// A boundary section that runs it reports the time as its `index query`
    /// step ([`hold_step`]).
    pub fn indexed_task_selection(
        &self,
        partition_id: &str,
        filter: &TaskIndexFilter,
        terminal_last: bool,
        limit: Option<usize>,
    ) -> Result<TaskIndexSelection, OrbitError> {
        hold_step("index query", || {
            self.select_indexed_tasks(partition_id, filter, terminal_last, limit)
        })
    }

    fn select_indexed_tasks(
        &self,
        partition_id: &str,
        filter: &TaskIndexFilter,
        terminal_last: bool,
        limit: Option<usize>,
    ) -> Result<TaskIndexSelection, OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        let (predicate, mut values) = index_filter_sql(&partition_id, filter);
        let conn = self.read()?;

        let total = match limit {
            Some(_) => {
                let count: i64 = conn
                    .query_row(
                        &format!("SELECT COUNT(*) FROM task_bundle_index WHERE {predicate}"),
                        params_from_iter(values.iter()),
                        |row| row.get(0),
                    )
                    .map_err(sqlite_store_error)?;
                Some(usize::try_from(count).map_err(|e| OrbitError::Store(e.to_string()))?)
            }
            None => None,
        };

        let mut sql = format!(
            "SELECT task_id, created_at, status FROM task_bundle_index WHERE {predicate} ORDER BY "
        );
        if terminal_last {
            sql.push_str("(status IN (");
            push_placeholders(&mut sql, TERMINAL_STATUSES.len());
            sql.push_str(")) ASC, ");
            values.extend(
                TERMINAL_STATUSES
                    .iter()
                    .map(|status| Value::Text(status.to_string())),
            );
        }
        sql.push_str("created_at DESC, task_id ASC");
        if let Some(limit) = limit {
            sql.push_str(" LIMIT ?");
            values.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
        }
        let mut stmt = conn.prepare(&sql).map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(params_from_iter(values.iter()), |row| {
                Ok(TaskIndexKey {
                    task_id: row.get(0)?,
                    created_at: row.get(1)?,
                    status: row.get(2)?,
                })
            })
            .map_err(sqlite_store_error)?;
        let rows = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)?;
        let total = total.unwrap_or(rows.len());
        Ok(TaskIndexSelection { rows, total })
    }

    /// Status projection for one listing: every indexed task in
    /// `partition_id` plus each of `targets` wherever it is registered, so
    /// dependency and relation labels resolve across workspaces without
    /// projecting the whole registry.
    ///
    /// When `targets` is small (non-empty and at most `ID_CHUNK` ids) the
    /// workspace step selects only those ids
    /// (`WHERE workspace_id = ?1 AND task_id IN (...)`, chunked) instead of
    /// every indexed task of the workspace, so a lookup for `k` targets
    /// returns at most `k` rows in total: the workspace hits, the
    /// cross-workspace hits for the remainder, and at most one
    /// representative per still-missing prefix. An empty target set and a
    /// large set keep the whole-workspace query, whose callers rely on the
    /// full workspace projection.
    ///
    /// Prefix knowledge is derived from a projection's keys
    /// (`TaskReferenceIndex`), so a missing target under a prefix this
    /// workspace does not use is represented by one arbitrary indexed task of
    /// that prefix. The label then stays `missing`, as it is under the global
    /// projection, instead of becoming "not verifiable here".
    pub fn task_status_index_for(
        &self,
        partition_id: &str,
        targets: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, TaskStatus>, OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        let conn = self.read()?;
        let mut statuses = BTreeMap::new();

        if targets.is_empty() || targets.len() > ID_CHUNK {
            let mut stmt = conn
                .prepare("SELECT task_id, status FROM task_bundle_index WHERE workspace_id = ?1")
                .map_err(sqlite_store_error)?;
            let rows = stmt
                .query_map([&partition_id], decode_status_row)
                .map_err(sqlite_store_error)?;
            collect_statuses(rows, &mut statuses)?;
        } else {
            let target_ids = targets.iter().cloned().collect::<Vec<_>>();
            for chunk in target_ids.chunks(ID_CHUNK) {
                let mut sql = String::from(
                    "SELECT task_id, status FROM task_bundle_index WHERE workspace_id = ? AND task_id IN (",
                );
                push_placeholders(&mut sql, chunk.len());
                sql.push(')');
                let mut values = vec![partition_id.clone()];
                values.extend(chunk.iter().cloned());
                let mut stmt = conn.prepare(&sql).map_err(sqlite_store_error)?;
                let rows = stmt
                    .query_map(params_from_iter(values.iter()), decode_status_row)
                    .map_err(sqlite_store_error)?;
                collect_statuses(rows, &mut statuses)?;
            }
        }

        let missing = targets
            .iter()
            .filter(|target| !statuses.contains_key(*target))
            .cloned()
            .collect::<Vec<_>>();
        for chunk in missing.chunks(ID_CHUNK) {
            let mut sql =
                String::from("SELECT task_id, status FROM task_bundle_index WHERE task_id IN (");
            push_placeholders(&mut sql, chunk.len());
            sql.push(')');
            let mut stmt = conn.prepare(&sql).map_err(sqlite_store_error)?;
            let rows = stmt
                .query_map(params_from_iter(chunk.iter()), decode_status_row)
                .map_err(sqlite_store_error)?;
            collect_statuses(rows, &mut statuses)?;
        }

        let mut known_prefixes = statuses
            .keys()
            .filter_map(|id| task_id_prefix(id))
            .map(ToOwned::to_owned)
            .collect::<BTreeSet<_>>();
        for target in &missing {
            if statuses.contains_key(target) {
                continue;
            }
            let Some(prefix) = task_id_prefix(target) else {
                continue;
            };
            if !known_prefixes.insert(prefix.to_owned()) {
                continue;
            }
            if let Some((task_id, status)) = representative_of_prefix(&conn, prefix)? {
                statuses.insert(task_id, status);
            }
        }
        Ok(statuses)
    }
}

impl TaskRegistryStore {
    /// Every indexed task of `partition_id` with its status and last update,
    /// read from the generated index alone. A change watcher compares two
    /// reads; the index row is rewritten with its envelope on every commit,
    /// whichever process made it.
    ///
    /// Writable registries return the same snapshot until another connection
    /// commits. A failed read leaves that snapshot in place and returns the
    /// error. Read-only registries read the index directly.
    pub fn task_change_stamps(
        &self,
        partition_id: &str,
    ) -> Result<Arc<Vec<TaskChangeStamp>>, OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        // Read-only admission may have fallen back to an immutable main-file
        // connection on a mount without writable WAL sidecars. Preserve that
        // connection's read semantics instead of requiring another live one.
        if self.is_read_only()? {
            let conn = self.read()?;
            return Ok(Arc::new(read_task_change_stamps(&conn, &partition_id)?));
        }
        self.change_stamps
            .change_stamps_for(&self.db, &partition_id)
    }
}

/// `AND i.status IN (...)` for `statuses`, empty for none, with the values a
/// statement binds: the workspace first, then the statuses.
pub(super) fn indexed_status_sql(
    partition_id: &str,
    statuses: &[TaskStatus],
) -> (String, Vec<Value>) {
    let mut sql = String::new();
    let mut values = vec![Value::Text(partition_id.to_owned())];
    if !statuses.is_empty() {
        sql.push_str(" AND i.status IN (");
        push_placeholders(&mut sql, statuses.len());
        sql.push(')');
        values.extend(
            statuses
                .iter()
                .map(|status| Value::Text(status.to_string())),
        );
    }
    (sql, values)
}

/// `WHERE` predicate and its bound values for `filter` within one workspace.
fn index_filter_sql(partition_id: &str, filter: &TaskIndexFilter) -> (String, Vec<Value>) {
    let mut sql = String::from("workspace_id = ?");
    let mut values = vec![Value::Text(partition_id.to_owned())];
    if !filter.statuses.is_empty() {
        sql.push_str(" AND status IN (");
        push_placeholders(&mut sql, filter.statuses.len());
        sql.push(')');
        values.extend(
            filter
                .statuses
                .iter()
                .map(|status| Value::Text(status.to_string())),
        );
    }
    if let Some(priority) = filter.priority {
        sql.push_str(" AND priority = ?");
        values.push(Value::Text(priority.to_string()));
    }
    if let Some(job_run_id) = &filter.job_run_id {
        sql.push_str(" AND job_run_id = ?");
        values.push(Value::Text(job_run_id.clone()));
    }
    for tag in &filter.tags {
        sql.push_str(
            " AND EXISTS (SELECT 1 FROM task_bundle_tags t
                WHERE t.task_id = task_bundle_index.task_id AND t.tag = ?)",
        );
        values.push(Value::Text(tag.clone()));
    }
    if !filter.any_tags.is_empty() {
        // An uncorrelated list through `idx_task_bundle_tags_workspace_tag`
        // reads only the tagged rows; a correlated `EXISTS` probes every
        // workspace row instead, which costs more than the whole selection.
        sql.push_str(
            " AND task_id IN (SELECT t.task_id FROM task_bundle_tags t
                WHERE t.workspace_id = ? AND t.tag IN (",
        );
        push_placeholders(&mut sql, filter.any_tags.len());
        sql.push_str("))");
        values.push(Value::Text(partition_id.to_owned()));
        values.extend(filter.any_tags.iter().cloned().map(Value::Text));
    }
    if let Some(parent_id) = &filter.parent_id {
        sql.push_str(
            " AND EXISTS (SELECT 1 FROM task_bundle_relations r
                WHERE r.source_task_id = task_bundle_index.task_id
                AND r.relation_type = 'child_of' AND r.target_task_id = ?)",
        );
        values.push(Value::Text(parent_id.clone()));
    }
    if let Some((created_at, task_id)) = &filter.scan_before {
        // The freshness scan proved each row's `created_at` is the envelope's
        // own `to_rfc3339()`, so the stored strings order like the instants.
        sql.push_str(" AND (created_at < ? OR (created_at = ? AND task_id > ?))");
        let created_at = created_at.to_rfc3339();
        values.push(Value::Text(created_at.clone()));
        values.push(Value::Text(created_at));
        values.push(Value::Text(task_id.clone()));
    }
    if !filter.excluded_ids.is_empty() {
        sql.push_str(" AND task_id NOT IN (");
        push_placeholders(&mut sql, filter.excluded_ids.len());
        sql.push(')');
        values.extend(filter.excluded_ids.iter().cloned().map(Value::Text));
    }
    (sql, values)
}

pub(super) fn push_placeholders(sql: &mut String, count: usize) {
    for index in 0..count {
        if index > 0 {
            sql.push_str(", ");
        }
        sql.push('?');
    }
}

fn decode_status_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, String)> {
    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
}

fn collect_statuses(
    rows: impl Iterator<Item = rusqlite::Result<(String, String)>>,
    statuses: &mut BTreeMap<String, TaskStatus>,
) -> Result<(), OrbitError> {
    for row in rows {
        let (task_id, raw_status) = row.map_err(sqlite_store_error)?;
        statuses.insert(
            task_id.clone(),
            parse_indexed_status(&task_id, &raw_status)?,
        );
    }
    Ok(())
}

pub(super) fn parse_indexed_status(
    task_id: &str,
    raw_status: &str,
) -> Result<TaskStatus, OrbitError> {
    raw_status.parse::<TaskStatus>().map_err(|e| {
        OrbitError::Store(format!(
            "invalid indexed status '{raw_status}' for task '{task_id}': {e}"
        ))
    })
}

/// One indexed task whose id starts with `<prefix>-`, if any. Task ids are
/// `<prefix>-<digits>` and `.` follows `-` in byte order, so the half-open
/// range covers exactly that prefix on the primary key.
fn representative_of_prefix(
    conn: &Connection,
    prefix: &str,
) -> Result<Option<(String, TaskStatus)>, OrbitError> {
    let row = conn
        .query_row(
            "SELECT task_id, status FROM task_bundle_index
             WHERE task_id >= ?1 AND task_id < ?2
             LIMIT 1",
            [format!("{prefix}-"), format!("{prefix}.")],
            decode_status_row,
        )
        .optional()
        .map_err(sqlite_store_error)?;
    row.map(|(task_id, raw_status)| {
        let status = parse_indexed_status(&task_id, &raw_status)?;
        Ok((task_id, status))
    })
    .transpose()
}
