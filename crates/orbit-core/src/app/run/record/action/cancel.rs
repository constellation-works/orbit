use super::*;
use crate::app::port::JobPullSettlement;
use crate::app::run::PULL_DRAIN_JOB;
use crate::app::run::PullSettlementEntry;
use crate::app::run::record::child_timeout::keep_timed_out_candidate;
use crate::app::run::record::conflict::finalize_job_run_with_reservation_cleanup_and_diagnostic;
use crate::app::run::record::interrupted_review::keep_interrupted_review;
use crate::app::run::record::query::get_job_run_backend;
use crate::app::run::record::query::show_job_run;
use crate::app::run::record::queued_cancel::cancel_queued_job_run;
use crate::app::run::record::reconcile::reconcile_stale_job_run;
#[cfg(unix)]
use crate::app::run::record::step_child::StepChildren;
#[cfg(unix)]
use crate::runtime::plugin::broker::sweep_orphaned;

/// `source` recorded on a cancellation a parent propagated to its child.
pub(super) const CHILD_CASCADE_SOURCE: &str = "parent_cascade";

/// The closer owns the task transition. Run cleanup only settles this attempt.
pub(in crate::app::run::record) const TASK_CLOSE_CANCEL_SOURCE: &str = "task_close";

/// Backstop against a cycle in persisted dispatch records.
pub(super) const MAX_CHILD_CANCEL_CASCADE_DEPTH: usize = 8;

pub(crate) const CANCELLATION_REQUEST_AUDIT: &str = "pipeline.run.cancel.requested";

pub(crate) const CANCELLATION_SIGNAL_AUDIT: &str = "pipeline.run.cancel.signal_acknowledged";

pub(crate) const CANCELLATION_COMPLETION_AUDIT: &str = "pipeline.run.cancel.completed";

#[cfg(unix)]
pub(crate) const CANCELLATION_WORKER_EXIT_AUDIT: &str = "pipeline.run.cancel.worker_exit";

/// How long a cancellation request keeps a run's terminal outcome for its
/// canceller. Far past a normal settle (a TERM and KILL grace per stopped
/// process, then a failure handoff) and short enough that a canceller that
/// crashed leaves the run only briefly unreconciled.
#[cfg(unix)]
pub(super) const CANCELLATION_SETTLE_GRACE_SECONDS: i64 = 120;

#[derive(Clone, Copy)]
pub(in crate::app::run::record) struct CancellationRequest<'a> {
    pub actor: &'a str,
    pub source: &'a str,
    pub reason: Option<&'a str>,
    pub block_task: bool,
    /// Keep the stopped run's candidate through its failure handoff, as a
    /// parent whose wait expired asks for [ORB-15643]. Cascades with the
    /// reason, so a timed-out gate's delivery child keeps its candidate too.
    pub keep_candidate: bool,
}

#[derive(Clone, Copy)]
pub(in crate::app::run::record) enum CancelChildSettlement {
    Settle { depth: usize },
    DoNotSettle,
}

#[derive(Clone, Copy, Default)]
pub(in crate::app::run::record) struct CancelSignal<'a> {
    pub attempted: bool,
    pub outcome: Option<&'a str>,
}

#[cfg(unix)]
struct ActiveCancellation {
    request_id: String,
    requested_at: Option<DateTime<Utc>>,
}

pub(in crate::app::run) fn cancel_job_run_for_task_close(
    rt: &Run,
    run_id: &str,
    actor: &str,
    reason: &str,
) -> Result<bool, OrbitError> {
    let source = TASK_CLOSE_CANCEL_SOURCE;
    // Queued cancellation wins atomically against worker start. If the
    // worker won, the ordinary owner path must verify that it stops.
    let result = match cancel_queued_job_run(rt, run_id, actor, source, Some(reason), true) {
        Err(OrbitError::JobRunStateTransition(_)) => {
            cancel_job_run_with_reason_and_policy_and_signal(
                rt,
                run_id,
                actor,
                source,
                Some(reason),
                true,
                signal_run_owner_confirmed,
            )?
        }
        result => result?,
    };
    Ok(result.outcome == JobRunCancelOutcome::Cancelled)
}

pub fn cancel_job_run(rt: &Run, run_id: &str) -> Result<JobRunCancelResult, OrbitError> {
    cancel_job_run_with_context(rt, run_id, "system", "runtime")
}

pub(crate) fn cancel_job_run_with_context(
    rt: &Run,
    run_id: &str,
    actor: &str,
    source: &str,
) -> Result<JobRunCancelResult, OrbitError> {
    cancel_job_run_with_reason(rt, run_id, actor, source, None)
}

/// Cancel a run and preserve the requesting surface and optional reason in
/// its v2 audit trail and coupled task history.
///
/// This is the immediate cancel; a live pull drain's graceful cancel and
/// `force` go through `cancel_job_run_with_options`. [ORB-13663]
/// Cancelling a follower pull drain, or a claimed leaf, also runs a
/// settle-only pass, so nothing the cancelled run was carrying is left
/// holding an owner claim with no process responsible for it. This runs on
/// `already_terminal` too: cancelling a drain that already ended delivers
/// whatever it left behind.
pub fn cancel_job_run_with_reason(
    rt: &Run,
    run_id: &str,
    actor: &str,
    source: &str,
    reason: Option<&str>,
) -> Result<JobRunCancelResult, OrbitError> {
    cancel_job_run_with_reason_and_policy(rt, run_id, actor, source, reason, true)
}

/// Cancel a run while selecting whether cancellation returns coupled tasks
/// to backlog or preserves the legacy blocked state. The policy is
/// persisted before signalling the owner so whichever process finalizes
/// the run applies the same decision.
pub(crate) fn cancel_job_run_with_reason_and_policy(
    rt: &Run,
    run_id: &str,
    actor: &str,
    source: &str,
    reason: Option<&str>,
    block_task: bool,
) -> Result<JobRunCancelResult, OrbitError> {
    cancel_job_run_with_reason_and_policy_and_signal(
        rt,
        run_id,
        actor,
        source,
        reason,
        block_task,
        signal_run_owner_process,
    )
}

pub(in crate::app::run::record) fn cancel_job_run_with_reason_and_policy_and_signal<F>(
    rt: &Run,
    run_id: &str,
    actor: &str,
    source: &str,
    reason: Option<&str>,
    block_task: bool,
    signal: F,
) -> Result<JobRunCancelResult, OrbitError>
where
    F: FnOnce(&JobRun) -> Result<String, OrbitError>,
{
    let request = CancellationRequest {
        actor,
        source,
        reason,
        block_task,
        keep_candidate: false,
    };
    let mut result = cancel_job_run_cascading(rt, run_id, request, signal, 0)?;
    if source != TASK_CLOSE_CANCEL_SOURCE {
        result.pull_settlements = pull_settlements_after_cancel(rt, run_id);
    }
    Ok(result)
}

/// The settle-only pass a cancellation owes: every pending settlement
/// when a pull drain was cancelled, the leaf's own when a claimed leaf
/// was. A run that is neither reads nothing from the owner.
pub(in crate::app::run::record) fn pull_settlements_after_cancel(
    rt: &Run,
    run_id: &str,
) -> Vec<PullSettlementEntry> {
    let is_pull_drain = get_job_run_backend(rt.stored(), run_id)
        .ok()
        .flatten()
        .is_some_and(|run| run.job_id == PULL_DRAIN_JOB);
    if is_pull_drain {
        return JobPullSettlement(rt).settle_workspace_pulls();
    }
    JobPullSettlement(rt)
        .deliver_leaf_settlement(run_id)
        .into_iter()
        .collect()
}

pub(in crate::app::run::record) fn cancel_job_run_cascading<F>(
    rt: &Run,
    run_id: &str,
    request: CancellationRequest<'_>,
    signal: F,
    depth: usize,
) -> Result<JobRunCancelResult, OrbitError>
where
    F: FnOnce(&JobRun) -> Result<String, OrbitError>,
{
    let run = get_job_run_backend(rt.stored(), run_id)?
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::JobRun, run_id.to_string()))?;
    let request_id = audit_execution_id("cancel");
    let request = CancellationRequest {
        reason: request
            .reason
            .map(str::trim)
            .filter(|reason| !reason.is_empty()),
        ..request
    };

    if run.state.is_terminal() {
        record_cancellation_request(
            rt.stored(),
            &run,
            &request_id,
            request.actor,
            request.source,
            request.reason,
            request.block_task,
        )?;
        record_cancellation_completion(
            rt.stored(),
            &run,
            &request_id,
            "already_terminal",
            None,
            None,
        )?;
        return Ok(cancellation_result(
            &run,
            JobRunCancelOutcome::AlreadyTerminal,
            run.state,
            false,
            None,
            request.actor,
            request.source,
        ));
    }
    run.state
        .try_transition(orbit_types::workflow::RunEvent::Cancel)
        .map_err(|msg| {
            OrbitError::JobValidation(format!("cannot cancel job run '{}': {}", run_id, msg))
        })?;
    record_cancellation_request(
        rt.stored(),
        &run,
        &request_id,
        request.actor,
        request.source,
        request.reason,
        request.block_task,
    )?;
    persist_task_cancellation_policy(rt.stored(), &run, task_cancellation_policy(request))?;
    #[cfg(unix)]
    let step_children = StepChildren::bind(rt.stored(), &run.run_id);
    let signal_attempted = run.pid.is_some()
        && (run.state == JobRunState::Running
            || (request.source == TASK_CLOSE_CANCEL_SOURCE && run.state == JobRunState::Retrying));
    let signal_outcome = if signal_attempted {
        match signal(&run) {
            Ok(outcome) => {
                record_cancellation_signal_acknowledgement(
                    rt.stored(),
                    &run,
                    &request_id,
                    &outcome,
                )?;
                // A signalled worker never runs its own teardown, so the
                // plugin broker socket of the step it was running would
                // outlive it. Only directories whose owner is gone go.
                #[cfg(unix)]
                sweep_orphaned(&rt.base().global_root());
                Some(outcome)
            }
            Err(error) => {
                log_best_effort(
                    "record cancellation failure",
                    &run.run_id,
                    record_cancellation_completion(
                        rt.stored(),
                        &run,
                        &request_id,
                        "failed",
                        None,
                        Some(&error.to_string()),
                    ),
                );
                return Err(error);
            }
        }
    } else {
        None
    };

    // Provider CLIs and the children of shell and script steps run in their
    // own process groups, so the owner signal above never reaches them. Stop
    // the ones this run still has open before its reservations are released,
    // or they keep editing the worktree under a run that reports `cancelled`.
    // Both are tried before either failure is reported.
    #[cfg(unix)]
    let steps_stopped = step_children.stop();
    #[cfg(not(unix))]
    let steps_stopped: Result<(), OrbitError> = Ok(());
    let stopped = stop_run_provider_processes(rt.stored(), &run)
        .and_then(|providers| steps_stopped.map(|()| providers));
    let providers_stopped = match stopped {
        Ok(stopped) => stopped,
        Err(error) => {
            log_best_effort(
                "record cancellation failure",
                &run.run_id,
                record_cancellation_completion(
                    rt.stored(),
                    &run,
                    &request_id,
                    "failed",
                    None,
                    Some(&error.to_string()),
                ),
            );
            return Err(error);
        }
    };

    // The worker can reach a real terminal outcome while its owner is
    // being signalled. That outcome is authoritative: cancellation lost
    // the race and is an idempotent already-terminal result, not a second
    // terminalization attempt or a terminal-outcome conflict.
    let after_signal = get_job_run_backend(rt.stored(), run_id)?
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::JobRun, run_id.to_string()))?;
    if after_signal.state.is_terminal() {
        record_cancellation_completion(
            rt.stored(),
            &after_signal,
            &request_id,
            "already_terminal",
            signal_outcome.as_deref(),
            None,
        )?;
        return Ok(cancellation_result(
            &run,
            JobRunCancelOutcome::AlreadyTerminal,
            after_signal.state,
            signal_attempted,
            signal_outcome,
            request.actor,
            request.source,
        )
        .with_providers_stopped(providers_stopped));
    }

    // [ORB-15314] With the reviewer stopped, keep its uncommitted repair
    // before finalization settles the run on what it left.
    if request.source != TASK_CLOSE_CANCEL_SOURCE {
        keep_interrupted_review(rt, &after_signal, true);
    }
    if request.keep_candidate {
        keep_timed_out_candidate(rt, &after_signal, request);
    }
    let now = chrono::Utc::now();
    let duration_ms = run
        .started_at
        .map(|s| now.signed_duration_since(s).num_milliseconds().max(0) as u64);
    let diagnostic = cancellation_note(request.actor, request.reason);
    finalize_job_run_with_reservation_cleanup_and_diagnostic(
        rt,
        run_id,
        JobRunState::Cancelled,
        now,
        duration_ms,
        TaskReservationReleaseReason::RunTerminal,
        Some(("RUN_CANCELLED", &diagnostic)),
    )?;
    let cancelled_run = get_job_run_backend(rt.stored(), run_id)?
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::JobRun, run_id.to_string()))?;
    if cancelled_run.state != JobRunState::Cancelled {
        if cancelled_run.state.is_terminal() {
            record_cancellation_completion(
                rt.stored(),
                &cancelled_run,
                &request_id,
                "already_terminal",
                signal_outcome.as_deref(),
                None,
            )?;
            return Ok(cancellation_result(
                &run,
                JobRunCancelOutcome::AlreadyTerminal,
                cancelled_run.state,
                signal_attempted,
                signal_outcome,
                request.actor,
                request.source,
            )
            .with_providers_stopped(providers_stopped));
        }
        let detail = cancelled_run
            .state
            .try_transition(orbit_types::workflow::RunEvent::Cancel)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_else(|| {
                format!(
                    "stored state remained {} after cancellation",
                    cancelled_run.state
                )
            });
        return Err(OrbitError::JobValidation(format!(
            "cannot cancel job run '{}': {}",
            run_id, detail
        )));
    }
    record_cancelled_run(
        rt,
        &cancelled_run,
        &request_id,
        request,
        run.state,
        CancelChildSettlement::Settle { depth },
        CancelSignal {
            attempted: signal_attempted,
            outcome: signal_outcome.as_deref(),
        },
    )?;
    Ok(cancellation_result(
        &run,
        JobRunCancelOutcome::Cancelled,
        JobRunState::Cancelled,
        signal_attempted,
        signal_outcome,
        request.actor,
        request.source,
    )
    .with_providers_stopped(providers_stopped))
}

/// Record the durable audit, pipeline state, optional child dispatch
/// settlement, event and completion audit for a run that just became
/// `cancelled`, in that order.
pub(in crate::app::run::record) fn record_cancelled_run(
    rt: &Run,
    cancelled: &JobRun,
    request_id: &str,
    request: CancellationRequest<'_>,
    previous_state: JobRunState,
    child_settlement: CancelChildSettlement,
    signal: CancelSignal<'_>,
) -> Result<(), OrbitError> {
    record_run_cancelled_audit(
        rt.stored(),
        cancelled,
        request_id,
        request.actor,
        request.source,
        request.reason,
        previous_state,
    )?;
    mark_cancelled_pipeline_state(rt.stored(), cancelled)?;
    if let CancelChildSettlement::Settle { depth } = child_settlement {
        settle_child_dispatches_on_cancel(rt, cancelled, request, depth)?;
    }
    crate::runtime::record_event(
        rt.base(),
        OrbitEvent::JobRunCancelled {
            job_id: cancelled.job_id.clone(),
            run_id: cancelled.run_id.clone(),
            previous_state: Some(previous_state.to_string()),
            final_state: Some(JobRunState::Cancelled.to_string()),
            actor: Some(request.actor.to_string()),
            source: Some(request.source.to_string()),
            signal_attempted: Some(signal.attempted),
            signal_outcome: signal.outcome.map(str::to_string),
        },
    )?;
    record_cancellation_completion(
        rt.stored(),
        cancelled,
        request_id,
        "cancelled",
        signal.outcome,
        None,
    )
}

/// Stop the provider children `run` still has open on its audit trail and
/// return how many were running. Unreadable evidence, an unverified
/// provider, or a survivor fails cancellation before ownership is released.
#[cfg(unix)]
fn stop_run_provider_processes(rt: &Stored, run: &JobRun) -> Result<usize, OrbitError> {
    let processes = rt
        .collect_run_provider_processes_with(
            &run.run_id,
            orbit_common::process::identity::probe_process_liveness,
        )
        .map_err(|error| OrbitError::RunProviderTeardownUnconfirmed {
            pid: None,
            reason: format!("could not read provider process evidence: {error}"),
        })?;
    let mut stopped = 0usize;
    for process in processes.iter().filter(|process| !process.finished) {
        match stop_provider_process(process.pid, process.pid_start_time.as_deref())? {
            ProviderStop::Stopped => stopped += 1,
            ProviderStop::NotRunning => {}
            ProviderStop::Unverified => {
                return Err(OrbitError::RunProviderTeardownUnconfirmed {
                    pid: Some(process.pid),
                    reason: "provider liveness or identity could not be verified; no signal sent"
                        .to_string(),
                });
            }
        }
    }
    Ok(stopped)
}

#[cfg(not(unix))]
fn stop_run_provider_processes(rt: &Base, _run: &JobRun) -> Result<usize, OrbitError> {
    let _ = rt;
    Ok(0)
}

pub fn archive_job_run(rt: &Run, run_id: &str) -> Result<(), OrbitError> {
    let run = show_job_run(rt, run_id)?;
    if matches!(run.state, JobRunState::Pending | JobRunState::Running) {
        return Err(OrbitError::JobValidation(format!(
            "job run '{}' is active and cannot be archived",
            run_id
        )));
    }
    let job_id = rt.stored().stores().jobs().archive_job_run(run_id)?;
    crate::runtime::record_event(
        rt.base(),
        OrbitEvent::JobRunArchived {
            job_id,
            run_id: run_id.to_string(),
        },
    )
}

pub fn delete_job_run(rt: &Run, run_id: &str) -> Result<(), OrbitError> {
    if let Some(run) = get_job_run_backend(rt.stored(), run_id)? {
        reconcile_stale_job_run(rt, &run)?;
    }
    if let Some(run) = get_job_run_backend(rt.stored(), run_id)?
        && matches!(run.state, JobRunState::Pending | JobRunState::Running)
    {
        return Err(OrbitError::JobValidation(format!(
            "job run '{}' is active and cannot be deleted",
            run_id
        )));
    }
    let job_id = rt.stored().stores().jobs().delete_job_run(run_id)?;
    crate::runtime::record_event(
        rt.base(),
        OrbitEvent::JobRunDeleted {
            job_id,
            run_id: run_id.to_string(),
        },
    )
}

pub(in crate::app::run::record) fn task_cancellation_policy(
    request: CancellationRequest<'_>,
) -> TaskCancellationPolicy {
    let provenance = RunCancellationProvenance::new(request.actor, request.source, request.reason);
    TaskCancellationPolicy {
        block: request.block_task,
        note: cancellation_note(&provenance.actor, provenance.reason.as_deref()),
        provenance: Some(provenance),
    }
}

pub(in crate::app::run::record) fn cancellation_note(actor: &str, reason: Option<&str>) -> String {
    match reason.map(str::trim).filter(|reason| !reason.is_empty()) {
        Some(reason) => format!("run cancelled by {actor}: {reason}"),
        None => format!("run cancelled by {actor}"),
    }
}

pub(in crate::app::run::record) fn cancellation_result(
    run: &JobRun,
    outcome: JobRunCancelOutcome,
    final_state: JobRunState,
    signal_attempted: bool,
    signal_outcome: Option<String>,
    actor: &str,
    source: &str,
) -> JobRunCancelResult {
    JobRunCancelResult {
        run_id: run.run_id.clone(),
        outcome,
        previous_state: run.state.to_string(),
        final_state: final_state.to_string(),
        actor: actor.to_string(),
        source: source.to_string(),
        signal_attempted,
        signal_outcome,
        provider_processes_stopped: 0,
        pull_settlements: Vec::new(),
        waiting_leaves: Vec::new(),
        forced_runs: Vec::new(),
        unstopped_leaves: Vec::new(),
        unstopped_children: Vec::new(),
    }
}

/// The newest cancellation request that has not conclusively failed or
/// observed a pre-existing terminal outcome. Worker supervision uses this to
/// avoid converting an expected TERM/KILL exit into a run failure before the
/// signalling caller verifies that every owned target stopped.
///
/// A pure read of the run's own audit trail, so a supervisor can answer it
/// from the audit store alone.
#[cfg(unix)]
pub(crate) fn active_cancellation_request(
    store: &Store,
    run_id: &str,
) -> Result<Option<String>, OrbitError> {
    Ok(newest_active_cancellation(store, run_id)?.map(|active| active.request_id))
}

/// Whether a cancellation of `run_id` may still finish and record its outcome.
/// Its signal is what makes the owner read as gone, so reconciliation asks this
/// before treating a dead owner as worker loss. Limited to
/// [`CANCELLATION_SETTLE_GRACE_SECONDS`] so a canceller that died without
/// reporting cannot hold the run; reconciliation then finalizes it as usual.
#[cfg(unix)]
pub(in crate::app::run::record) fn cancellation_is_settling(
    store: &Store,
    run_id: &str,
) -> Result<bool, OrbitError> {
    let settle_grace = chrono::Duration::seconds(CANCELLATION_SETTLE_GRACE_SECONDS);
    Ok(newest_active_cancellation(store, run_id)?
        .and_then(|active| active.requested_at)
        .is_some_and(|requested_at| Utc::now().signed_duration_since(requested_at) < settle_grace))
}

#[cfg(unix)]
fn newest_active_cancellation(
    store: &Store,
    run_id: &str,
) -> Result<Option<ActiveCancellation>, OrbitError> {
    let audits = store.read()?.audit_event().list(&AuditEventFilter {
        job_run_id: Some(run_id.to_string()),
        limit: 200,
        ..AuditEventFilter::default()
    })?;
    let mut completions = HashMap::<String, String>::new();
    let mut requests = Vec::new();
    for audit in audits {
        let Some(tool) = audit.tool_name.as_deref() else {
            continue;
        };
        if !matches!(
            tool,
            CANCELLATION_REQUEST_AUDIT | CANCELLATION_COMPLETION_AUDIT
        ) {
            continue;
        }
        let Some(arguments) = audit
            .arguments_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        else {
            continue;
        };
        let Some(request_id) = arguments.get("request_id").and_then(Value::as_str) else {
            continue;
        };
        if tool == CANCELLATION_COMPLETION_AUDIT {
            if let Some(outcome) = arguments.get("outcome").and_then(Value::as_str) {
                completions
                    .entry(request_id.to_string())
                    .or_insert_with(|| outcome.to_string());
            }
        } else {
            requests.push(ActiveCancellation {
                request_id: request_id.to_string(),
                requested_at: arguments
                    .get("requested_at")
                    .and_then(Value::as_str)
                    .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                    .map(|at| at.with_timezone(&Utc)),
            });
        }
    }
    let inactive: HashSet<&str> = completions
        .iter()
        .filter_map(|(request_id, outcome)| {
            matches!(outcome.as_str(), "failed" | "already_terminal").then_some(request_id.as_str())
        })
        .collect();
    Ok(requests
        .into_iter()
        .find(|request| !inactive.contains(request.request_id.as_str())))
}
