//! Stale-run reconciliation, terminal timing repair, and audit helpers.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::process::identity::{ProcessLiveness, is_stable_token, probe_process_liveness};
use orbit_store::Store;
use orbit_store::contract::{
    ReleasedTaskReservation, TaskReservationOwnedConflictsParams, TaskReservationReleaseReason,
};
use orbit_tools::ReservationOwnerContext;
use orbit_types::record::OrbitEvent;
use orbit_types::workflow::{JobRun, JobRunState, OPERATOR_STOPPED_ERROR_CODE};
use serde_json::Value;
use std::collections::BTreeSet;

use super::WORKER_TERMINATED_ERROR_CODE;
#[cfg(unix)]
use super::action::cancellation_is_settling;
#[cfg(unix)]
use super::owner::OwnerIdentity;
use super::owner::{
    PendingStaleReason, owner_identity_error_code, pending_run_stale_reason,
    running_run_owner_is_stale, running_run_owner_stale_reason, stale_job_run_message,
    stale_pending_run_message,
};
#[cfg(unix)]
use super::step_child::group_left_behind;
use super::worker_exit::{self, reconciled_worker_exit_clause, recorded_host_manager_stop};
use crate::app::run::log_best_effort;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::audit::run::RunTrailBody;
use crate::runtime::run::task_coupling::StaleTaskReservation;
use crate::runtime::stored::locks::{
    PreparedGrant, STALE_OWNER_RECONCILE_LIMIT, emit_expired_reservation_events, prepare_reserve,
    workspace_orbit_dir, workspace_task_reservation_id,
};

/// Call-scoped reuse of healthy owner classifications.
///
/// Keyed by run/owner identity so a later row with a different pid, token, or
/// state is classified again. Stale verdicts are never stored: orphan
/// finalization always rereads the durable row. The set lives only for one
/// list/history call.
#[derive(Default)]
pub(super) struct ReconcilePass {
    healthy: Vec<OwnerSnapshotKey>,
}

impl ReconcilePass {
    fn key(run: &JobRun) -> OwnerSnapshotKey {
        OwnerSnapshotKey {
            run_id: run.run_id.clone(),
            state: run.state,
            pid: run.pid,
            pid_start_time: run.pid_start_time.clone(),
        }
    }

    fn has_healthy(&self, run: &JobRun) -> bool {
        self.healthy.contains(&Self::key(run))
    }

    fn remember_healthy(&mut self, run: &JobRun) {
        self.healthy.push(Self::key(run));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OwnerSnapshotKey {
    run_id: String,
    state: JobRunState,
    pid: Option<u32>,
    pid_start_time: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProviderFinalizationGuard {
    Clear,
    Alive,
    Unknown,
}

/// [ORB-10002] Best-effort orphan scan at workspace open. Marks stuck
/// `running` runs with a conclusively-dead owner as `interrupted`; when
/// owner liveness cannot be determined confidently the run is left alone
/// (see `owner::classify_run_owner`). Never fails runtime construction.
/// [ORB-10070] The same scan finalizes orphaned `pending` runs (claimed
/// worker conclusively gone, or never claimed past the grace window) so a
/// terminal parent's queued children cannot stay `pending` forever.
pub(crate) fn reconcile_stale_job_runs_on_open<'a>(
    stored: &Stored,
    run: impl Fn() -> Result<&'a Run, OrbitError>,
) {
    match reconcile_candidates(stored, run, None, &mut ReconcilePass::default()) {
        Ok(0) => {}
        Ok(reconciled) => {
            tracing::info!(
                target: "orbit.core.job_run",
                reconciled,
                "orphan scan at workspace open reconciled interrupted job runs",
            );
        }
        Err(error) => {
            tracing::warn!(
                target: "orbit.core.job_run",
                error = %error,
                "orphan scan at workspace open failed; stale runs will be \
                 reconciled lazily by job run queries",
            );
        }
    }
}

/// Read-only orphan probe for `orbit doctor`: `running` runs whose
/// recorded owner process is conclusively gone, without mutating any
/// state. The mutating counterpart is `reconcile_stale_job_runs`.
pub(crate) fn list_orphaned_running_job_runs(rt: &Stored) -> Result<Vec<JobRun>, OrbitError> {
    Ok(rt
        .stores()
        .jobs()
        .list_all_pending_or_running_runs()?
        .into_iter()
        .filter(|run| run.state == JobRunState::Running && running_run_owner_is_stale(run))
        .filter(|run| !job_run_is_parked(rt, run))
        .collect())
}

/// [ORB-10070] Read-only orphan probe for `orbit doctor`: `pending` runs
/// with no live worker (claimed owner conclusively gone, or never claimed
/// past the grace window), without mutating any state.
pub(crate) fn list_orphaned_pending_job_runs(rt: &Stored) -> Result<Vec<JobRun>, OrbitError> {
    Ok(rt
        .stores()
        .jobs()
        .list_all_pending_or_running_runs()?
        .into_iter()
        .filter(|run| pending_run_stale_reason(run).is_some())
        .collect())
}

/// The runs the two orphan probes consider conclusively orphaned.
fn orphaned_job_run_ids(rt: &Stored) -> Result<BTreeSet<String>, OrbitError> {
    let mut orphaned_run_ids = list_orphaned_running_job_runs(rt)?
        .into_iter()
        .map(|orphan| orphan.run_id)
        .collect::<BTreeSet<_>>();
    orphaned_run_ids.extend(
        list_orphaned_pending_job_runs(rt)?
            .into_iter()
            .map(|orphan| orphan.run_id),
    );
    Ok(orphaned_run_ids)
}

/// Read-only stale-reservation classification used by `orbit doctor`:
/// the kernel's classifier, given the runs the orphan probes report.
pub(crate) fn list_stale_task_reservations(
    rt: &Stored,
) -> Result<Vec<StaleTaskReservation>, OrbitError> {
    let reservations = rt.inspect_active_reservations()?;
    let orphaned_run_ids = orphaned_job_run_ids(rt)?;
    rt.list_stale_task_reservations_among(reservations, orphaned_run_ids)
}

/// Release reservations that are still conclusively stale when re-read
/// immediately before their individual mutation. Replays are no-ops.
pub fn release_stale_task_reservations(rt: &Stored) -> Result<usize, OrbitError> {
    let candidate_ids = list_stale_task_reservations(rt)?
        .into_iter()
        .map(|candidate| candidate.reservation_id)
        .collect::<Vec<_>>();
    if candidate_ids.is_empty() {
        return Ok(0);
    }
    let orphaned_run_ids = orphaned_job_run_ids(rt)?;
    rt.release_task_reservations_still_stale(candidate_ids, orphaned_run_ids)
}

/// Before a lock grant judges `requested_files`: release the reservations
/// on them whose owner run is absent, terminal, or found stale and
/// reconciled here.
pub fn reconcile_stale_owned_reservations_for_files(
    rt: &Run,
    requested_files: &[String],
    limit: usize,
) -> Result<Vec<ReleasedTaskReservation>, OrbitError> {
    let candidates = rt
        .stored()
        .stores()
        .task_reservations()
        .list_owned_task_reservation_conflicts(TaskReservationOwnedConflictsParams {
            workspace_orbit_dir: workspace_orbit_dir(rt.base()),
            workspace_id: workspace_task_reservation_id(rt.base())?,
            requested_files: requested_files.to_vec(),
            limit,
        })?;
    emit_expired_reservation_events(rt.stored(), &candidates.expired_reservations)?;

    let mut released = Vec::new();
    let mut inspected_owner_run_ids = BTreeSet::new();
    for reservation in candidates.reservations {
        let Some(owner_run_id) = reservation.owner_run_id.as_deref() else {
            continue;
        };
        if !inspected_owner_run_ids.insert(owner_run_id.to_string()) {
            continue;
        }

        match rt.stored().stores().jobs().get_job_run(owner_run_id)? {
            Some(run) if run.state.is_terminal() => {
                released.extend(rt.stored().release_task_reservations_for_owner_run_id(
                    owner_run_id,
                    TaskReservationReleaseReason::StaleRunReconciled,
                )?);
            }
            Some(run) => {
                if reconcile_stale_job_run(rt, &run)? {
                    released.extend(rt.stored().release_task_reservations_for_owner_run_id(
                        owner_run_id,
                        TaskReservationReleaseReason::StaleRunReconciled,
                    )?);
                }
            }
            None => {
                released.extend(rt.stored().release_task_reservations_for_owner_run_id(
                    owner_run_id,
                    TaskReservationReleaseReason::StaleRunReconciled,
                )?);
            }
        }
    }
    Ok(released)
}

/// Grant a lock request the kernel prepared, after releasing the stale
/// owners on the surface it is about to judge.
pub(crate) fn grant_after_stale_owner_reconcile<T>(
    rt: &Run,
    prepared: PreparedGrant<'_, T>,
) -> Result<T, OrbitError> {
    if let Some(files) = prepared.stale_owner_surface() {
        reconcile_stale_owned_reservations_for_files(rt, files, STALE_OWNER_RECONCILE_LIMIT)?;
    }
    prepared.grant()
}

/// Reserve task locks for the caller.
pub fn reserve_task_locks(
    rt: &Run,
    input: Value,
    agent: Option<String>,
    model: Option<String>,
    reservation_owner: Option<ReservationOwnerContext>,
) -> Result<Value, OrbitError> {
    let prepared = prepare_reserve(rt.stored(), input, agent, model, reservation_owner)?;
    grant_after_stale_owner_reconcile(rt, prepared)
}

/// [ORB-20158] Whether `run` is live and parked on an auto-task step: its
/// worker exited on purpose and the owner clock resumes it, so its dead
/// owner is not worker loss. An unreadable state is not a park.
fn job_run_is_parked(rt: &Stored, run: &JobRun) -> bool {
    run.state == JobRunState::Running
        && super::action::read_run_state(rt, &run.run_id)
            .ok()
            .flatten()
            .is_some_and(|state| state.parked_wait().is_some())
}

pub(crate) fn reconcile_stale_job_runs(
    rt: &Run,
    job_id: Option<&str>,
) -> Result<usize, OrbitError> {
    reconcile_stale_job_runs_with_pass(rt, job_id, &mut ReconcilePass::default())
}

pub(super) fn reconcile_stale_job_runs_with_pass(
    rt: &Run,
    job_id: Option<&str>,
    pass: &mut ReconcilePass,
) -> Result<usize, OrbitError> {
    reconcile_candidates(rt.stored(), || Ok(rt), job_id, pass)
}

fn reconcile_candidates<'a>(
    stored: &Stored,
    runtime: impl Fn() -> Result<&'a Run, OrbitError>,
    job_id: Option<&str>,
    pass: &mut ReconcilePass,
) -> Result<usize, OrbitError> {
    let _scan = tracing::debug_span!(
        target: "orbit.core.job_run.reconcile",
        "stale_job_run_scan",
        job_id,
    )
    .entered();
    let runs = if let Some(job_id) = job_id {
        stored
            .stores()
            .jobs()
            .list_pending_or_running_job_runs(job_id)?
    } else {
        stored.stores().jobs().list_all_pending_or_running_runs()?
    };

    let mut reconciled = 0usize;
    for run in runs {
        if reconcile_candidate(stored, &runtime, &run, pass)? {
            reconciled += 1;
        }
    }
    Ok(reconciled)
}

/// Whether a stale-run pass would write to `run` now, read without writing:
/// a terminal run whose timing is incomplete, or an unparked run whose owner
/// is gone, whose outcome no cancellation owns, and whose provider evidence
/// allows finalization. The one predicate the host's maintenance lists
/// candidates by and checks again before it finalizes one.
fn stale_job_run_finalizable(stored: &Stored, run: &JobRun) -> bool {
    if stored.is_write_free() {
        return false;
    }
    if terminal_run_timing_is_incomplete(run) {
        return true;
    }
    #[cfg(unix)]
    if cancellation_owns_outcome(stored, &run.run_id) {
        return false;
    }
    stale_job_run_diagnostic(run).is_some()
        && !job_run_is_parked(stored, run)
        && provider_evidence_allows_orphan_finalization(
            stored,
            &run.run_id,
            &probe_process_liveness,
        )
}

/// The ids of the pending or running runs [`stale_job_run_finalizable`]
/// accepts now.
pub(crate) fn stale_job_run_candidates(stored: &Stored) -> Result<Vec<String>, OrbitError> {
    Ok(stored
        .stores()
        .jobs()
        .list_all_pending_or_running_runs()?
        .into_iter()
        .filter(|run| stale_job_run_finalizable(stored, run))
        .map(|run| run.run_id)
        .collect())
}

/// Whether some workspace in this host's store has a pending or running run of
/// `job_id` whose worker is not conclusively gone. Reads only: an orphaned row,
/// left to the usual reconciliation, does not count as live.
pub(crate) fn job_live_on_host(rt: &Stored, job_id: &str) -> Result<bool, OrbitError> {
    Ok(rt
        .sqlite_store()?
        .read()?
        .job_run()
        .list_active_in_all_workspaces(job_id)?
        .iter()
        .any(|run| stale_job_run_diagnostic(run).is_none()))
}

/// Reconcile the one run `run_id` names, rereading it first, when
/// [`stale_job_run_finalizable`] still accepts it; whether it was changed.
pub(crate) fn reconcile_stale_job_run_by_id(rt: &Run, run_id: &str) -> Result<bool, OrbitError> {
    match super::query::get_job_run_backend(rt.stored(), run_id)? {
        Some(run) if stale_job_run_finalizable(rt.stored(), &run) => {
            reconcile_stale_job_run(rt, &run)
        }
        _ => Ok(false),
    }
}

pub(crate) fn reconcile_stale_job_run(rt: &Run, run: &JobRun) -> Result<bool, OrbitError> {
    reconcile_stale_job_run_with_pass(rt, run, &mut ReconcilePass::default())
}

fn reconcile_stale_job_run_with_pass(
    rt: &Run,
    run: &JobRun,
    pass: &mut ReconcilePass,
) -> Result<bool, OrbitError> {
    reconcile_candidate(rt.stored(), || Ok(rt), run, pass)
}

/// Only finalization needs the engine and delivery ports. In particular a
/// healthy, parked or still provider-owned row leaves those layers unopened.
fn reconcile_candidate<'a>(
    stored: &Stored,
    runtime: impl FnOnce() -> Result<&'a Run, OrbitError>,
    run: &JobRun,
    pass: &mut ReconcilePass,
) -> Result<bool, OrbitError> {
    // Reconciliation finalizes orphans and repairs timing: it writes. A
    // write-free process can only read what the run record already says,
    // and attempting the write would fail the whole read command.
    if stored.is_write_free() {
        return Ok(false);
    }
    if terminal_run_timing_is_incomplete(run) {
        return repair_terminal_job_run_timing(stored, run);
    }
    if pass.has_healthy(run) {
        return Ok(false);
    }
    if stale_job_run_diagnostic(run).is_none() || job_run_is_parked(stored, run) {
        if !run.state.is_terminal() {
            pass.remember_healthy(run);
        }
        return Ok(false);
    }
    if !provider_evidence_allows_orphan_finalization(stored, &run.run_id, &probe_process_liveness) {
        return Ok(false);
    }

    finalize_orphaned_job_run_with_provider_probe(runtime()?, &run.run_id, &probe_process_liveness)
}

/// [ORB-10002] Orphaned runs (owner process conclusively gone) become
/// `interrupted`, not `failed`: the job did not fail, its worker died.
/// Interrupted runs are resumable from their step checkpoints via
/// `orbit job resume <run_id>`. [ORB-12969] Their coupled `in-progress`
/// tasks are blocked with a `workflow_run_interrupted` note naming the run
/// and error code; the resume re-admits them. A running worker whose
/// recorded exit, or with no exit row its validated stop evidence, shows the
/// host manager sent the terminating signal is `held` under
/// `operator_stopped` instead, and is not a failure.
fn finalize_orphaned_job_run_with_provider_probe<P>(
    rt: &Run,
    run_id: &str,
    provider_probe: &P,
) -> Result<bool, OrbitError>
where
    P: Fn(u32, Option<&str>) -> ProcessLiveness,
{
    // [ORB-11116] The scan's candidate snapshot can go stale while a real
    // worker is terminalizing. Re-read at the interruption boundary and
    // re-run both state and owner classification so a completed run never
    // receives a later interruption attempt (or its conflict diagnostic).
    let Some(current) = super::query::get_job_run_backend(rt.stored(), run_id)? else {
        return Ok(false);
    };
    let Some((error_code, message)) = stale_job_run_diagnostic(&current) else {
        return Ok(false);
    };
    if job_run_is_parked(rt.stored(), &current) {
        return Ok(false);
    }
    #[cfg(unix)]
    if cancellation_owns_outcome(rt.stored(), &current.run_id) {
        return Ok(false);
    }
    if !provider_evidence_allows_orphan_finalization(rt.stored(), &current.run_id, provider_probe) {
        return Ok(false);
    }

    let observed_exit_at = orphaned_worker_exit_at(rt.stored(), &current);
    let finished_at = observed_exit_at.unwrap_or_else(Utc::now);
    let message = if observed_exit_at.is_none() {
        format!(
            "{message}; finish time is orphan detection time (upper bound; worker exit time unobserved)"
        )
    } else {
        message
    };
    let duration_ms = current.started_at.map(|started_at| {
        finished_at
            .signed_duration_since(started_at)
            .num_milliseconds()
            .max(0) as u64
    });
    // [ORB-15314] Keep a stopped reviewer's repair locally; reconciling
    // also runs when a workspace opens, so it pushes nothing.
    super::interrupted_review::keep_interrupted_review(rt, &current, false);
    // Keep the stopped worker's candidate under its rescue ref before
    // finalization, while its worktree still exists; a later sweep may
    // remove that worktree, and the ref is what survives it.
    let rescue_clause = super::rescue_candidate::keep_rescue_candidate(rt.stored(), &current);
    // A host-manager stop is classified only from an exit row already
    // recorded or, with no row, from the worker's validated stop evidence.
    // Reconciliation that wins before either exists still writes
    // `interrupted` / `worker_terminated`. The supervisor can name the
    // sender afterwards and cannot change the terminal state; a settled run
    // is never reclassified.
    let (state, error_code, message) = orphan_settlement(
        rt.stored().stores().host_store(),
        &current,
        &rt.base().paths().logs_dir,
        error_code,
        message,
    );
    // [ORB-12969] The diagnostic is handed to finalization so the coupled
    // tasks' interruption block names the error code; the step itself is
    // recorded below, only once the terminal write has won.
    // The same call freezes a claimed leaf's settlement. Supply the exit
    // evidence now: enriching only the later step cannot amend the outbox.
    let settlement_message = append_run_clauses(
        &message,
        reconciled_worker_exit_clause(
            rt.stored().stores().host_store(),
            &current,
            &rt.base().paths().logs_dir,
        ),
        rescue_clause.as_deref(),
    );
    let changed = super::conflict::finalize_job_run_with_reservation_cleanup_and_diagnostic(
        rt,
        &current.run_id,
        state,
        finished_at,
        duration_ms,
        TaskReservationReleaseReason::StaleRunReconciled,
        Some((&error_code, &settlement_message)),
    )?;
    if !changed {
        return Ok(false);
    }

    let Some(finalized) = super::query::get_job_run_backend(rt.stored(), &current.run_id)? else {
        return Ok(false);
    };
    if finalized.state != state || finalized.finished_at.is_none() {
        return Ok(false);
    }

    // [ORB-17179] Read only now that the terminal write has won, so an
    // exit the worker's supervisor recorded meanwhile is still named.
    let message = append_run_clauses(
        &message,
        reconciled_worker_exit_clause(
            rt.stored().stores().host_store(),
            &current,
            &rt.base().paths().logs_dir,
        ),
        rescue_clause.as_deref(),
    );
    let step_started_at = current.started_at.unwrap_or(current.scheduled_at);
    log_best_effort(
        "record reconciliation diagnostic",
        &current.run_id,
        super::audit_record::record_pipeline_diagnostic_step(
            rt.stored(),
            &current,
            step_started_at,
            finished_at,
            Some(&error_code),
            &message,
            state,
        ),
    );
    crate::runtime::record_event(
        rt.base(),
        OrbitEvent::JobRunCompleted {
            job_id: current.job_id.clone(),
            run_id: current.run_id.clone(),
            state: state.to_string(),
        },
    )?;
    Ok(true)
}

/// A cancel's signal makes the owner read as gone before the canceller has
/// looked at the run again. That dead owner is the cancellation working, not
/// worker loss, so its outcome stays `cancelled`, with the operator's task
/// disposition, rather than `interrupted`. Unreadable evidence defers.
#[cfg(unix)]
fn cancellation_owns_outcome(rt: &Stored, run_id: &str) -> bool {
    cancellation_is_settling(rt.stores().host_store(), run_id).unwrap_or_else(|error| {
        tracing::warn!(
            target: "orbit.core.job_run",
            run_id,
            %error,
            "orphan finalization deferred: cancellation evidence unreadable",
        );
        true
    })
}

/// A stale owner is not sufficient to condemn a run while any durable,
/// still-open provider child is alive or cannot be verified. The audit
/// collector reads the complete trail and process probing verifies the
/// recorded start token and PID namespace before returning `Alive`.
pub(crate) fn provider_evidence_allows_orphan_finalization<P>(
    rt: &Stored,
    run_id: &str,
    provider_probe: &P,
) -> bool
where
    P: Fn(u32, Option<&str>) -> ProcessLiveness,
{
    let evidence = rt
        .collect_run_provider_processes_with(run_id, provider_probe)
        .and_then(|providers| Ok((providers, rt.open_step_processes(run_id)?)));
    let (processes, step_processes) = match evidence {
        Ok(evidence) => evidence,
        Err(error) => {
            tracing::warn!(
                target: "orbit.core.job_run",
                run_id,
                owner = "stale",
                error = %error,
                decision = "defer",
                reason = "provider_evidence_unreadable",
                "orphan finalization provider guard deferred",
            );
            return false;
        }
    };

    let mut open = 0usize;
    let mut alive = 0usize;
    let mut unknown = 0usize;
    let providers = processes
        .iter()
        .filter(|process| !process.finished)
        .map(|process| {
            (
                process.pid,
                process.pid_start_time.as_deref(),
                process.liveness,
            )
        });
    // The child of a shell or script step holds the worktree the same way.
    let steps = step_processes.iter().map(|process| {
        let token = process.pid_start_time.as_deref();
        (process.pid, token, provider_probe(process.pid, token))
    });
    for (pid, token, liveness) in providers.chain(steps) {
        let liveness = match liveness {
            // Its programs may go on in the group it led.
            #[cfg(unix)]
            ProcessLiveness::Exited if group_left_behind(pid, token) => ProcessLiveness::Alive,
            liveness => liveness,
        };
        open += 1;
        match liveness {
            ProcessLiveness::Alive if token.is_some_and(is_stable_token) => {
                alive += 1;
            }
            ProcessLiveness::Alive => unknown += 1,
            ProcessLiveness::Unknown => unknown += 1,
            ProcessLiveness::Exited => {}
        }
    }
    let guard = if alive > 0 {
        ProviderFinalizationGuard::Alive
    } else if unknown > 0 {
        ProviderFinalizationGuard::Unknown
    } else {
        ProviderFinalizationGuard::Clear
    };
    let (decision, reason) = match guard {
        ProviderFinalizationGuard::Clear => ("finalize", "providers_closed_or_absent"),
        ProviderFinalizationGuard::Alive => ("defer", "provider_alive"),
        ProviderFinalizationGuard::Unknown => ("defer", "provider_liveness_unknown"),
    };
    tracing::debug!(
        target: "orbit.core.job_run",
        run_id,
        owner = "stale",
        providers = processes.len(),
        open,
        alive,
        unknown,
        decision,
        reason,
        "orphan finalization provider guard classified durable evidence",
    );

    guard == ProviderFinalizationGuard::Clear
}

/// A matching supervisor's exit observation, if recorded within the run's
/// lifetime. The last activity is only a lower bound: a deterministic step
/// can run silently for minutes, then fail to persist its outcome under
/// contention. Without an observed exit, reconciliation uses detection
/// time and labels that upper bound rather than inventing an early exit.
fn orphaned_worker_exit_at(rt: &Stored, run: &JobRun) -> Option<DateTime<Utc>> {
    let now = Utc::now();
    let floor = run.started_at.unwrap_or(run.scheduled_at);
    worker_exit::recorded_worker_exit(rt.stores().host_store(), &run.run_id, run.pid?)
        .unwrap_or_else(|error| {
            tracing::debug!(
                target: "orbit.core.job_run",
                run_id = %run.run_id,
                error = %error,
                "orphaned worker exit unreadable; stamping detection time",
            );
            None
        })
        .map(|exit| exit.observed_at)
        .filter(|observed| *observed >= floor && *observed <= now)
}

pub(super) fn reconcile_job_run_records_with_pass(
    rt: &Run,
    runs: &[JobRun],
    pass: &mut ReconcilePass,
) -> Result<usize, OrbitError> {
    let mut reconciled = 0usize;
    for run in runs {
        if reconcile_stale_job_run_with_pass(rt, run, pass)? {
            reconciled += 1;
        }
    }
    Ok(reconciled)
}

pub(super) fn list_reconciled_job_history_backend(
    rt: &Run,
    job_id: &str,
    pass: &mut ReconcilePass,
) -> Result<Vec<JobRun>, OrbitError> {
    let runs = super::query::list_job_history_backend(rt.stored(), job_id)?;
    if reconcile_job_run_records_with_pass(rt, &runs, pass)? > 0 {
        super::query::list_job_history_backend(rt.stored(), job_id)
    } else {
        Ok(runs)
    }
}

fn repair_terminal_job_run_timing(rt: &Stored, run: &JobRun) -> Result<bool, OrbitError> {
    let finished_at = match run.finished_at {
        Some(value) => value,
        None => run_finished_at_from_audit(rt, &run.run_id)?.unwrap_or_else(Utc::now),
    };
    let duration_ms = run.duration_ms.or_else(|| {
        run.started_at.map(|started_at| {
            finished_at
                .signed_duration_since(started_at)
                .num_milliseconds()
                .max(0) as u64
        })
    });
    rt.stores()
        .jobs()
        .repair_terminal_job_run_timing(&run.run_id, finished_at, duration_ms)
}

fn run_finished_at_from_audit(
    rt: &Stored,
    run_id: &str,
) -> Result<Option<DateTime<Utc>>, OrbitError> {
    for event in rt.collect_run_audit_events(run_id)? {
        if matches!(event.event_type.as_deref(), Some("run.finished"))
            || matches!(event.body, RunTrailBody::RunFinished { .. })
        {
            return Ok(event.timestamp);
        }
    }
    Ok(None)
}

/// `message` with each present clause appended, in order.
fn append_run_clauses(
    message: &str,
    exit_clause: Option<String>,
    rescue_clause: Option<&str>,
) -> String {
    let mut message = message.to_string();
    for clause in exit_clause.as_deref().into_iter().chain(rescue_clause) {
        message = format!("{message}; {clause}");
    }
    message
}

/// `held` / `operator_stopped` when `run`'s recorded exit is a host-manager
/// stop; otherwise the stale diagnostic's interrupted failure.
fn orphan_settlement(
    store: &Store,
    run: &JobRun,
    logs_dir: &std::path::Path,
    error_code: String,
    message: String,
) -> (JobRunState, String, String) {
    let host_stop = error_code == WORKER_TERMINATED_ERROR_CODE
        && recorded_host_manager_stop(store, run, logs_dir);
    if host_stop {
        (
            JobRunState::Held,
            OPERATOR_STOPPED_ERROR_CODE.to_string(),
            host_manager_stop_message(&message),
        )
    } else {
        (JobRunState::Interrupted, error_code, message)
    }
}

fn host_manager_stop_message(message: &str) -> String {
    const INTERRUPTED: &str =
        "marked interrupted because recorded worker process is no longer alive";
    const HELD: &str = "marked held because the host manager stopped its worker";
    match message.split_once(INTERRUPTED) {
        Some((head, tail)) => format!("{head}{HELD}{tail}"),
        None => {
            format!("job run marked held because the host manager stopped its worker; {message}")
        }
    }
}

/// The diagnostic for a currently stale non-terminal run. Keeping
/// classification and message construction together lets reconciliation
/// repeat the authoritative decision against a fresh durable row.
fn stale_job_run_diagnostic(run: &JobRun) -> Option<(String, String)> {
    // [ORB-10070] Orphaned queued runs (claimed worker conclusively gone, or
    // never claimed past the grace window) finalize exactly like orphaned
    // running runs. Each diagnostic is built from one classification result.
    if let Some(reason) = pending_run_stale_reason(run) {
        let code = match reason {
            #[cfg(unix)]
            PendingStaleReason::Owner(OwnerIdentity::Missing | OwnerIdentity::Mismatch) => {
                WORKER_TERMINATED_ERROR_CODE
            }
            _ => reason.error_code(),
        };
        return Some((code.to_string(), stale_pending_run_message(run, reason)));
    }
    let stale_reason = running_run_owner_stale_reason(run)?;
    #[cfg(unix)]
    let code = if matches!(
        stale_reason,
        OwnerIdentity::Missing | OwnerIdentity::Mismatch
    ) {
        WORKER_TERMINATED_ERROR_CODE
    } else {
        owner_identity_error_code(Some(stale_reason))
    };
    #[cfg(not(unix))]
    let code = owner_identity_error_code(Some(stale_reason));
    Some((
        code.to_string(),
        stale_job_run_message(run, Some(stale_reason)),
    ))
}

fn terminal_run_timing_is_incomplete(run: &JobRun) -> bool {
    run.state.is_terminal()
        && (run.finished_at.is_none() || (run.duration_ms.is_none() && run.started_at.is_some()))
}
