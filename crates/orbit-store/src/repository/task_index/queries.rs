use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::task::{TaskComplexity, TaskEnvelopeV2, normalize_task_tags};
use rusqlite::{Connection, OptionalExtension, Statement, Transaction, params};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::binding::path_to_string;
use super::relations::relation_type_name;
use crate::contract::{TaskBundleBinding, WorkspaceBinding, WorkspaceCheckoutBinding};
use crate::parse_timestamp_column;

pub(super) struct TaskIndexWriter<'tx> {
    index: Statement<'tx>,
    tag: Statement<'tx>,
    relation: Statement<'tx>,
}

impl<'tx> TaskIndexWriter<'tx> {
    pub(super) fn prepare(tx: &'tx Transaction<'_>) -> Result<Self, OrbitError> {
        let index = tx
            .prepare(
                "INSERT INTO task_bundle_index (
            task_id, workspace_id, status, priority, job_run_id, created_at, updated_at, terminal_month, complexity,
            task_type
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
        ON CONFLICT(task_id) DO UPDATE SET
            workspace_id = excluded.workspace_id,
            status = excluded.status,
            priority = excluded.priority,
            job_run_id = excluded.job_run_id,
            created_at = excluded.created_at,
            updated_at = excluded.updated_at,
            terminal_month = excluded.terminal_month,
            complexity = excluded.complexity,
            task_type = excluded.task_type",
            )
            .map_err(sqlite_store_error)?;
        let tag = tx
            .prepare(
                "INSERT OR IGNORE INTO task_bundle_tags(task_id, workspace_id, tag)
             VALUES (?1, ?2, ?3)",
            )
            .map_err(sqlite_store_error)?;
        let relation = tx
            .prepare(
                "INSERT OR IGNORE INTO task_bundle_relations(
                source_task_id, workspace_id, relation_type, target_task_id
            ) VALUES (?1, ?2, ?3, ?4)",
            )
            .map_err(sqlite_store_error)?;
        Ok(Self {
            index,
            tag,
            relation,
        })
    }

    pub(super) fn write(
        &mut self,
        partition_id: &str,
        envelope: &TaskEnvelopeV2,
    ) -> Result<(), OrbitError> {
        self.index
            .execute(params![
                &envelope.id,
                partition_id,
                envelope.status.to_string(),
                envelope.priority.to_string(),
                envelope.job_run_id.as_deref(),
                envelope.created_at.to_rfc3339(),
                envelope.updated_at.to_rfc3339(),
                terminal_month(envelope.status, envelope.updated_at),
                indexed_complexity(envelope.complexity),
                envelope.task_type.to_string(),
            ])
            .map_err(sqlite_store_error)?;

        for tag in normalize_task_tags(envelope.tags.clone()) {
            self.tag
                .execute(params![&envelope.id, partition_id, &tag])
                .map_err(sqlite_store_error)?;
        }

        for relation in &envelope.relations {
            self.relation
                .execute(params![
                    &envelope.id,
                    partition_id,
                    relation_type_name(relation.relation_type),
                    &relation.target
                ])
                .map_err(sqlite_store_error)?;
        }

        Ok(())
    }
}

pub(super) fn workspace_by_orbit_dir(
    conn: &Connection,
    orbit_dir: &Path,
) -> Result<Option<WorkspaceCheckoutBinding>, OrbitError> {
    cached_optional_row(
        conn,
        "SELECT workspace_id, repo_root, workspace_path, orbit_dir, created_at, updated_at
         FROM workspace_checkout_bindings WHERE orbit_dir = ?1",
        [path_to_string(orbit_dir)],
        decode_workspace_checkout_binding,
    )
}

/// Machine-local checkout for a `repo_root` + `workspace_path` pair. Those two
/// normalized paths identify the checkout itself, so a repeat bind for the same
/// logical checkout resolves back to its existing workspace id even when the
/// caller brought a different orbit dir (ORB-10507). Ties are broken the same
/// way `find_rebind_candidates` orders candidates, so a registry that already
/// holds duplicate path rows resolves deterministically.
pub(super) fn workspace_checkout_by_paths(
    conn: &Connection,
    repo_root: &Path,
    workspace_path: &Path,
) -> Result<Option<WorkspaceCheckoutBinding>, OrbitError> {
    cached_optional_row(
        conn,
        "SELECT workspace_id, repo_root, workspace_path, orbit_dir, created_at, updated_at
         FROM workspace_checkout_bindings
         WHERE repo_root = ?1 AND workspace_path = ?2
         ORDER BY updated_at DESC, workspace_id ASC
         LIMIT 1",
        params![path_to_string(repo_root), path_to_string(workspace_path)],
        decode_workspace_checkout_binding,
    )
}

pub(super) fn workspace_by_id(
    conn: &Connection,
    partition_id: &str,
) -> Result<Option<WorkspaceBinding>, OrbitError> {
    cached_optional_row(
        conn,
        "SELECT workspace_id, slug, repo_fingerprint, created_at, updated_at
         FROM workspace_bindings WHERE workspace_id = ?1",
        [partition_id],
        decode_workspace_binding,
    )
}

pub(super) fn workspace_checkout_by_id(
    conn: &Connection,
    partition_id: &str,
) -> Result<Option<WorkspaceCheckoutBinding>, OrbitError> {
    cached_optional_row(
        conn,
        "SELECT workspace_id, repo_root, workspace_path, orbit_dir, created_at, updated_at
         FROM workspace_checkout_bindings WHERE workspace_id = ?1",
        [partition_id],
        decode_workspace_checkout_binding,
    )
}

pub(super) fn task_bundle_by_id(
    conn: &Connection,
    task_id: &str,
) -> Result<Option<TaskBundleBinding>, OrbitError> {
    cached_optional_row(
        conn,
        "SELECT task_id, workspace_id, canonical_path, created_at, updated_at
         FROM task_bundle_bindings WHERE task_id = ?1",
        [task_id],
        decode_task_bundle_binding,
    )
}

pub(super) fn task_ids_for_workspace(
    conn: &Connection,
    partition_id: &str,
) -> Result<BTreeSet<String>, OrbitError> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT task_id FROM task_bundle_bindings
             WHERE workspace_id = ?1
             ORDER BY task_id ASC",
        )
        .map_err(sqlite_store_error)?;
    let rows = stmt
        .query_map([partition_id], |row| row.get::<_, String>(0))
        .map_err(sqlite_store_error)?;
    rows.collect::<Result<BTreeSet<_>, _>>()
        .map_err(sqlite_store_error)
}

fn cached_optional_row<T, P, F>(
    conn: &Connection,
    sql: &str,
    params: P,
    f: F,
) -> Result<Option<T>, OrbitError>
where
    P: rusqlite::Params,
    F: FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
{
    conn.prepare_cached(sql)
        .map_err(sqlite_store_error)?
        .query_row(params, f)
        .optional()
        .map_err(sqlite_store_error)
}

/// Indexed form of [`TaskComplexity`]: a populated band, or `""` for unset.
/// SQL `NULL` is reserved for “column not yet backfilled”.
pub(super) fn indexed_complexity(complexity: Option<TaskComplexity>) -> String {
    complexity
        .map(|value| value.to_string())
        .unwrap_or_default()
}

pub(super) fn terminal_month(
    status: orbit_types::task::TaskStatus,
    updated_at: DateTime<Utc>,
) -> Option<String> {
    status
        .is_terminal()
        .then(|| updated_at.format("%Y-%m").to_string())
}

pub(super) fn decode_workspace_binding(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<WorkspaceBinding> {
    Ok(WorkspaceBinding {
        partition_id: row.get(0)?,
        slug: row.get(1)?,
        repo_fingerprint: row.get(2)?,
        created_at: parse_timestamp_column(&row.get::<_, String>(3)?, 3)?,
        updated_at: parse_timestamp_column(&row.get::<_, String>(4)?, 4)?,
    })
}

pub(super) fn decode_workspace_checkout_binding(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<WorkspaceCheckoutBinding> {
    Ok(WorkspaceCheckoutBinding {
        partition_id: row.get(0)?,
        repo_root: PathBuf::from(row.get::<_, String>(1)?),
        workspace_path: PathBuf::from(row.get::<_, String>(2)?),
        orbit_dir: PathBuf::from(row.get::<_, String>(3)?),
        created_at: parse_timestamp_column(&row.get::<_, String>(4)?, 4)?,
        updated_at: parse_timestamp_column(&row.get::<_, String>(5)?, 5)?,
    })
}

pub(super) fn decode_task_bundle_binding(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<TaskBundleBinding> {
    Ok(TaskBundleBinding {
        task_id: row.get(0)?,
        partition_id: row.get(1)?,
        canonical_path: PathBuf::from(row.get::<_, String>(2)?),
        created_at: parse_timestamp_column(&row.get::<_, String>(3)?, 3)?,
        updated_at: parse_timestamp_column(&row.get::<_, String>(4)?, 4)?,
    })
}
