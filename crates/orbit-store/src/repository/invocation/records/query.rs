//! Invocation list and accounting queries, and the list filter builder.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::telemetry::TokenUsage;
use rusqlite::Connection;
use rusqlite::types::ToSql;

use super::hydrate::{
    derived_cost, hydrate_invocation_records, load_invocation_task_ids,
    map_invocation_accounting_fact, map_invocation_record,
};
use crate::contract::{
    InvocationAccountingFact, InvocationAccountingQuery, InvocationQuery, InvocationRecord,
    LEAF_INVOCATIONS_ROW_KIND, LeafInvocations, ProviderLedgerEntry,
};
use crate::repository::invocation::InvocationRepository;

#[derive(Default)]
struct InvocationListQuery {
    conditions: Vec<String>,
    params: Vec<Box<dyn ToSql>>,
}

impl InvocationListQuery {
    fn push_filter<T>(&mut self, sql: &str, value: T)
    where
        T: ToSql + 'static,
    {
        self.push_value(value);
        // L-0024: nested EXISTS filters need the bind index inserted at the placeholder.
        let placeholder = format!("?{}", self.len());
        self.conditions.push(sql.replacen('?', &placeholder, 1));
    }

    fn push_value<T>(&mut self, value: T)
    where
        T: ToSql + 'static,
    {
        self.params.push(Box::new(value));
    }

    fn len(&self) -> usize {
        self.params.len()
    }

    fn where_clause(&self) -> String {
        if self.conditions.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", self.conditions.join(" AND "))
        }
    }
}

impl<Access> InvocationRepository<'_, Access> {
    /// Invocations matching `filter`, hydrated with task ids and (unless skipped) tool calls.
    pub fn list(&self, filter: &InvocationQuery) -> Result<Vec<InvocationRecord>, OrbitError> {
        let (sql, params) = build_invocation_list_query(filter);
        let param_refs: Vec<&dyn ToSql> = params.iter().map(|value| value.as_ref()).collect();

        let mut stmt = self.conn.prepare(&sql).map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(param_refs.as_slice(), map_invocation_record)
            .map_err(sqlite_store_error)?;

        let mut records = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)?;
        drop(stmt);

        if records.is_empty() {
            return Ok(records);
        }

        hydrate_invocation_records(self.conn, &mut records, !filter.skip_tool_calls)?;
        Ok(records)
    }

    /// Every invocation of the provider account at or after `since`, oldest
    /// first, across every workspace on this host [ORB-14699].
    ///
    /// A row's provider is its `provider` column, else its `agent` for a row
    /// recorded without one. [ORB-17288] `account` names a crew account: only
    /// its rows count. `None` is the provider's default login: rows recorded
    /// without an account, every row recorded before accounts were named
    /// included. The timestamps are text of varying fractional width, so the
    /// query reads a second early and the cut is made on the parsed time.
    pub fn list_provider_ledger_entries(
        &self,
        provider_names: &[String],
        account: Option<&str>,
        since: DateTime<Utc>,
    ) -> Result<Vec<ProviderLedgerEntry>, OrbitError> {
        if provider_names.is_empty() {
            return Ok(Vec::new());
        }
        let mut filters = InvocationListQuery::default();
        filters.push_filter("i.ts >= ?", (since - Duration::seconds(1)).to_rfc3339());
        let names = provider_names
            .iter()
            .map(|name| {
                filters.push_value(name.to_ascii_lowercase());
                format!("?{}", filters.len())
            })
            .collect::<Vec<_>>()
            .join(", ");
        filters
            .conditions
            .push(format!("COALESCE(i.provider, LOWER(i.agent)) IN ({names})"));
        match account {
            Some(account) => filters.push_filter("i.account = ?", account.to_string()),
            None => filters.conditions.push("i.account IS NULL".to_string()),
        }
        let sql = format!(
            "SELECT i.ts, i.input_tokens, i.output_tokens, i.provider_cost_usd \
             FROM invocations i {} ORDER BY i.ts ASC, i.id ASC",
            filters.where_clause()
        );
        let param_refs = filters
            .params
            .iter()
            .map(|value| value.as_ref())
            .collect::<Vec<_>>();
        let mut stmt = self.conn.prepare(&sql).map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(param_refs.as_slice(), |row| {
                let ts_raw: String = row.get(0)?;
                Ok(ProviderLedgerEntry {
                    ts: crate::parse_timestamp_column(&ts_raw, 0)?,
                    tokens: (row.get::<_, i64>(1)? as u64)
                        .saturating_add(row.get::<_, i64>(2)? as u64),
                    cost_usd: row.get(3)?,
                })
            })
            .map_err(sqlite_store_error)?;
        let mut entries = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)?;
        entries.retain(|entry| entry.ts >= since);
        Ok(entries)
    }

    /// Loads every invocation in the requested workspace and half-open window
    /// exactly once, hydrated with distinct linked task ids.
    ///
    /// This intentionally bypasses the detailed-list limit and hydrates only
    /// distinct linked task ids, never tool-call rows.
    pub fn list_accounting_facts(
        &self,
        query: &InvocationAccountingQuery,
    ) -> Result<Vec<InvocationAccountingFact>, OrbitError> {
        let mut filters = InvocationListQuery::default();
        if let Some(workspace_id) = &query.workspace_id {
            filters.push_filter("i.workspace_id = ?", workspace_id.clone());
        }
        if let Some(since) = query.since {
            filters.push_filter("i.ts >= ?", since.to_rfc3339());
        }
        filters.push_filter("i.ts < ?", query.until.to_rfc3339());
        let sql = format!(
            "SELECT i.id, i.ts, i.model, i.input_tokens, i.cache_read_tokens, \
                    i.cache_create_tokens, i.cache_create_1h_tokens, i.output_tokens, \
                    i.provider_cost_usd, i.activity_id, i.duration_ms, i.job_run_id, \
                    i.long_prompt_requests_json, e.identity_json, COALESCE(i.provider, e.provider) \
             FROM invocations i LEFT JOIN agent_executions e ON e.id = i.agent_execution_id AND e.workspace_id = i.workspace_id AND e.run_id = i.job_run_id AND e.activity_id = i.activity_id \
             {} ORDER BY i.ts ASC, i.id ASC",
            filters.where_clause()
        );
        let param_refs = filters
            .params
            .iter()
            .map(|value| value.as_ref())
            .collect::<Vec<_>>();
        let mut stmt = self.conn.prepare(&sql).map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(param_refs.as_slice(), map_invocation_accounting_fact)
            .map_err(sqlite_store_error)?;
        let mut facts = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)?;
        drop(stmt);

        if !facts.is_empty() {
            let invocation_ids = facts.iter().map(|fact| fact.id).collect::<Vec<_>>();
            let mut task_ids = load_invocation_task_ids(self.conn, &invocation_ids)?;
            for fact in &mut facts {
                fact.task_ids = task_ids.remove(&fact.id).unwrap_or_default();
            }
        }
        let appended = append_follower_accounting_facts(self.conn, query, &mut facts)?;
        if appended {
            facts.sort_by(|left, right| left.ts.cmp(&right.ts).then(left.id.cmp(&right.id)));
        }
        Ok(facts)
    }
}

/// Project follower-reported leaf invocations from `task_coordination_rows`
/// into `facts` for the queried workspace and half-open window. A local run
/// suppresses a report only when its recorded machine also matches.
fn append_follower_accounting_facts(
    conn: &Connection,
    query: &InvocationAccountingQuery,
    facts: &mut Vec<InvocationAccountingFact>,
) -> Result<bool, OrbitError> {
    let rows: Vec<(String, String, String)> = match query.workspace_id.as_deref() {
        Some(workspace_id) => {
            let mut stmt = conn
                .prepare(
                    "SELECT workspace_id, row_id, payload_json \
                     FROM task_coordination_rows \
                     WHERE workspace_id = ?1 AND kind = ?2 \
                     ORDER BY row_id ASC",
                )
                .map_err(sqlite_store_error)?;
            let mapped = stmt
                .query_map(
                    rusqlite::params![workspace_id, LEAF_INVOCATIONS_ROW_KIND],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .map_err(sqlite_store_error)?;
            mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(sqlite_store_error)?
        }
        None => {
            let mut stmt = conn
                .prepare(
                    "SELECT workspace_id, row_id, payload_json \
                     FROM task_coordination_rows \
                     WHERE kind = ?1 \
                     ORDER BY workspace_id ASC, row_id ASC",
                )
                .map_err(sqlite_store_error)?;
            let mapped = stmt
                .query_map(rusqlite::params![LEAF_INVOCATIONS_ROW_KIND], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .map_err(sqlite_store_error)?;
            mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(sqlite_store_error)?
        }
    };
    if rows.is_empty() {
        return Ok(false);
    }

    let mut local_run_probe = conn
        .prepare(
            "SELECT 1 FROM invocations i JOIN job_runs r \
             ON r.workspace_id = i.workspace_id AND r.run_id = i.job_run_id \
             WHERE i.workspace_id = ?1 AND i.job_run_id = ?2 \
             AND json_extract(r.executed_on_json, '$.machine_id') = ?3 LIMIT 1",
        )
        .map_err(sqlite_store_error)?;
    let mut next_synthetic_id: i64 = -1;
    let mut appended = false;

    for (workspace_id, claim_id, payload_json) in rows {
        let record: LeafInvocations = match serde_json::from_str(&payload_json) {
            Ok(record) => record,
            Err(error) => {
                orbit_common::tracing::warn!(
                    target: "orbit.store.invocation",
                    %workspace_id,
                    %claim_id,
                    %error,
                    "ignoring unreadable follower leaf invocations row",
                );
                continue;
            }
        };
        if local_run_probe
            .exists(rusqlite::params![
                &workspace_id,
                &record.run_id,
                &record.machine_id
            ])
            .map_err(sqlite_store_error)?
        {
            continue;
        }
        for inv in record.invocations {
            if query.since.is_some_and(|since| inv.ts < since) || inv.ts >= query.until {
                continue;
            }
            let usage = TokenUsage {
                input: inv.input_tokens,
                cache_read: inv.cache_read_tokens,
                cache_create: inv.cache_create_tokens,
                cache_create_1h: inv.cache_create_1h_tokens,
                output: inv.output_tokens,
            };
            let derived_cost_usd = derived_cost(
                inv.provider.as_deref(),
                inv.model.as_deref(),
                inv.ts,
                &usage,
                None,
            )
            .or_else(|| {
                inv.derived_cost_usd
                    .filter(|cost| cost.is_finite() && *cost >= 0.0)
            });
            let id = next_synthetic_id;
            next_synthetic_id -= 1;
            facts.push(InvocationAccountingFact {
                execution: inv.execution,
                id,
                job_run_id: record.run_id.clone(),
                ts: inv.ts,
                model: inv.model,
                provider: inv.provider,
                input_tokens: inv.input_tokens,
                cache_read_tokens: inv.cache_read_tokens,
                cache_create_tokens: inv.cache_create_tokens,
                cache_create_1h_tokens: inv.cache_create_1h_tokens,
                output_tokens: inv.output_tokens,
                task_ids: vec![record.task_id.clone()],
                provider_cost_usd: inv.provider_cost_usd,
                derived_cost_usd,
                activity_id: Some(inv.activity_id),
                duration_ms: inv.duration_ms,
                follower_reported: true,
                follower_machine_id: Some(record.machine_id.clone()),
            });
            appended = true;
        }
    }
    Ok(appended)
}

// Visibility widened to pub(super) for sibling unit tests (records/tests/query.rs).
pub(super) fn build_invocation_list_query(
    filter: &InvocationQuery,
) -> (String, Vec<Box<dyn ToSql>>) {
    let mut query = InvocationListQuery::default();

    if filter.succeeded_candidate_only {
        // Outcomes are workspace-qualified. EXISTS preserves one row per
        // invocation even when an activity appears more than once in a job.
        // A later successful retry must not relabel an earlier attempt.
        //
        // The later-invocation probe is pinned to the (workspace, run)
        // index. The store collects no planner statistics, so SQLite prefers
        // the covering `idx_invocations_reliability_window` with only
        // `workspace_id` bound, and walks every invocation of the workspace
        // once per candidate: seconds on a review-scale store [ORB-21827].
        query.conditions.push(
            "EXISTS (SELECT 1 FROM job_runs jr
             WHERE jr.workspace_id = i.workspace_id AND jr.run_id = i.job_run_id
               AND jr.state = 'success'
               AND jr.commit_decision = 'performed'
               AND jr.commit_committed = 1)
             AND EXISTS (SELECT 1 FROM job_run_steps s
             WHERE s.workspace_id = i.workspace_id AND s.run_id = i.job_run_id
               AND s.target_type = 'activity' AND s.target_id = i.activity_id AND s.state = 'success'
               AND julianday(i.ts) BETWEEN julianday(s.started_at) AND julianday(s.finished_at)
               AND NOT EXISTS (SELECT 1 FROM invocations later
                 INDEXED BY idx_invocations_workspace_job_run_id
                 WHERE later.workspace_id = i.workspace_id AND later.job_run_id = i.job_run_id
                   AND later.activity_id = i.activity_id
                   AND julianday(later.ts) BETWEEN julianday(s.started_at) AND julianday(s.finished_at)
                   AND (julianday(later.ts), later.id) > (julianday(i.ts), i.id)))"
                .to_string(),
        );
    }

    if let Some(since) = &filter.since {
        query.push_filter("i.ts >= ?", since.to_rfc3339());
    }
    if let Some(until) = &filter.until {
        query.push_filter("i.ts <= ?", until.to_rfc3339());
    }
    if let Some(workspace_id) = &filter.workspace_id {
        query.push_filter("i.workspace_id = ?", workspace_id.clone());
    }
    if let Some(job_run_id) = &filter.job_run_id {
        query.push_filter("i.job_run_id = ?", job_run_id.clone());
    }
    if let Some(activity_id) = &filter.activity_id {
        query.push_filter("i.activity_id = ?", activity_id.clone());
    }
    if let Some(task_id) = &filter.task_id {
        query.push_filter(
            "EXISTS (SELECT 1 FROM invocation_tasks it WHERE it.invocation_id = i.id AND it.task_id = ?)",
            task_id.clone(),
        );
    }
    if let Some(agent) = &filter.agent {
        query.push_filter("i.agent = ?", agent.clone());
    }
    if let Some(model) = &filter.model {
        query.push_filter("i.model = ?", model.clone());
    }
    if let Some(tool_name) = &filter.tool_name {
        query.push_filter(
            "EXISTS (SELECT 1 FROM tool_calls tc WHERE tc.invocation_id = i.id AND tc.tool_name = ?)",
            tool_name.clone(),
        );
    }

    let limit = if filter.limit == 0 { 100 } else { filter.limit };
    query.push_value(limit as i64);

    let sql = format!(
        "SELECT i.id, i.ts, i.job_run_id, i.activity_id, i.agent, i.model, i.duration_ms, \
         i.input_tokens, i.cache_read_tokens, i.cache_create_tokens, i.cache_create_1h_tokens, \
         i.output_tokens, i.tool_call_count, i.provider_cost_usd, i.account, \
         i.long_prompt_requests_json, e.identity_json, COALESCE(i.provider, e.provider), \
         i.tool_calls_incomplete \
         FROM invocations i LEFT JOIN agent_executions e ON e.id = i.agent_execution_id AND e.workspace_id = i.workspace_id AND e.run_id = i.job_run_id AND e.activity_id = i.activity_id {} ORDER BY i.ts DESC, i.id DESC LIMIT ?{}",
        query.where_clause(),
        query.len()
    );

    (sql, query.params)
}
