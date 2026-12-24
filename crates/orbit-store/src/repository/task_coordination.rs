//! Task coordination row insert, lookup, payload replacement and settled
//! claim-receipt deletion.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::contract::{ExecutorCensusEntry, TaskCoordinationRow};
use crate::{Snapshot, Store};

/// v90 `idx_task_coordination_claims_by_task`. The kind is a literal so the
/// partial index applies, and `json_extract` is spelled exactly as the
/// migration writes it. The planner prefers the primary key for this
/// predicate, so the statement names the index.
pub(crate) const CLAIM_ROWS_FOR_TASK_SQL: &str = "SELECT kind, row_id, payload_json
     FROM task_coordination_rows INDEXED BY idx_task_coordination_claims_by_task
     WHERE kind = 'distributed-execution-claim-v1'
       AND workspace_id = ?1
       AND json_extract(payload_json,'$.task_id') = ?2
     ORDER BY row_id ASC";

/// v90 `idx_task_coordination_claims_protecting`. The planner prefers the
/// primary key for this predicate, so the statement names the index.
/// The phase list is `ExecutionClaimPhase::protects_footprint`.
const CLAIM_ROWS_PROTECTING_SQL: &str = "SELECT kind, row_id, payload_json
     FROM task_coordination_rows INDEXED BY idx_task_coordination_claims_protecting
     WHERE kind = 'distributed-execution-claim-v1'
       AND workspace_id = ?1
       AND json_extract(payload_json,'$.phase') IN ('claimed','running','handed_off','repair_pending')
     ORDER BY row_id ASC";

/// Host-wide counterpart of [`CLAIM_ROWS_PROTECTING_SQL`] using the same v90
/// partial index so machine-scoped checks decode only live protecting claims.
const HOST_CLAIM_ROWS_PROTECTING_SQL: &str = "SELECT workspace_id, kind, row_id, payload_json
     FROM task_coordination_rows INDEXED BY idx_task_coordination_claims_protecting
     WHERE kind = 'distributed-execution-claim-v1'
       AND json_extract(payload_json,'$.phase') IN ('claimed','running','handed_off','repair_pending')
     ORDER BY workspace_id ASC, row_id ASC";

/// v90 `idx_task_coordination_lifecycle_by_task`. The planner prefers the
/// primary key when `kind` is a literal, so the statement names the index.
const LIFECYCLE_ROWS_FOR_CLAIM_TASK_SQL: &str = "SELECT kind, row_id, payload_json
     FROM task_coordination_rows INDEXED BY idx_task_coordination_lifecycle_by_task
     WHERE kind = 'distributed-claim-lifecycle-v1'
       AND workspace_id = ?1
       AND json_extract(payload_json,'$.claim.task_id') = ?2
     ORDER BY row_id ASC";

/// v90 `idx_task_coordination_lifecycle_by_run`. The planner prefers the
/// primary key when `kind` is a literal, so the statement names the index.
const LIFECYCLE_ROWS_FOR_CLAIM_RUN_SQL: &str = "SELECT kind, row_id, payload_json
     FROM task_coordination_rows INDEXED BY idx_task_coordination_lifecycle_by_run
     WHERE kind = 'distributed-claim-lifecycle-v1'
       AND workspace_id = ?1
       AND json_extract(payload_json,'$.claim.run_context.run_id') = ?2
     ORDER BY row_id ASC";

/// v90 `idx_task_coordination_lifecycle_by_bound_run`. The bind check compares
/// `bound_run`, the leaf run, which is not `claim.run_context.run_id`.
/// The planner prefers the primary key when `kind` is a literal, so the
/// statement names the index.
const LIFECYCLE_ROWS_FOR_BOUND_RUN_SQL: &str = "SELECT kind, row_id, payload_json
     FROM task_coordination_rows INDEXED BY idx_task_coordination_lifecycle_by_bound_run
     WHERE kind = 'distributed-claim-lifecycle-v1'
       AND workspace_id = ?1
       AND json_extract(payload_json,'$.bound_run.run_id') = ?2
     ORDER BY row_id ASC";

impl Store {
    /// Pure-SQL coordination facts (idle receipts) need no bundle replay.
    /// An idle admission receipt carries its requester's census row, which
    /// lands in the same transaction.
    pub(crate) fn insert_task_coordination_row(
        &self,
        workspace: &str,
        row: &TaskCoordinationRow,
        census: Option<&ExecutorCensusEntry>,
    ) -> Result<(), OrbitError> {
        self.with_transaction_behavior(TransactionBehavior::Immediate, |tx| {
            tx.tx.execute(
                "INSERT INTO task_coordination_rows(workspace_id,kind,row_id,payload_json,journal_id,created_at) VALUES (?1,?2,?3,?4,'sql-only',?5)",
                params![workspace, row.kind, row.row_id, row.payload_json, crate::now_string()],
            ).map_err(sqlite_store_error)?;
            if let Some(entry) = census {
                super::upsert_executor_census_in(tx.connection(), workspace, entry)?;
            }
            Ok(())
        })
    }

    /// Publish pure-SQL coordination rows in one transaction, each inserted
    /// or, when its identity already exists, given the new payload.
    pub(crate) fn upsert_sql_task_coordination_rows(
        &self,
        workspace: &str,
        rows: &[TaskCoordinationRow],
    ) -> Result<(), OrbitError> {
        if rows.is_empty() {
            return Ok(());
        }
        self.with_transaction_behavior(TransactionBehavior::Immediate, |tx| {
            let now = crate::now_string();
            for row in rows {
                tx.tx.execute(
                    "INSERT INTO task_coordination_rows(workspace_id,kind,row_id,payload_json,journal_id,created_at) VALUES (?1,?2,?3,?4,'sql-only',?5)
                     ON CONFLICT(workspace_id,kind,row_id) DO UPDATE SET payload_json=excluded.payload_json",
                    params![workspace, row.kind, row.row_id, row.payload_json, now],
                ).map_err(sqlite_store_error)?;
            }
            Ok(())
        })
    }

    /// Replace a full receipt by a permanent tombstone under the repository
    /// boundary. A stale compactor cannot overwrite a different generation.
    pub(crate) fn replace_task_coordination_payload(
        &self,
        workspace: &str,
        old: &TaskCoordinationRow,
        payload: &str,
    ) -> Result<bool, OrbitError> {
        self.with_transaction_behavior(TransactionBehavior::Immediate, |tx| {
            tx.tx.execute(
                "UPDATE task_coordination_rows SET payload_json=?5 WHERE workspace_id=?1 AND kind=?2 AND row_id=?3 AND payload_json=?4",
                params![workspace, old.kind, old.row_id, old.payload_json, payload],
            ).map(|n| n == 1).map_err(sqlite_store_error)
        })
    }

    /// Distinct claim ids carried by receipts of `receipt_kind` written
    /// before `created_before`. A receipt's `input` is the encoded invocation
    /// tuple whose second element is its claim id. This is the candidate set
    /// for settled-receipt pruning: receipts past retention are bounded,
    /// claim rows are not, so pruning starts here instead of walking claims.
    pub(crate) fn claim_ids_with_receipts_before(
        &self,
        workspace: &str,
        receipt_kind: &str,
        created_before: &str,
    ) -> Result<Vec<String>, OrbitError> {
        self.with_read_connection(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT DISTINCT json_extract(json_extract(payload_json, '$.input'), '$[1]')
                     FROM task_coordination_rows
                     WHERE workspace_id = ?1 AND kind = ?2 AND created_at < ?3
                       AND json_extract(json_extract(payload_json, '$.input'), '$[1]') IS NOT NULL",
                )
                .map_err(sqlite_store_error)?;
            let rows = stmt
                .query_map(params![workspace, receipt_kind, created_before], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(sqlite_store_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(sqlite_store_error)
        })
    }

    /// Delete the claim-mutation receipts of `claim_ids` written before
    /// `created_before`, with the `sidecar_kind` rows keyed by the same
    /// receipt ids, in one transaction. A receipt's `input` is the encoded
    /// invocation tuple whose second element is its claim id. A receipt whose
    /// commit the journal has not finished applying is kept for recovery.
    /// Returns how many receipts went.
    pub(crate) fn delete_claim_mutation_receipts(
        &self,
        workspace: &str,
        receipt_kind: &str,
        sidecar_kind: &str,
        claim_ids: &[String],
        created_before: &str,
    ) -> Result<usize, OrbitError> {
        let claim_ids =
            serde_json::to_string(claim_ids).map_err(|e| OrbitError::Store(e.to_string()))?;
        self.with_transaction_behavior(TransactionBehavior::Immediate, |tx| {
            let receipt_ids = {
                let mut stmt = tx
                    .tx
                    .prepare(
                        "SELECT r.row_id FROM task_coordination_rows r
                         WHERE r.workspace_id = ?1 AND r.kind = ?2 AND r.created_at < ?3
                           AND json_extract(json_extract(r.payload_json, '$.input'), '$[1]')
                               IN (SELECT value FROM json_each(?4))
                           AND NOT EXISTS (
                               SELECT 1 FROM task_commit_journal j
                               WHERE j.journal_id = r.journal_id
                                 AND j.state IN ('prepared', 'committed'))",
                    )
                    .map_err(sqlite_store_error)?;
                stmt.query_map(
                    params![workspace, receipt_kind, created_before, claim_ids],
                    |row| row.get::<_, String>(0),
                )
                .map_err(sqlite_store_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sqlite_store_error)?
            };
            let mut delete = tx
                .tx
                .prepare(
                    "DELETE FROM task_coordination_rows
                     WHERE workspace_id = ?1 AND kind IN (?2, ?3) AND row_id = ?4",
                )
                .map_err(sqlite_store_error)?;
            for receipt_id in &receipt_ids {
                delete
                    .execute(params![workspace, receipt_kind, sidecar_kind, receipt_id])
                    .map_err(sqlite_store_error)?;
            }
            Ok(receipt_ids.len())
        })
    }

    /// Dependent coordination rows published for a workspace, by kind.
    pub(crate) fn task_coordination_rows(
        &self,
        workspace_id: &str,
        kind: &str,
    ) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        self.with_read_connection(|conn| PartitionRows { conn, workspace_id }.of_kind(kind))
    }

    /// Coordination rows of one kind whose id starts with `prefix`, by an
    /// index-bounded range over the `(workspace_id, kind, row_id)` key.
    /// `prefix` must end in `:` so the exclusive upper bound is its `;`.
    pub(crate) fn task_coordination_rows_with_prefix(
        &self,
        workspace_id: &str,
        kind: &str,
        prefix: &str,
    ) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        let Some(stem) = prefix.strip_suffix(':') else {
            return Err(OrbitError::InvalidInput(format!(
                "coordination row prefix `{prefix}` must end with ':'"
            )));
        };
        let upper = format!("{stem};");
        self.with_read_connection(|conn| {
            read_coordination_rows(
                conn,
                "SELECT kind, row_id, payload_json
                 FROM task_coordination_rows
                 WHERE workspace_id = ?1 AND kind = ?2
                   AND row_id >= ?3 AND row_id < ?4
                 ORDER BY row_id ASC",
                params![workspace_id, kind, prefix, upper],
            )
        })
    }

    /// Claim rows whose payload `task_id` equals `task_id`, in `row_id` order.
    /// Callers re-check the task id and phase after decode: a payload can
    /// mention the task in another field, and a settled claim shares the id.
    pub(crate) fn execution_claim_rows_for_task(
        &self,
        workspace_id: &str,
        task_id: &str,
    ) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        self.with_read_connection(|conn| {
            PartitionRows { conn, workspace_id }.claims_for_task(task_id)
        })
    }

    /// Claim rows whose phase protects a footprint, in `row_id` order.
    /// Callers re-check `protects_footprint` after decode. Census callers
    /// then keep only `Claimed` and `Running`.
    pub(crate) fn execution_claim_rows_protecting_footprint(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        self.with_read_connection(|conn| {
            PartitionRows { conn, workspace_id }.claims_protecting_footprint()
        })
    }

    /// Claim rows whose phase protects a footprint across every workspace
    /// partition in this database, returning `(workspace_id, row)` pairs.
    /// Callers re-check `protects_footprint` after decode.
    pub(crate) fn host_execution_claim_rows_protecting_footprint(
        &self,
    ) -> Result<Vec<(String, TaskCoordinationRow)>, OrbitError> {
        self.with_read_connection(|conn| {
            let mut stmt = conn
                .prepare(HOST_CLAIM_ROWS_PROTECTING_SQL)
                .map_err(sqlite_store_error)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        TaskCoordinationRow {
                            kind: row.get(1)?,
                            row_id: row.get(2)?,
                            payload_json: row.get(3)?,
                        },
                    ))
                })
                .map_err(sqlite_store_error)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(sqlite_store_error)
        })
    }

    /// Lifecycle rows whose `claim.task_id` equals `task_id`, in `row_id` order.
    pub(crate) fn lifecycle_rows_for_claim_task(
        &self,
        workspace_id: &str,
        task_id: &str,
    ) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        self.coordination_rows_by_sql(LIFECYCLE_ROWS_FOR_CLAIM_TASK_SQL, workspace_id, task_id)
    }

    /// Lifecycle rows whose `claim.run_context.run_id` equals `run_id`, in
    /// `row_id` order.
    pub(crate) fn lifecycle_rows_for_claim_run(
        &self,
        workspace_id: &str,
        run_id: &str,
    ) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        self.coordination_rows_by_sql(LIFECYCLE_ROWS_FOR_CLAIM_RUN_SQL, workspace_id, run_id)
    }

    /// Lifecycle rows whose `bound_run.run_id` equals `run_id`, in `row_id`
    /// order. This is the leaf run a bind must not reuse, not the admission run.
    pub(crate) fn lifecycle_rows_for_bound_run(
        &self,
        workspace_id: &str,
        run_id: &str,
    ) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        self.coordination_rows_by_sql(LIFECYCLE_ROWS_FOR_BOUND_RUN_SQL, workspace_id, run_id)
    }

    fn coordination_rows_by_sql(
        &self,
        sql: &str,
        workspace_id: &str,
        value: &str,
    ) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        self.with_read_connection(|conn| {
            read_coordination_rows(conn, sql, params![workspace_id, value])
        })
    }

    /// One published coordination row, looked up by identity.
    pub(crate) fn task_coordination_row(
        &self,
        workspace_id: &str,
        kind: &str,
        row_id: &str,
    ) -> Result<Option<TaskCoordinationRow>, OrbitError> {
        self.with_read_connection(|conn| PartitionRows { conn, workspace_id }.find(kind, row_id))
    }
}

impl Snapshot<'_> {
    /// The coordination rows of one partition as this snapshot holds them.
    pub(crate) fn partition_rows<'a>(&'a self, workspace_id: &'a str) -> PartitionRows<'a> {
        PartitionRows {
            conn: self.connection(),
            workspace_id,
        }
    }
}

/// One partition's coordination rows, read through one connection. Reads
/// through a [`Snapshot`] all see the same commits, so rows that a claim
/// mutation publishes together are found together.
#[derive(Clone, Copy)]
pub(crate) struct PartitionRows<'a> {
    conn: &'a rusqlite::Connection,
    workspace_id: &'a str,
}

impl PartitionRows<'_> {
    /// Rows of `kind`, in `row_id` order.
    pub(crate) fn of_kind(&self, kind: &str) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        read_coordination_rows(
            self.conn,
            "SELECT kind, row_id, payload_json
             FROM task_coordination_rows
             WHERE workspace_id = ?1 AND kind = ?2
             ORDER BY row_id ASC",
            params![self.workspace_id, kind],
        )
    }

    /// Rows of `kind` with the optional payload of `related_kind` at the
    /// same identity. The left join reads the whole set in one statement and
    /// probes the related rows through the coordination primary key.
    pub(crate) fn of_kind_with_related(
        &self,
        kind: &str,
        related_kind: &str,
    ) -> Result<Vec<(TaskCoordinationRow, Option<String>)>, OrbitError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT r.kind, r.row_id, r.payload_json, related.payload_json
                 FROM task_coordination_rows r
                 LEFT JOIN task_coordination_rows related
                   ON related.workspace_id = r.workspace_id
                     AND related.kind = ?3 AND related.row_id = r.row_id
                 WHERE r.workspace_id = ?1 AND r.kind = ?2
                 ORDER BY r.row_id ASC",
            )
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(params![self.workspace_id, kind, related_kind], |row| {
                Ok((decode_coordination_row(row)?, row.get(3)?))
            })
            .map_err(sqlite_store_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)
    }

    /// [`Store::execution_claim_rows_for_task`] on this connection.
    pub(crate) fn claims_for_task(
        &self,
        task_id: &str,
    ) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        read_coordination_rows(
            self.conn,
            CLAIM_ROWS_FOR_TASK_SQL,
            params![self.workspace_id, task_id],
        )
    }

    /// [`Store::execution_claim_rows_protecting_footprint`] on this
    /// connection.
    pub(crate) fn claims_protecting_footprint(
        &self,
    ) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
        read_coordination_rows(
            self.conn,
            CLAIM_ROWS_PROTECTING_SQL,
            params![self.workspace_id],
        )
    }

    /// One row, looked up by identity.
    pub(crate) fn find(
        &self,
        kind: &str,
        row_id: &str,
    ) -> Result<Option<TaskCoordinationRow>, OrbitError> {
        self.conn
            .query_row(
                "SELECT kind, row_id, payload_json
                 FROM task_coordination_rows
                 WHERE workspace_id = ?1 AND kind = ?2 AND row_id = ?3",
                params![self.workspace_id, kind, row_id],
                decode_coordination_row,
            )
            .optional()
            .map_err(sqlite_store_error)
    }
}

fn read_coordination_rows(
    conn: &rusqlite::Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
    let mut stmt = conn.prepare(sql).map_err(sqlite_store_error)?;
    let rows = stmt
        .query_map(params, decode_coordination_row)
        .map_err(sqlite_store_error)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(sqlite_store_error)
}

fn decode_coordination_row(
    row: &rusqlite::Row<'_>,
) -> Result<TaskCoordinationRow, rusqlite::Error> {
    Ok(TaskCoordinationRow {
        kind: row.get(0)?,
        row_id: row.get(1)?,
        payload_json: row.get(2)?,
    })
}
