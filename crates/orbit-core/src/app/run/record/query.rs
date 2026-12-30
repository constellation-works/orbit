//! Query, list, show, and history functions for job runs: reconciling reads
//! for operators and observation-only reads for no-mutation callers.

use orbit_common::{NotFoundKind, OrbitError};
use orbit_store::InvocationQuery;
use orbit_store::contract::JobRunQuery;
use orbit_types::workflow::JobRun;

use super::projection::ActivityInvocationEvidence;
use super::reconcile::ReconcilePass;
use super::types::JobRunListParams;
use crate::app::port::JobDrainLeaf;
use crate::app::run::JobDrainLeafPort;
use crate::app::run::load_v2_job_asset_by_name;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

pub fn job_history(rt: &Run, job_id: &str) -> Result<Vec<JobRun>, OrbitError> {
    let mut pass = ReconcilePass::default();
    super::reconcile::reconcile_stale_job_runs_with_pass(rt, Some(job_id), &mut pass)?;
    match load_v2_job_asset_by_name(rt.host(), job_id) {
        Ok(_) => super::reconcile::list_reconciled_job_history_backend(rt, job_id, &mut pass),
        Err(error) => {
            let runs =
                super::reconcile::list_reconciled_job_history_backend(rt, job_id, &mut pass)?;
            if runs.is_empty() {
                Err(error)
            } else {
                Ok(runs)
            }
        }
    }
}

pub fn list_job_runs(rt: &Run, params: JobRunListParams) -> Result<Vec<JobRun>, OrbitError> {
    let mut pass = ReconcilePass::default();
    super::reconcile::reconcile_stale_job_runs_with_pass(rt, params.job_id.as_deref(), &mut pass)?;
    ensure_listable_job(rt.host(), params.job_id.as_deref())?;

    let query = job_run_query(params);
    let runs = list_job_runs_filtered_backend(rt.stored(), &query)?;
    if super::reconcile::reconcile_job_run_records_with_pass(rt, &runs, &mut pass)? > 0 {
        list_job_runs_filtered_backend(rt.stored(), &query)
    } else {
        Ok(runs)
    }
}

pub fn show_job_run(rt: &Run, run_id: &str) -> Result<JobRun, OrbitError> {
    let run = show_job_run_without_drain_leaf_settlement(rt, run_id)?;
    // [ORB-23198] A drain's leaf can end after the drain's last admission
    // pass; this reconciling read records it terminal on the dispatch.
    JobDrainLeaf(rt.stored()).record_finished_drain_leaves(&run);
    Ok(run)
}

/// Show a run after stale-run reconciliation without settling its drain
/// leaves. Read projections that separately display live child outcomes
/// can use this to keep the parent's dispatch checkpoint unchanged.
pub(crate) fn show_job_run_without_drain_leaf_settlement(
    rt: &Run,
    run_id: &str,
) -> Result<JobRun, OrbitError> {
    let run = show_job_run_observed(rt.stored(), run_id)?;
    Ok(if super::reconcile::reconcile_stale_job_run(rt, &run)? {
        show_job_run_observed(rt.stored(), run_id)?
    } else {
        run
    })
}

/// The provider/model evidence each of a run's activities recorded for run
/// JSON projections.
///
/// Evidence is one row per completed invocation: its agent/model is the
/// provider-reported identity stored at completion (which wins when the
/// provider reports a different model than requested), while its crew and
/// reasoning effort are the dispatch identity recorded at launch. A launch
/// without a completed invocation is not evidence: it leaves the activity
/// `unavailable`, never `recorded`. Old completion rows have no dispatch
/// record. Keep their effort unknown, never reconstruct it from audit or
/// current crew settings.
pub fn activity_invocation_evidence(
    rt: &Stored,
    run_id: &str,
) -> Result<Vec<ActivityInvocationEvidence>, OrbitError> {
    Ok(crate::runtime::invocation_records(
        rt,
        InvocationQuery {
            job_run_id: Some(run_id.to_string()),
            limit: 100_000,
            skip_tool_calls: true,
            ..InvocationQuery::default()
        },
    )?
    .into_iter()
    .map(|record| {
        let usage = orbit_types::telemetry::TokenUsage {
            input: record.input_tokens,
            output: record.output_tokens,
            cache_read: record.cache_read_tokens,
            cache_create: record.cache_create_tokens,
            cache_create_1h: record.cache_create_1h_tokens,
        };
        ActivityInvocationEvidence {
            execution: record.execution,
            activity_id: record.activity_id,
            provider: record.provider.unwrap_or(record.agent),
            model: record.model,
            usage: (!usage.is_unmeasured()).then_some(usage),
            derived_cost_usd: record.derived_cost_usd,
            provider_cost_usd: record.provider_cost_usd,
        }
    })
    .collect())
}

/// [`list_job_runs`] without its stale-run reconciliation: the
/// records exactly as stored. Reconciliation can finalize an orphaned
/// `pending`/`running` run as `interrupted` and release its task
/// reservations, so a reader bound to a no-mutation contract (the
/// run-failure scan) must list through this instead [ORB-12941].
pub fn list_job_runs_observed(
    rt: &Host,
    params: JobRunListParams,
) -> Result<Vec<JobRun>, OrbitError> {
    ensure_listable_job(rt, params.job_id.as_deref())?;
    list_job_runs_filtered_backend(rt.stored(), &job_run_query(params))
}

/// Count matching runs without stale-run reconciliation, for the same
/// no-mutation readers as [`list_job_runs_observed`].
pub fn count_job_runs_observed(rt: &Stored, params: JobRunListParams) -> Result<u64, OrbitError> {
    rt.stores()
        .jobs()
        .count_job_runs_filtered(&job_run_query(params))
}

/// [`show_job_run`] without its stale-run reconciliation; see
/// [`list_job_runs_observed`].
pub fn show_job_run_observed(rt: &Stored, run_id: &str) -> Result<JobRun, OrbitError> {
    get_job_run_backend(rt, run_id)?
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::JobRun, run_id.to_string()))
}

/// Steps-free run rows for `run_ids`, for a projection that needs state,
/// timing and task labels only.
///
/// One statement per chunk of ids, selecting no step rows, with `input`
/// limited to the task keys the run list labels from. Missing ids are
/// omitted. This does not reconcile; a non-terminal child still needs
/// [`show_job_run`] so a dead leaf is not shown as running.
pub fn get_job_runs_by_id(rt: &Stored, run_ids: &[String]) -> Result<Vec<JobRun>, OrbitError> {
    rt.stores().jobs().get_job_runs_by_id(run_ids)
}

/// A job filter must name a known job or one with recorded runs.
fn ensure_listable_job(rt: &Host, job_id: Option<&str>) -> Result<(), OrbitError> {
    if let Some(job_id) = job_id
        && let Err(error) = load_v2_job_asset_by_name(rt, job_id)
        && list_job_history_backend(rt.stored(), job_id)?.is_empty()
    {
        return Err(error);
    }
    Ok(())
}

// History/list backends and get_job_run_backend live here; the two-pass
// reconcile helpers that share ReconcilePass live in reconcile.rs.

pub(super) fn list_job_history_backend(
    rt: &Stored,
    job_id: &str,
) -> Result<Vec<JobRun>, OrbitError> {
    rt.stores().jobs().list_job_runs(job_id)
}

pub(super) fn list_job_runs_filtered_backend(
    rt: &Stored,
    query: &JobRunQuery,
) -> Result<Vec<JobRun>, OrbitError> {
    rt.stores().jobs().list_job_runs_filtered(query)
}

/// How many runs match `params`, without hydrating any of them. `limit`
/// is ignored: a count is a count.
pub(crate) fn count_job_runs(rt: &Run, params: JobRunListParams) -> Result<u64, OrbitError> {
    super::reconcile::reconcile_stale_job_runs(rt, params.job_id.as_deref())?;
    rt.stored()
        .stores()
        .jobs()
        .count_job_runs_filtered(&job_run_query(params))
}

/// Recorded wall-clock durations of every run matching `params`, for
/// percentile baselines. `limit` is ignored.
pub(crate) fn list_job_run_durations(
    rt: &Run,
    params: JobRunListParams,
) -> Result<Vec<u64>, OrbitError> {
    super::reconcile::reconcile_stale_job_runs(rt, params.job_id.as_deref())?;
    rt.stored()
        .stores()
        .jobs()
        .list_job_run_durations_filtered(&job_run_query(params))
}

pub(crate) fn get_job_run_backend(rt: &Stored, run_id: &str) -> Result<Option<JobRun>, OrbitError> {
    rt.stores().jobs().get_job_run(run_id)
}

/// Only the run's lifecycle state, for polls that must not hydrate
/// steps, input or pipeline state.
pub(crate) fn get_job_run_state_backend(
    rt: &Stored,
    run_id: &str,
) -> Result<Option<orbit_types::workflow::JobRunState>, OrbitError> {
    rt.stores().jobs().get_job_run_state(run_id)
}

/// The store query for a run-list page, with steps hydrated.
pub(crate) fn job_run_query(params: JobRunListParams) -> JobRunQuery {
    JobRunQuery {
        job_id: params.job_id,
        task_id: params.task_id,
        taskless_only: false,
        trigger_routine: None,
        among_newest_of_job: None,
        state: params.state,
        states: params.states,
        last_step_error_codes: Vec::new(),
        terminal_only: params.terminal_only,
        active_only: false,
        created_since: params.since,
        recency_since: None,
        limit: params.limit,
        order_by: params.order_by,
        include_steps: true,
        input_keys: None,
    }
}
