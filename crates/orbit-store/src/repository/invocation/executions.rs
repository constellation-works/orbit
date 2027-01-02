//! Immutable dispatch provenance (`agent_executions`), separate from optional
//! completion telemetry.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::telemetry::AgentExecutionIdentity;
use rusqlite::OptionalExtension;
use std::collections::HashMap;

use super::InvocationRepository;
use crate::contract::{AgentExecutionBackfill, AgentExecutionQuery, AgentExecutionRecord};
use crate::now_string;
use crate::store::Tx;

/// One completed invocation without an `agent_execution_id`, for the backfill workflow.
pub(crate) struct UnidentifiedInvocationRow {
    pub(crate) id: i64,
    pub(crate) run_id: String,
    pub(crate) activity_id: String,
    pub(crate) model: Option<String>,
    pub(crate) ended_at: String,
    pub(crate) duration_ms: i64,
    pub(crate) run_resolved_crew: Option<String>,
}

/// Dispatch slot read from an unidentified invocation row inside a write transaction.
pub(crate) struct UnidentifiedInvocationTarget {
    pub(crate) run_id: String,
    pub(crate) activity_id: String,
    pub(crate) provider: String,
    pub(crate) model: Option<String>,
}

/// The launch slot an agent execution is recorded against: the run, activity,
/// provider and model it was launched as.
#[derive(Clone, Copy)]
pub(crate) struct ExecutionSlotKey<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) activity_id: &'a str,
    pub(crate) provider: &'a str,
    pub(crate) model: Option<&'a str>,
}

/// Decoded existing `agent_executions` row for coverage checks in backfill.
pub(crate) struct AgentExecutionSlotRow {
    pub(crate) started_at: DateTime<Utc>,
    pub(crate) backfill: Option<AgentExecutionBackfill>,
}

/// `identity_json` as stored: the dispatch identity, plus the provenance of a
/// backfilled one. Readers that want only the identity deserialize
/// [`AgentExecutionIdentity`] from the same text and ignore `backfill`.
#[derive(serde::Serialize, serde::Deserialize)]
struct StoredAgentExecutionIdentity {
    #[serde(flatten)]
    identity: AgentExecutionIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backfill: Option<AgentExecutionBackfill>,
}

type RawExecutionRow = (i64, String, String, String, Option<String>, String, String);

impl InvocationRepository<'_, Tx<'_>> {
    /// Persist immutable launch identity before a provider starts.
    pub fn insert_agent_execution(
        &self,
        workspace: &str,
        run_id: &str,
        activity_id: &str,
        provider: &str,
        model: Option<&str>,
        identity: &AgentExecutionIdentity,
    ) -> Result<i64, OrbitError> {
        let json = serde_json::to_string(identity)
            .map_err(|error| OrbitError::Store(error.to_string()))?;
        self.conn
            .execute(
                "INSERT INTO agent_executions(workspace_id, run_id, activity_id, provider, model, identity_json, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    workspace,
                    run_id,
                    activity_id,
                    provider,
                    model,
                    json,
                    now_string()
                ],
            )
            .map_err(sqlite_store_error)?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Persist one backfilled launch identity with its provenance and launch
    /// timestamp.
    pub(crate) fn insert_agent_execution_with_backfill(
        &self,
        workspace: &str,
        slot: &ExecutionSlotKey<'_>,
        started_at: DateTime<Utc>,
        identity: &AgentExecutionIdentity,
        backfill: &AgentExecutionBackfill,
    ) -> Result<i64, OrbitError> {
        let ExecutionSlotKey {
            run_id,
            activity_id,
            provider,
            model,
        } = *slot;
        let json = serde_json::to_string(&StoredAgentExecutionIdentity {
            identity: identity.clone(),
            backfill: Some(backfill.clone()),
        })
        .map_err(|error| OrbitError::Store(error.to_string()))?;
        self.conn
            .execute(
                "INSERT INTO agent_executions(workspace_id, run_id, activity_id, provider, model, identity_json, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    workspace,
                    run_id,
                    activity_id,
                    provider,
                    model,
                    json,
                    started_at.to_rfc3339()
                ],
            )
            .map_err(sqlite_store_error)?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Link an unidentified invocation row to its backfilled `agent_executions` row.
    pub(crate) fn link_agent_execution(
        &self,
        invocation_id: i64,
        execution_id: i64,
    ) -> Result<(), OrbitError> {
        self.conn
            .execute(
                "UPDATE invocations SET agent_execution_id = ?1 WHERE id = ?2 AND agent_execution_id IS NULL",
                rusqlite::params![execution_id, invocation_id],
            )
            .map_err(sqlite_store_error)?;
        Ok(())
    }
}

impl<Access> InvocationRepository<'_, Access> {
    /// Launch identities of one workspace-qualified run in launch order.
    pub fn agent_executions(
        &self,
        workspace: &str,
        run_id: &str,
    ) -> Result<Vec<AgentExecutionRecord>, OrbitError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, run_id, activity_id, provider, model, identity_json, started_at
         FROM agent_executions WHERE workspace_id = ?1 AND run_id = ?2 ORDER BY id",
            )
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(rusqlite::params![workspace, run_id], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .map_err(sqlite_store_error)?;
        rows.map(decode_execution_row).collect()
    }

    /// Launch identities in a workspace and date window, in launch order.
    pub fn list_agent_executions(
        &self,
        query: &AgentExecutionQuery,
    ) -> Result<Vec<AgentExecutionRecord>, OrbitError> {
        let mut sql = String::from(
            "SELECT id, run_id, activity_id, provider, model, identity_json, started_at \
             FROM agent_executions WHERE started_at < ?",
        );
        let mut params: Vec<String> = vec![query.until.to_rfc3339()];
        if let Some(workspace_id) = &query.workspace_id {
            sql.push_str(" AND workspace_id = ?");
            params.push(workspace_id.clone());
        }
        if let Some(since) = query.since {
            sql.push_str(" AND started_at >= ?");
            params.push(since.to_rfc3339());
        }
        sql.push_str(" ORDER BY id");
        let mut stmt = self.conn.prepare(&sql).map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .map_err(sqlite_store_error)?;
        rows.map(decode_execution_row).collect()
    }

    /// Completed invocations of `workspace_id` without a dispatch identity,
    /// ordered by `(job_run_id, id)`.
    pub(crate) fn list_unidentified(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<UnidentifiedInvocationRow>, OrbitError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT i.id, i.job_run_id, i.activity_id, i.model, i.ts, i.duration_ms, \
                        (SELECT r.resolved_crew FROM job_runs r \
                          WHERE r.workspace_id = i.workspace_id AND r.run_id = i.job_run_id \
                          LIMIT 1) \
                 FROM invocations i \
                 WHERE i.workspace_id = ?1 AND i.agent_execution_id IS NULL \
                 ORDER BY i.job_run_id, i.id",
            )
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(rusqlite::params![workspace_id], |row| {
                Ok(UnidentifiedInvocationRow {
                    id: row.get(0)?,
                    run_id: row.get(1)?,
                    activity_id: row.get(2)?,
                    model: row.get(3)?,
                    ended_at: row.get(4)?,
                    duration_ms: row.get(5)?,
                    run_resolved_crew: row.get(6)?,
                })
            })
            .map_err(sqlite_store_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)
    }

    /// Read one invocation's dispatch slot only if it still lacks an `agent_execution_id`.
    pub(crate) fn unidentified_target(
        &self,
        workspace_id: &str,
        invocation_id: i64,
    ) -> Result<Option<UnidentifiedInvocationTarget>, OrbitError> {
        self.conn
            .query_row(
                "SELECT job_run_id, activity_id, COALESCE(provider, agent), model \
                 FROM invocations \
                 WHERE id = ?1 AND workspace_id = ?2 AND agent_execution_id IS NULL",
                rusqlite::params![invocation_id, workspace_id],
                |row| {
                    Ok(UnidentifiedInvocationTarget {
                        run_id: row.get(0)?,
                        activity_id: row.get(1)?,
                        provider: row.get(2)?,
                        model: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(sqlite_store_error)
    }

    /// Map of `run_id -> resolved_crew` for every job run in `workspace_id`.
    pub(crate) fn list_job_run_crews(
        &self,
        workspace_id: &str,
    ) -> Result<HashMap<String, Option<String>>, OrbitError> {
        let mut stmt = self
            .conn
            .prepare("SELECT run_id, resolved_crew FROM job_runs WHERE workspace_id = ?1")
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(rusqlite::params![workspace_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(sqlite_store_error)?;
        rows.collect::<Result<_, _>>().map_err(sqlite_store_error)
    }

    /// Existing `agent_executions` rows for one
    /// `(workspace_id, run_id, activity_id, provider, model)` slot.
    pub(crate) fn agent_executions_for_slot(
        &self,
        workspace_id: &str,
        run_id: &str,
        activity_id: &str,
        provider: &str,
        model: Option<&str>,
    ) -> Result<Vec<AgentExecutionSlotRow>, OrbitError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT identity_json, started_at FROM agent_executions \
                 WHERE workspace_id = ?1 AND run_id = ?2 AND activity_id = ?3 \
                   AND provider = ?4 AND model IS ?5",
            )
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(
                rusqlite::params![workspace_id, run_id, activity_id, provider, model],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .map_err(sqlite_store_error)?;
        rows.map(|row| {
            let (identity_json, started_at) = row.map_err(sqlite_store_error)?;
            let stored: StoredAgentExecutionIdentity = serde_json::from_str(&identity_json)
                .map_err(|error| OrbitError::Store(error.to_string()))?;
            let started_at =
                crate::parse_timestamp_column(&started_at, 1).map_err(sqlite_store_error)?;
            Ok(AgentExecutionSlotRow {
                started_at,
                backfill: stored.backfill,
            })
        })
        .collect()
    }
}

fn decode_execution_row(
    row: rusqlite::Result<RawExecutionRow>,
) -> Result<AgentExecutionRecord, OrbitError> {
    let (id, run_id, activity_id, provider, model, json, at) = row.map_err(sqlite_store_error)?;
    let stored: StoredAgentExecutionIdentity =
        serde_json::from_str(&json).map_err(|error| OrbitError::Store(error.to_string()))?;
    Ok(AgentExecutionRecord {
        id,
        run_id,
        activity_id,
        provider,
        model,
        identity: stored.identity,
        started_at: crate::parse_timestamp_column(&at, 6).map_err(sqlite_store_error)?,
        backfill: stored.backfill,
    })
}
