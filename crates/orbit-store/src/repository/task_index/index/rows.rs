//! Task index rows: replacement from bundle envelopes and the status,
//! complexity and version projections read from them.

use chrono::{DateTime, Utc};
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{
    TaskEnvelopeV2, TaskStatus, TaskType, complexity_bucket, complexity_bucket_ord,
    normalize_task_tags,
};
use rusqlite::{Transaction, params_from_iter};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::contract::{
    TaskCompletionByComplexity, TaskDefectFiling, TaskIndexFilter, TaskTerminalTransition,
};
use crate::repository::task_index::partition_id::validate_partition_id;
use crate::repository::task_index::queries::{
    TaskIndexWriter, indexed_complexity, task_bundle_by_id, task_ids_for_workspace, terminal_month,
};
use crate::repository::task_index::relations::{
    relation_type_name, validate_replacement_relations,
};
use crate::repository::task_index::store::TaskRegistryStore;

/// Most tasks one write transaction of an automatic index rebuild touches. The
/// transaction holds the registry's only write lock, which task writes in every
/// process wait up to five seconds for before their own index row is dropped.
const REBUILD_BATCH_TASKS: usize = 64;

/// Longest a rebuild leaves the write lock free between two batches. SQLite's
/// busy handler sleeps at most this long between its attempts, so a longer
/// pause would let no further waiter in.
const MAX_REBUILD_PAUSE: Duration = Duration::from_millis(100);

/// Identifiers named in one side of an index mismatch. The rest of a large
/// registry is a count, so one repair failure cannot write both sets into a
/// log line.
const MAX_REPORTED_ID_DIFFS: usize = 10;

/// Snapshot of a workspace's stored SQLite index, tag and relation rows taken
/// before a read-triggered bundle scan, used inside each rebuild write
/// transaction to leave concurrently updated tasks untouched without probing
/// the filesystem under the write lock.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WorkspaceIndexSnapshot {
    tasks: BTreeMap<String, WorkspaceTaskIndexState>,
}

impl WorkspaceIndexSnapshot {
    fn task(&self, task_id: &str) -> Option<&WorkspaceTaskIndexState> {
        self.tasks.get(task_id)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct WorkspaceTaskIndexState {
    index: Option<WorkspaceTaskIndexRow>,
    tags: BTreeSet<String>,
    relations: BTreeSet<(String, String)>,
}

impl WorkspaceTaskIndexState {
    fn from_envelope(envelope: &TaskEnvelopeV2) -> Self {
        Self {
            index: Some(WorkspaceTaskIndexRow {
                status: envelope.status.to_string(),
                priority: envelope.priority.to_string(),
                job_run_id: envelope.job_run_id.clone(),
                created_at: envelope.created_at.to_rfc3339(),
                updated_at: envelope.updated_at.to_rfc3339(),
                terminal_month: terminal_month(envelope.status, envelope.updated_at),
                complexity: Some(indexed_complexity(envelope.complexity)),
                task_type: Some(envelope.task_type.to_string()),
            }),
            tags: normalize_task_tags(envelope.tags.clone())
                .into_iter()
                .collect(),
            relations: envelope
                .relations
                .iter()
                .map(|relation| {
                    (
                        relation_type_name(relation.relation_type).to_string(),
                        relation.target.clone(),
                    )
                })
                .collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkspaceTaskIndexRow {
    status: String,
    priority: String,
    job_run_id: Option<String>,
    created_at: String,
    updated_at: String,
    terminal_month: Option<String>,
    complexity: Option<String>,
    task_type: Option<String>,
}

impl TaskRegistryStore {
    pub fn replace_task_index(
        &self,
        partition_id: &str,
        envelope: &TaskEnvelopeV2,
    ) -> Result<(), OrbitError> {
        self.replace_task_indexes(partition_id, std::slice::from_ref(envelope))
    }

    /// Replace the index rows for exactly `envelopes` in one transaction,
    /// leaving every other task's rows in the workspace untouched.
    ///
    /// The partial counterpart of
    /// [`replace_workspace_task_indexes`](Self::replace_workspace_task_indexes):
    /// a repair pass that could only read some of a workspace's bundles has to
    /// reindex the healthy ones without dropping rows it cannot rebuild.
    /// Relations are checked for cycles against the batch as a unit, so members
    /// may reference each other in any order. A missing target is indexed as
    /// written.
    pub fn replace_task_indexes(
        &self,
        partition_id: &str,
        envelopes: &[TaskEnvelopeV2],
    ) -> Result<(), OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        if envelopes.is_empty() {
            return Ok(());
        }
        for envelope in envelopes {
            envelope.validate()?;
        }

        self.db.write(|tx| {
            for envelope in envelopes {
                let binding = task_bundle_by_id(tx, &envelope.id)?.ok_or_else(|| {
                    OrbitError::not_found(NotFoundKind::Task, envelope.id.clone())
                })?;
                if binding.partition_id != partition_id {
                    return Err(OrbitError::InvalidInput(format!(
                        "task '{}' is registered to workspace '{}', not '{}'",
                        envelope.id, binding.partition_id, partition_id
                    )));
                }
            }

            validate_replacement_relations(
                tx,
                &partition_id,
                &envelopes.iter().collect::<Vec<_>>(),
                &BTreeSet::new(),
            )?;

            for envelope in envelopes {
                tx.execute(
                    "DELETE FROM task_bundle_tags WHERE task_id = ?1",
                    [&envelope.id],
                )
                .map_err(sqlite_store_error)?;
                tx.execute(
                    "DELETE FROM task_bundle_relations WHERE source_task_id = ?1",
                    [&envelope.id],
                )
                .map_err(sqlite_store_error)?;
            }

            {
                let mut writer = TaskIndexWriter::prepare(tx)?;
                for envelope in envelopes {
                    writer.write(&partition_id, envelope)?;
                }
            }
            Ok(())
        })
    }

    pub fn replace_workspace_task_indexes(
        &self,
        partition_id: &str,
        envelopes: &[TaskEnvelopeV2],
    ) -> Result<(), OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        for envelope in envelopes {
            envelope.validate()?;
        }

        self.db.write(|tx| {
            let registered = task_ids_for_workspace(tx, &partition_id)?;
            let requested = envelopes
                .iter()
                .map(|envelope| envelope.id.clone())
                .collect::<BTreeSet<_>>();
            if registered != requested {
                return Err(OrbitError::Store(format_id_set_mismatch(
                    &partition_id,
                    &registered,
                    &requested,
                )));
            }

            validate_replacement_relations(
                tx,
                &partition_id,
                &envelopes.iter().collect::<Vec<_>>(),
                &BTreeSet::new(),
            )?;

            tx.execute(
                "DELETE FROM task_bundle_tags WHERE workspace_id = ?1",
                [&partition_id],
            )
            .map_err(sqlite_store_error)?;
            tx.execute(
                "DELETE FROM task_bundle_relations WHERE workspace_id = ?1",
                [&partition_id],
            )
            .map_err(sqlite_store_error)?;
            tx.execute(
                "DELETE FROM task_bundle_index WHERE workspace_id = ?1",
                [&partition_id],
            )
            .map_err(sqlite_store_error)?;

            {
                let mut writer = TaskIndexWriter::prepare(tx)?;
                for envelope in envelopes {
                    writer.write(&partition_id, envelope)?;
                }
            }
            Ok(())
        })
    }

    pub fn indexed_task_versions_for_workspace(
        &self,
        partition_id: &str,
    ) -> Result<BTreeMap<String, String>, OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        let conn = self.read()?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT task_id, updated_at FROM task_bundle_index
                 WHERE workspace_id = ?1
                 ORDER BY task_id ASC",
            )
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map([partition_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(sqlite_store_error)?;
        rows.collect::<Result<BTreeMap<_, _>, _>>()
            .map_err(sqlite_store_error)
    }

    /// Status projection for every task in the coordination registry. Task
    /// lists remain workspace-scoped; dependency readiness is global because
    /// ORB task IDs are globally unique.
    pub fn global_task_status_index(&self) -> Result<BTreeMap<String, TaskStatus>, OrbitError> {
        let conn = self.read()?;
        let mut stmt = conn
            .prepare_cached("SELECT task_id, status FROM task_bundle_index ORDER BY task_id ASC")
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(sqlite_store_error)?;
        let mut statuses = BTreeMap::new();
        for row in rows {
            let (task_id, raw_status) = row.map_err(sqlite_store_error)?;
            let status = raw_status.parse::<TaskStatus>().map_err(|e| {
                OrbitError::Store(format!(
                    "invalid indexed status '{raw_status}' for task '{task_id}': {e}"
                ))
            })?;
            statuses.insert(task_id, status);
        }
        Ok(statuses)
    }

    /// Which of `task_ids` carry `tag`, in any workspace on the host. Task IDs
    /// are globally unique, so the lookup needs no partition.
    ///
    /// Reads every task carrying `tag` with one index range per workspace
    /// (stepping workspaces through `idx_task_bundle_tags_workspace_tag`) and
    /// keeps those in `task_ids`. Every resource-profile cache hit asks this
    /// for all of the host's template tasks, so one statement step per id
    /// would grow with retained history.
    pub fn task_ids_with_tag(
        &self,
        tag: &str,
        task_ids: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>, OrbitError> {
        if task_ids.is_empty() {
            return Ok(BTreeSet::new());
        }
        let conn = self.read()?;
        let mut stmt = conn
            .prepare_cached(
                "WITH RECURSIVE workspaces(id) AS (
                    SELECT MIN(workspace_id) FROM task_bundle_tags
                    UNION ALL
                    SELECT (SELECT MIN(workspace_id) FROM task_bundle_tags
                            WHERE workspace_id > workspaces.id)
                    FROM workspaces WHERE workspaces.id IS NOT NULL
                 )
                 SELECT tags.task_id FROM workspaces
                 JOIN task_bundle_tags tags
                   ON tags.workspace_id = workspaces.id AND tags.tag = ?1",
            )
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(rusqlite::params![tag], |row| row.get::<_, String>(0))
            .map_err(sqlite_store_error)?;
        let mut tagged = BTreeSet::new();
        for row in rows {
            let task_id = row.map_err(sqlite_store_error)?;
            if task_ids.contains(&task_id) {
                tagged.insert(task_id);
            }
        }
        Ok(tagged)
    }

    /// True when this workspace still has index rows whose `complexity` column
    /// was added by migration and has not been written yet (`NULL`).
    pub fn workspace_index_has_null_complexity(
        &self,
        partition_id: &str,
    ) -> Result<bool, OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        let conn = self.read()?;
        let exists: i64 = conn
            .prepare_cached(
                "SELECT EXISTS(
                    SELECT 1 FROM task_bundle_index
                    WHERE workspace_id = ?1 AND complexity IS NULL
                 )",
            )
            .map_err(sqlite_store_error)?
            .query_row([partition_id], |row| row.get(0))
            .map_err(sqlite_store_error)?;
        Ok(exists != 0)
    }

    /// Indexed `bug` tasks created at or after `since` (all of them for
    /// `None`), oldest first, with their tags and the indexed type of each
    /// `regression_from` target.
    pub fn defect_filings(
        &self,
        partition_id: &str,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<TaskDefectFiling>, OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        let conn = self.read()?;
        if !self.index_has_task_type(&conn)? {
            // A pre-ledger registry without the column has recorded no types,
            // so it names no defects; nothing is inferred or adopted.
            return Ok(Vec::new());
        }
        let mut bugs = conn
            .prepare_cached(
                "SELECT task_id, created_at FROM task_bundle_index
                 WHERE workspace_id = ?1 AND task_type = 'bug'
                 ORDER BY created_at ASC, task_id ASC",
            )
            .map_err(sqlite_store_error)?;
        let rows = bugs
            .query_map([&partition_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(sqlite_store_error)?;
        let mut out = Vec::new();
        for row in rows {
            let (task_id, raw_created_at) = row.map_err(sqlite_store_error)?;
            let filed_at = DateTime::parse_from_rfc3339(&raw_created_at)
                .map_err(|e| {
                    OrbitError::Store(format!(
                        "invalid indexed created_at '{raw_created_at}' for task '{task_id}': {e}"
                    ))
                })?
                .with_timezone(&Utc);
            if since.is_some_and(|since| filed_at < since) {
                continue;
            }
            out.push(TaskDefectFiling {
                task_id,
                filed_at,
                tags: Vec::new(),
                regression_from_types: Vec::new(),
            });
        }
        let mut tags = conn
            .prepare_cached("SELECT tag FROM task_bundle_tags WHERE task_id = ?1 ORDER BY tag")
            .map_err(sqlite_store_error)?;
        let mut causes = conn
            .prepare_cached(
                "SELECT target.task_type FROM task_bundle_relations relation
                 LEFT JOIN task_bundle_index target
                   ON target.task_id = relation.target_task_id
                  AND target.workspace_id = relation.workspace_id
                 WHERE relation.source_task_id = ?1
                   AND relation.relation_type = 'regression_from'
                 ORDER BY relation.target_task_id",
            )
            .map_err(sqlite_store_error)?;
        for filing in &mut out {
            filing.tags = tags
                .query_map([&filing.task_id], |row| row.get::<_, String>(0))
                .map_err(sqlite_store_error)?
                .collect::<Result<_, _>>()
                .map_err(sqlite_store_error)?;
            let raw_types: Vec<Option<String>> = causes
                .query_map([&filing.task_id], |row| row.get::<_, Option<String>>(0))
                .map_err(sqlite_store_error)?
                .collect::<Result<_, _>>()
                .map_err(sqlite_store_error)?;
            filing.regression_from_types = raw_types
                .into_iter()
                .map(|raw| raw.and_then(|raw| raw.parse::<TaskType>().ok()))
                .collect();
        }
        Ok(out)
    }

    /// Status counts grouped by complexity bucket. `NULL`, empty, and
    /// `unassessed` index values all become the named `unset` bucket — see
    /// [`complexity_bucket`].
    pub fn completion_by_complexity(
        &self,
        partition_id: &str,
    ) -> Result<Vec<TaskCompletionByComplexity>, OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        let conn = self.read()?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT complexity, status, COUNT(*)
                 FROM task_bundle_index
                 WHERE workspace_id = ?1
                 GROUP BY complexity, status",
            )
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map([&partition_id], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(sqlite_store_error)?;

        let mut by_bucket: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
        for row in rows {
            let (raw_complexity, status, count) = row.map_err(sqlite_store_error)?;
            let bucket = complexity_bucket(raw_complexity.as_deref()).to_string();
            *by_bucket
                .entry(bucket)
                .or_default()
                .entry(status)
                .or_insert(0) += count;
        }

        let mut out: Vec<TaskCompletionByComplexity> = by_bucket
            .into_iter()
            .map(|(complexity, by_status)| {
                let total = by_status.values().sum();
                TaskCompletionByComplexity {
                    complexity,
                    total,
                    by_status,
                }
            })
            .collect();
        out.sort_by(|left, right| {
            complexity_bucket_ord(&left.complexity).cmp(&complexity_bucket_ord(&right.complexity))
        });
        Ok(out)
    }

    /// Every terminal row in the workspace whose `updated_at` is at or after
    /// `since` (all of them for `None`), oldest first. `terminal_month` narrows
    /// the read through its index; the exact bound is applied after parsing.
    pub fn terminal_transitions(
        &self,
        partition_id: &str,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<TaskTerminalTransition>, OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        let first_month = since
            .map(|since| since.format("%Y-%m").to_string())
            .unwrap_or_default();
        let conn = self.read()?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT i.task_id, i.status, i.complexity, i.updated_at, i.created_at,
                        (SELECT group_concat(t.tag, char(31)) FROM task_bundle_tags t
                         WHERE t.task_id = i.task_id)
                 FROM task_bundle_index i
                 WHERE i.workspace_id = ?1
                   AND i.terminal_month IS NOT NULL
                   AND i.terminal_month >= ?2",
            )
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map([&partition_id, &first_month], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            })
            .map_err(sqlite_store_error)?;
        let parse_at = |task_id: &str, column: &str, raw: &str| {
            DateTime::parse_from_rfc3339(raw)
                .map(|at| at.with_timezone(&Utc))
                .map_err(|e| {
                    OrbitError::Store(format!(
                        "invalid indexed {column} '{raw}' for task '{task_id}': {e}"
                    ))
                })
        };
        let mut out = Vec::new();
        for row in rows {
            let (task_id, raw_status, raw_complexity, raw_updated_at, raw_created_at, raw_tags) =
                row.map_err(sqlite_store_error)?;
            let at = parse_at(&task_id, "updated_at", &raw_updated_at)?;
            if since.is_some_and(|since| at < since) {
                continue;
            }
            let created_at = parse_at(&task_id, "created_at", &raw_created_at)?;
            let mut tags: Vec<String> = raw_tags
                .as_deref()
                .map(|raw| raw.split('\u{1f}').map(str::to_string).collect())
                .unwrap_or_default();
            tags.sort();
            let status = raw_status.parse::<TaskStatus>().map_err(|e| {
                OrbitError::Store(format!(
                    "invalid indexed status '{raw_status}' for task '{task_id}': {e}"
                ))
            })?;
            out.push(TaskTerminalTransition {
                task_id,
                status,
                complexity: complexity_bucket(raw_complexity.as_deref()).to_string(),
                at,
                created_at: Some(created_at),
                tags,
            });
        }
        out.sort_by_key(|transition| transition.at);
        Ok(out)
    }

    /// `task_id →` complexity bucket for every indexed task in the workspace.
    /// Buckets match [`Self::completion_by_complexity`], so an `unassessed`
    /// task reports `unset` here too.
    pub fn complexity_by_task_id(
        &self,
        partition_id: &str,
    ) -> Result<BTreeMap<String, String>, OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        let conn = self.read()?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT task_id, complexity FROM task_bundle_index
                 WHERE workspace_id = ?1
                 ORDER BY task_id ASC",
            )
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map([partition_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(sqlite_store_error)?;
        let mut map = BTreeMap::new();
        for row in rows {
            let (task_id, raw) = row.map_err(sqlite_store_error)?;
            map.insert(task_id, complexity_bucket(raw.as_deref()).to_string());
        }
        Ok(map)
    }

    /// Every id `filter` selects, newest first; see
    /// [`indexed_task_selection`](Self::indexed_task_selection) for the
    /// bounded, counted form listing uses.
    pub fn indexed_task_ids_filtered(
        &self,
        partition_id: &str,
        filter: &TaskIndexFilter,
    ) -> Result<Vec<String>, OrbitError> {
        let filter = TaskIndexFilter {
            tags: normalize_task_tags(filter.tags.clone()),
            any_tags: normalize_task_tags(filter.any_tags.clone()),
            ..filter.clone()
        };
        self.indexed_task_selection(partition_id, &filter, false, None)
            .map(|selection| selection.rows.into_iter().map(|row| row.task_id).collect())
    }

    /// Snapshot every indexed row, tag and relation currently stored in SQLite
    /// for `partition_id`, from one consistent SQLite read snapshot.
    pub(crate) fn workspace_index_snapshot(
        &self,
        partition_id: &str,
    ) -> Result<WorkspaceIndexSnapshot, OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        let conn = self.read()?;
        let has_task_type = self.index_has_task_type(&conn)?;
        read_workspace_index_snapshot(&conn, &partition_id, has_task_type, &[])
    }

    /// Rebuild workspace index rows from `envelopes`, leaving alone any task
    /// whose `task_bundle_index`, `task_bundle_tags` or `task_bundle_relations`
    /// rows changed in SQLite since `before` was captured.
    ///
    /// The work that grows with the workspace runs on a reader: relation
    /// validation of every untouched task together with any retained rows of
    /// concurrently updated tasks, and the choice of rows that differ. Only
    /// those rows, and orphans of task ids no longer registered to
    /// `partition_id`, are written, in transactions of at most
    /// [`REBUILD_BATCH_TASKS`] tasks. A rebuild that stops partway leaves the
    /// rows it did not reach stale, for the next freshness scan to find.
    pub(crate) fn replace_workspace_task_indexes_if_unchanged(
        &self,
        partition_id: &str,
        envelopes: &[TaskEnvelopeV2],
        before: &WorkspaceIndexSnapshot,
    ) -> Result<(), OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        for envelope in envelopes {
            envelope.validate()?;
        }

        let RebuildPlan { orphans, stale } =
            self.plan_index_rebuild(&partition_id, envelopes, before)?;
        self.write_in_batches(&orphans, |tx, batch, _| {
            delete_orphan_rows(tx, &partition_id, batch)
        })?;
        self.write_in_batches(&stale, |tx, batch, later| {
            self.replace_unchanged_rows(tx, &partition_id, batch, later, before)
        })
    }

    /// Compare `envelopes` with one read view of the registry and validate them
    /// as a unit, without the write lock.
    fn plan_index_rebuild<'a>(
        &self,
        partition_id: &str,
        envelopes: &'a [TaskEnvelopeV2],
        before: &WorkspaceIndexSnapshot,
    ) -> Result<RebuildPlan<'a>, OrbitError> {
        let conn = self.read()?;
        let view = conn.unchecked_transaction().map_err(sqlite_store_error)?;
        let registered = task_ids_for_workspace(&view, partition_id)?;
        let requested = envelopes
            .iter()
            .map(|envelope| envelope.id.clone())
            .collect::<BTreeSet<_>>();
        if registered != requested {
            return Err(OrbitError::Store(format_id_set_mismatch(
                partition_id,
                &registered,
                &requested,
            )));
        }

        let has_task_type = self.index_has_task_type(&view)?;
        let current = read_workspace_index_snapshot(&view, partition_id, has_task_type, &[])?;
        let unchanged = envelopes
            .iter()
            .filter(|envelope| current.task(&envelope.id) == before.task(&envelope.id))
            .collect::<Vec<_>>();
        validate_replacement_relations(&view, partition_id, &unchanged, &BTreeSet::new())?;

        Ok(RebuildPlan {
            orphans: current
                .tasks
                .into_keys()
                .filter(|task_id| !registered.contains(task_id))
                .collect(),
            stale: unchanged
                .into_iter()
                .filter(|envelope| {
                    before.task(&envelope.id)
                        != Some(&WorkspaceTaskIndexState::from_envelope(envelope))
                })
                .collect(),
        })
    }

    /// Run `write` over `items` in transactions of at most
    /// [`REBUILD_BATCH_TASKS`], passing each batch and the items after it.
    ///
    /// Between two transactions the write lock stays free for as long as the
    /// last one took, up to [`MAX_REBUILD_PAUSE`]. SQLite does not queue
    /// waiters, so batches run back to back would starve them as one long
    /// transaction does.
    fn write_in_batches<T>(
        &self,
        items: &[T],
        write: impl Fn(&Transaction<'_>, &[T], &[T]) -> Result<(), OrbitError>,
    ) -> Result<(), OrbitError> {
        let mut pending = items;
        while !pending.is_empty() {
            let (batch, later) = pending.split_at(pending.len().min(REBUILD_BATCH_TASKS));
            let started = Instant::now();
            self.db.write(|tx| write(tx, batch, later))?;
            if !later.is_empty() {
                std::thread::sleep(started.elapsed().min(MAX_REBUILD_PAUSE));
            }
            pending = later;
        }
        Ok(())
    }

    /// Replace the rows of each task in `batch` that is still registered here
    /// and whose rows still equal `before`. `later` holds the tasks this
    /// rebuild has yet to write.
    fn replace_unchanged_rows(
        &self,
        tx: &Transaction<'_>,
        partition_id: &str,
        batch: &[&TaskEnvelopeV2],
        later: &[&TaskEnvelopeV2],
        before: &WorkspaceIndexSnapshot,
    ) -> Result<(), OrbitError> {
        let ids = batch
            .iter()
            .map(|envelope| envelope.id.as_str())
            .collect::<Vec<_>>();
        let has_task_type = self.index_has_task_type(tx)?;
        let current = read_workspace_index_snapshot(tx, partition_id, has_task_type, &ids)?;
        let mut unchanged = Vec::with_capacity(batch.len());
        for envelope in batch {
            let registered = task_bundle_by_id(tx, &envelope.id)?
                .is_some_and(|binding| binding.partition_id == partition_id);
            if registered && current.task(&envelope.id) == before.task(&envelope.id) {
                unchanged.push(*envelope);
            }
        }
        let superseded = later.iter().map(|envelope| envelope.id.as_str()).collect();
        validate_replacement_relations(tx, partition_id, &unchanged, &superseded)?;

        let mut delete_tags = tx
            .prepare_cached("DELETE FROM task_bundle_tags WHERE task_id = ?1")
            .map_err(sqlite_store_error)?;
        let mut delete_relations = tx
            .prepare_cached("DELETE FROM task_bundle_relations WHERE source_task_id = ?1")
            .map_err(sqlite_store_error)?;
        let mut writer = TaskIndexWriter::prepare(tx)?;
        for envelope in unchanged {
            delete_tags
                .execute([&envelope.id])
                .map_err(sqlite_store_error)?;
            delete_relations
                .execute([&envelope.id])
                .map_err(sqlite_store_error)?;
            writer.write(partition_id, envelope)?;
        }
        Ok(())
    }
}

/// What an automatic rebuild has to write.
struct RebuildPlan<'a> {
    /// Tasks with rows in the workspace that are not registered to it.
    orphans: Vec<String>,
    /// Envelopes whose rows differ and did not change since the bundle scan.
    stale: Vec<&'a TaskEnvelopeV2>,
}

/// Delete the workspace's index rows of each task still not registered to it.
fn delete_orphan_rows(
    tx: &Transaction<'_>,
    partition_id: &str,
    task_ids: &[String],
) -> Result<(), OrbitError> {
    for sql in [
        "DELETE FROM task_bundle_tags
         WHERE task_id = ?2 AND +workspace_id = ?1
           AND NOT EXISTS (
               SELECT 1 FROM task_bundle_bindings b
               WHERE b.task_id = ?2 AND b.workspace_id = ?1
           )",
        "DELETE FROM task_bundle_relations
         WHERE source_task_id = ?2 AND +workspace_id = ?1
           AND NOT EXISTS (
               SELECT 1 FROM task_bundle_bindings b
               WHERE b.task_id = ?2 AND b.workspace_id = ?1
           )",
        "DELETE FROM task_bundle_index
         WHERE task_id = ?2 AND +workspace_id = ?1
           AND NOT EXISTS (
               SELECT 1 FROM task_bundle_bindings b
               WHERE b.task_id = ?2 AND b.workspace_id = ?1
           )",
    ] {
        let mut delete = tx.prepare_cached(sql).map_err(sqlite_store_error)?;
        for task_id in task_ids {
            delete
                .execute([partition_id, task_id])
                .map_err(sqlite_store_error)?;
        }
    }
    Ok(())
}

/// The snapshot query: a workspace's index, tag and relation rows, of the
/// `listed` tasks bound from `?2` on, or of every task when none is listed.
fn workspace_index_snapshot_sql(has_task_type: bool, listed: usize) -> String {
    let task_type = if has_task_type { "task_type" } else { "NULL" };
    let of_tasks = |id_column: &str| {
        if listed == 0 {
            return "workspace_id = ?1".to_string();
        }
        let ids = (2..listed + 2)
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        // The unary plus keeps SQLite on the primary key: an index led by the
        // workspace would read all of its rows.
        format!("{id_column} IN ({ids}) AND +workspace_id = ?1")
    };
    format!(
        "SELECT 0 AS kind, task_id, status, priority, job_run_id, created_at, updated_at,
                terminal_month, complexity, {task_type}
         FROM task_bundle_index
         WHERE {index}
         UNION ALL
         SELECT 1 AS kind, task_id, tag, NULL, NULL, NULL, NULL, NULL, NULL, NULL
         FROM task_bundle_tags
         WHERE {tags}
         UNION ALL
         SELECT 2 AS kind, source_task_id, relation_type, target_task_id,
                NULL, NULL, NULL, NULL, NULL, NULL
         FROM task_bundle_relations
         WHERE {relations}",
        index = of_tasks("task_id"),
        tags = of_tasks("task_id"),
        relations = of_tasks("source_task_id"),
    )
}

/// The rows of `task_ids`, or of the whole workspace when it is empty.
fn read_workspace_index_snapshot(
    conn: &rusqlite::Connection,
    partition_id: &str,
    has_task_type: bool,
    task_ids: &[&str],
) -> Result<WorkspaceIndexSnapshot, OrbitError> {
    let sql = workspace_index_snapshot_sql(has_task_type, task_ids.len());
    let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_store_error)?;
    let mut rows = stmt
        .query(params_from_iter(
            std::iter::once(partition_id).chain(task_ids.iter().copied()),
        ))
        .map_err(sqlite_store_error)?;
    let mut tasks: BTreeMap<String, WorkspaceTaskIndexState> = BTreeMap::new();
    while let Some(row) = rows.next().map_err(sqlite_store_error)? {
        let kind: i64 = row.get(0).map_err(sqlite_store_error)?;
        let task_id: String = row.get(1).map_err(sqlite_store_error)?;
        let entry = tasks.entry(task_id).or_default();
        match kind {
            0 => {
                entry.index = Some(WorkspaceTaskIndexRow {
                    status: row.get(2).map_err(sqlite_store_error)?,
                    priority: row.get(3).map_err(sqlite_store_error)?,
                    job_run_id: row.get(4).map_err(sqlite_store_error)?,
                    created_at: row.get(5).map_err(sqlite_store_error)?,
                    updated_at: row.get(6).map_err(sqlite_store_error)?,
                    terminal_month: row.get(7).map_err(sqlite_store_error)?,
                    complexity: row.get(8).map_err(sqlite_store_error)?,
                    task_type: row.get(9).map_err(sqlite_store_error)?,
                });
            }
            1 => {
                let tag: String = row.get(2).map_err(sqlite_store_error)?;
                entry.tags.insert(tag);
            }
            2 => {
                let relation_type: String = row.get(2).map_err(sqlite_store_error)?;
                let target_task_id: String = row.get(3).map_err(sqlite_store_error)?;
                entry.relations.insert((relation_type, target_task_id));
            }
            other => {
                return Err(OrbitError::Store(format!(
                    "unexpected workspace index snapshot row kind {other}"
                )));
            }
        }
    }
    Ok(WorkspaceIndexSnapshot { tasks })
}

/// Counts and the two differences, with at most [`MAX_REPORTED_ID_DIFFS`]
/// identifiers from each. `expected` is the registered set and `got` is the
/// set the rebuild was asked to write.
fn format_id_set_mismatch(
    workspace: &str,
    expected: &BTreeSet<String>,
    got: &BTreeSet<String>,
) -> String {
    let missing = format_id_difference(expected.difference(got));
    let unexpected = format_id_difference(got.difference(expected));
    format!(
        "task index rebuild for workspace '{workspace}' expected {} registered ids, got {}: missing {missing}; unexpected {unexpected}",
        expected.len(),
        got.len(),
    )
}

/// `total (id, id, …)` with `(+N more)` once the difference passes
/// [`MAX_REPORTED_ID_DIFFS`]. An empty difference is `0`.
fn format_id_difference<'a>(ids: impl Iterator<Item = &'a String>) -> String {
    let mut shown = Vec::with_capacity(MAX_REPORTED_ID_DIFFS);
    let mut total = 0usize;
    for id in ids {
        if shown.len() < MAX_REPORTED_ID_DIFFS {
            shown.push(id.as_str());
        }
        total += 1;
    }
    if total == 0 {
        return "0".to_string();
    }
    let list = shown.join(", ");
    let extra = total.saturating_sub(MAX_REPORTED_ID_DIFFS);
    if extra > 0 {
        format!("{total} ({list}) (+{extra} more)")
    } else {
        format!("{total} ({list})")
    }
}
