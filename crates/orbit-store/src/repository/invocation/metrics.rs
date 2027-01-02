//! Invocation metric SQL reads: model-attributed samples, per-task totals, and
//! per-tool call aggregates.

use orbit_common::OrbitError;
use orbit_common::model::pricing::normalize_provider_token_usage;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::telemetry::TokenUsage;
use rusqlite::params;

use super::InvocationRepository;
use crate::contract::{
    InvocationSample, InvocationSamples, TaskInvocationMetrics, ToolInvocationMetrics,
};

impl<Access> InvocationRepository<'_, Access> {
    /// Every invocation with a resolved model in one workspace partition, in
    /// storage order, and the count of those without one. Callers group into
    /// buckets and compute quantiles.
    pub fn list_model_attributed_samples(
        &self,
        workspace_id: &str,
    ) -> Result<InvocationSamples, OrbitError> {
        let mut stmt = self
            .conn
            .prepare(
                r#"
                SELECT i.activity_id, i.agent, i.model, i.input_tokens, i.cache_read_tokens,
                       i.cache_create_tokens, i.output_tokens, i.tool_call_count,
                       i.cache_create_1h_tokens, i.ts, COALESCE(i.provider, e.provider)
                FROM invocations i
                LEFT JOIN agent_executions e ON e.id = i.agent_execution_id
                   AND e.workspace_id = i.workspace_id AND e.run_id = i.job_run_id
                   AND e.activity_id = i.activity_id
                WHERE i.workspace_id = ?1 AND i.model IS NOT NULL AND TRIM(i.model) <> ''
                "#,
            )
            .map_err(sqlite_store_error)?;

        let rows = stmt
            .query_map(params![workspace_id], |row| {
                Ok(InvocationSample {
                    total_tokens: normalized_total(row, [2, 3, 4, 5, 8, 6, 9, 10])?,
                    activity_id: row.get(0)?,
                    agent: row.get(1)?,
                    model: row.get(2)?,
                    input_tokens: row.get::<_, i64>(3)? as u64,
                    cache_read_tokens: row.get::<_, i64>(4)? as u64,
                    cache_create_tokens: row.get::<_, i64>(5)? as u64,
                    output_tokens: row.get::<_, i64>(6)? as u64,
                    tool_call_count: row.get::<_, i64>(7)? as u64,
                })
            })
            .map_err(sqlite_store_error)?;

        let attributed = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)?;
        let no_model: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM invocations
                 WHERE workspace_id = ?1 AND (model IS NULL OR TRIM(model) = '')",
                params![workspace_id],
                |row| row.get(0),
            )
            .map_err(sqlite_store_error)?;
        Ok(InvocationSamples {
            attributed,
            no_model: no_model.max(0) as u64,
        })
    }

    /// Aggregated invocation metrics for one task. Each linked invocation is
    /// aggregated using its own provider and model basis.
    pub fn task_metrics(&self, task_id: &str) -> Result<TaskInvocationMetrics, OrbitError> {
        let mut stmt = self
            .conn
            .prepare(
                r#"SELECT i.model, i.input_tokens, i.cache_read_tokens, i.cache_create_tokens,
                      i.cache_create_1h_tokens, i.output_tokens, i.ts,
                      COALESCE(i.provider, e.provider), i.tool_call_count
               FROM invocation_tasks it
               INNER JOIN invocations i ON i.id = it.invocation_id
               LEFT JOIN agent_executions e ON e.id = i.agent_execution_id
                   AND e.workspace_id = i.workspace_id AND e.run_id = i.job_run_id
                   AND e.activity_id = i.activity_id
               WHERE it.task_id = ?1"#,
            )
            .map_err(sqlite_store_error)?;
        let mut rows = stmt.query(params![task_id]).map_err(sqlite_store_error)?;
        let mut result = empty_task_metrics(task_id);
        while let Some(row) = rows.next().map_err(sqlite_store_error)? {
            let value = |index| row.get::<_, i64>(index).map(|v| v as u64);
            result.invocation_count += 1;
            result.total_input_tokens += value(1).map_err(sqlite_store_error)?;
            result.total_cache_read_tokens += value(2).map_err(sqlite_store_error)?;
            result.total_cache_create_tokens += value(3).map_err(sqlite_store_error)?;
            result.total_output_tokens += value(5).map_err(sqlite_store_error)?;
            result.total_tokens = result.total_tokens.saturating_add(
                normalized_total(row, [0, 1, 2, 3, 4, 5, 6, 7]).map_err(sqlite_store_error)?,
            );
            result.total_tool_calls += value(8).map_err(sqlite_store_error)?;
        }
        Ok(result)
    }

    /// Tool aggregates for one workspace partition, all time.
    pub fn tool_metrics(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<ToolInvocationMetrics>, OrbitError> {
        let mut stmt = self
            .conn
            .prepare(
                r#"
                SELECT i.activity_id, tc.tool_name, COUNT(*) AS call_count,
                       COALESCE(AVG(tc.result_bytes), 0), COALESCE(SUM(tc.result_bytes), 0)
                FROM tool_calls tc
                INNER JOIN invocations i ON i.id = tc.invocation_id
                WHERE i.workspace_id = ?1
                GROUP BY i.activity_id, tc.tool_name
                ORDER BY call_count DESC, i.activity_id ASC, tc.tool_name ASC
                "#,
            )
            .map_err(sqlite_store_error)?;

        let rows = stmt
            .query_map(params![workspace_id], |row| {
                Ok(ToolInvocationMetrics {
                    activity_id: row.get(0)?,
                    tool_name: row.get(1)?,
                    call_count: row.get::<_, i64>(2)? as u64,
                    avg_result_bytes: row.get(3)?,
                    total_result_bytes: row.get::<_, i64>(4)? as u64,
                })
            })
            .map_err(sqlite_store_error)?;

        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)
    }
}

fn empty_task_metrics(task_id: &str) -> TaskInvocationMetrics {
    TaskInvocationMetrics {
        task_id: task_id.to_string(),
        invocation_count: 0,
        total_input_tokens: 0,
        total_cache_read_tokens: 0,
        total_cache_create_tokens: 0,
        total_output_tokens: 0,
        total_tokens: 0,
        total_tool_calls: 0,
    }
}

// When the basis is unknown or the counters cannot be reconciled, retain the
// historical input + output total rather than guessing a cache convention.
fn normalized_total(row: &rusqlite::Row<'_>, indices: [usize; 8]) -> rusqlite::Result<u64> {
    let [model, input, read, create, create_1h, output, ts, provider] = indices;
    let value = |index| row.get::<_, i64>(index).map(|v| v as u64);
    let usage = TokenUsage {
        input: value(input)?,
        cache_read: value(read)?,
        cache_create: value(create)?,
        cache_create_1h: value(create_1h)?,
        output: value(output)?,
    };
    let model: Option<String> = row.get(model)?;
    let provider: Option<String> = row.get(provider)?;
    let at = crate::parse_timestamp_column(&row.get::<_, String>(ts)?, ts)?;
    let normalized = model
        .as_deref()
        .and_then(|model| normalize_provider_token_usage(provider.as_deref(), model, at, &usage));
    Ok(match normalized {
        Some(u) => u
            .input
            .saturating_add(u.cache_read)
            .saturating_add(u.cache_create)
            .saturating_add(u.cache_create_1h)
            .saturating_add(u.output),
        None => usage.input.saturating_add(usage.output),
    })
}
