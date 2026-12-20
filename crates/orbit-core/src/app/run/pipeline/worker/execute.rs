//! The child process's own work: execute the run it was handed.

use super::*;
use crate::app::port::JobAutomation;
use crate::app::port::JobExperiment;
use crate::app::port::JobPullSettlement;
use crate::app::run::WorkerLifetime;
use crate::app::run::authorize_claimed_leaf;
use crate::app::run::cancel_job_run;
use crate::app::run::claimed_leaf_admission;
use crate::app::run::finalize_v2_pipeline_run;
use crate::app::run::get_job_run_backend;
use crate::app::run::load_v2_job_asset_by_name;
use crate::app::run::pipeline::admission::record_deduplicated_start;
use crate::app::run::read_run_state;
use crate::app::run::reconcile_stale_job_runs;
use crate::app::run::resolve_run_definition;
use crate::app::run::run_job_v2_from_yaml_with_run_id_and_resume;
use crate::app::run::show_job_run;
use crate::app::run::{JobAutomationPort, JobExperimentPort, JobPullSettlementPort};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::unit::crew_pool;

pub fn execute_pipeline_run_worker(rt: &Run, run_id: &str) -> Result<(), OrbitError> {
    // [ORB-18166] Before anything can be killed mid-run, so a terminating
    // signal's sender reaches the supervisor's exit record.
    super::exit::capture_terminating_signal_senders(&rt.base().paths().logs_dir, run_id);
    let lifetime = WorkerLifetime::enter(run_id);
    let outcome = execute_pipeline_worker_body(rt, run_id);
    lifetime.record_return(outcome.as_ref().err());
    outcome
}

fn execute_pipeline_worker_body(rt: &Run, run_id: &str) -> Result<(), OrbitError> {
    // A detached worker can outlive its submitting fixture or removed
    // checkout even while blocked inside a step, not only while polling.
    let _cwd_guard = super::cwd::WorkerCwdGuard::start(run_id)?;
    super::start::preflight_pipeline_worker_store(rt.base())?;
    upgrade_handover::bind_worker_run(run_id);
    if upgrade_handover::adopts_run(rt.base().env(), run_id) {
        return super::start::adopt_pipeline_run(rt, run_id);
    }
    // [ORB-20158] A parked auto-task run the owner clock woke: adopt it
    // under the store's compare-and-set, then continue the same logical
    // run from its checkpoint.
    if let Some(parked_at) = due_parked_run(rt.stored(), run_id)? {
        return resume_parked_pipeline_run(rt, run_id, parked_at);
    }
    // [ORB-12616] A claimed leaf is executable, but only by the worker the
    // owner's claim is bound to. The check is the trusted process worker
    // binding against the durable admission — never a run input, an
    // environment value or a caller-supplied label — so a generic worker
    // that happens to pick up the run is refused exactly as before, and a
    // worker bound to a different claim is refused too.
    if let Some(admission) = claimed_leaf_admission(rt.stored(), run_id)? {
        authorize_claimed_leaf(rt, run_id, admission)?;
    } else if orbit_types::workflow::is_claimed_delivery_leaf_job(&show_job_run(rt, run_id)?.job_id)
    {
        // A claimed definition submitted by hand has no claim to execute
        // for. Refuse here rather than after `worktree_setup` and an
        // implementation step that can never reach a handoff.
        return Err(OrbitError::JobValidation(
            "claimed leaf definitions are selected by the owner's admission, not submitted \
             directly; this run has no claim and cannot hand off"
                .into(),
        ));
    }

    // [ORB-10070] Claim the queued run for this worker process so orphan
    // reconciliation can tell a pending run whose worker is alive and
    // polling for its admission slot apart from one whose worker died
    // (crash, SIGKILL, host reboot). Best-effort: the run may already be
    // running/terminal, and a claim failure must never block execution.
    if let Err(error) = rt
        .stored()
        .stores()
        .jobs()
        .claim_pending_job_run_owner(run_id, std::process::id())
    {
        tracing::warn!(
            target: "orbit.core.job_run",
            run_id,
            error = %error,
            "pipeline worker could not claim its pending run; orphan \
             detection falls back to the unclaimed-run grace window",
        );
    }
    loop {
        let run = show_job_run(rt, run_id)?;
        match run.state {
            JobRunState::Pending => {}
            JobRunState::Running
            | JobRunState::Success
            | JobRunState::Failed
            | JobRunState::Timeout
            | JobRunState::Cancelled
            | JobRunState::Interrupted
            | JobRunState::Held => return Ok(()),
            other => {
                return Err(OrbitError::Execution(format!(
                    "pipeline worker cannot execute run '{}' from state '{}'",
                    run_id, other
                )));
            }
        }

        let (yaml_path, spec) = resolve_run_definition(rt.host(), &run)?;
        if spec.state != JobScheduleState::Enabled {
            log_best_effort(
                "cancel disabled job run",
                &run.run_id,
                cancel_job_run(rt, &run.run_id),
            );
            return Err(OrbitError::InvalidInput(format!(
                "job '{}' is disabled",
                run.job_id
            )));
        }

        if let Err(error) = super::start::verify_routine_dispatch_workspace(rt.base(), &run) {
            super::start::record_routine_dispatch_workspace_mismatch(rt.stored(), &run, &error);
            log_best_effort(
                "cancel run after workspace mismatch",
                &run.run_id,
                cancel_job_run(rt, &run.run_id),
            );
            return Err(error);
        }

        reconcile_stale_job_runs(rt, Some(&run.job_id))?;
        let active_runs = rt
            .stored()
            .stores()
            .jobs()
            .list_pending_or_running_job_runs(&run.job_id)?;
        if !pipeline_run_is_runnable(&active_runs, &run.run_id, spec.max_active_runs) {
            thread::sleep(Duration::from_secs(PIPELINE_WAIT_MIN_POLL_SECONDS));
            continue;
        }

        return execute_pipeline_run_now(rt, &run, &yaml_path);
    }
}

fn execute_pipeline_run_now(rt: &Run, run: &JobRun, yaml_path: &Path) -> Result<(), OrbitError> {
    let started_at = Utc::now();
    // [ORB-10965] The state read in `execute_pipeline_run_worker` and this
    // Start are separate transactions, so a second worker handed the same
    // queued run can arrive here having also seen `pending`. The store
    // arbitrates atomically; whoever does not win execution authority
    // yields here, before any agent work.
    let outcome = match rt.stored().stores().jobs().mark_job_run_running(
        &run.run_id,
        started_at,
        std::process::id(),
    ) {
        Ok(outcome) => outcome,
        Err(OrbitError::JobRunStartConflict(diagnostic)) => {
            return record_deduplicated_start(rt.base(), run, &diagnostic);
        }
        Err(error) => return Err(error),
    };
    match outcome {
        JobRunStartOutcome::Started => {}
        JobRunStartOutcome::AlreadyStarted => {
            return record_deduplicated_start(
                rt.base(),
                run,
                "this worker process had already started the run",
            );
        }
        JobRunStartOutcome::NotFound => return Ok(()),
    }
    execute_started_pipeline_run(rt, run, yaml_path, started_at, true)
}

pub(super) fn execute_started_pipeline_run(
    rt: &Run,
    run: &JobRun,
    yaml_path: &Path,
    started_at: chrono::DateTime<Utc>,
    announce_start: bool,
) -> Result<(), OrbitError> {
    let mut input = run
        .input
        .clone()
        .unwrap_or_else(|| Value::Object(Default::default()));
    // Resource telemetry. Linux samples the worker scope and skips a worker
    // with none; macOS samples the process tree and skips a sample it
    // cannot read. Either way the sampler never touches the run's
    // outcome. Stopped before the run is finalized, so its last minute
    // is recorded first.
    let sampler = super::usage::sampler::start_resource_sampler(rt.stored(), run, !announce_start);
    // Once Start succeeds, every later error belongs to this run. Keep the
    // whole setup path inside the outcome finalized below so crew
    // validation, event persistence, and resume-state reads cannot escape
    // with a durable `running` projection.
    let outcome = (|| {
        #[cfg(target_os = "macos")]
        let _watchdog = super::usage::watchdog::start_worker_watchdog(
            rt,
            run,
            super::usage::tree::session_tree_reader(std::process::id()),
        )?;
        if orbit_types::workflow::is_claimed_delivery_leaf_job(&run.job_id) {
            if let Some(selection) =
                read_run_state(rt.stored(), &run.run_id)?.and_then(|state| state.crew_selection)
            {
                input["crew"] = selection["crew"].clone();
                input["crew_selection"] = selection;
            } else {
                JobExperiment(rt).install_job_claimed_experiment_crew(&mut input)?;
                if let Some(selection) = input.get("crew_selection") {
                    rt.stored().stores().jobs().update_run_state(
                        &run.run_id,
                        &mut |_, state| {
                            state.crew_selection = Some(selection.clone());
                            Ok(())
                        },
                    )?;
                }
            }
        }
        let bundle = JobAutomation(rt).run_bundle_crews(run, &input);
        crew_pool::record_run_crew_for_job(rt, &run.run_id, &input, yaml_path, bundle)?;

        if announce_start {
            crate::runtime::record_event(
                rt.base(),
                OrbitEvent::JobRunStarted {
                    job_id: run.job_id.clone(),
                    run_id: run.run_id.clone(),
                    attempt: run.attempt,
                },
            )?;
        }

        // [ORB-10470] The run's own persisted checkpoints are the resume
        // cursor. A run seeded by `submit_resume_run` starts at the
        // source's first non-successful step; a run whose previous worker
        // died after checkpointing continues from where that worker
        // stopped. Reusing a checkpoint is therefore idempotent — the
        // successful steps are skipped, never re-dispatched.
        // [ORB-20158] An auto-task run's checkpoint carries its frozen
        // bindings and branch results even before any step succeeded.
        let resume = read_run_state(rt.stored(), &run.run_id)?.filter(|state| {
            state.auto_task.is_some()
                || state
                    .step_states
                    .values()
                    .any(|step_state| *step_state == JobRunState::Success)
        });
        run_job_v2_from_yaml_with_run_id_and_resume(
            rt,
            yaml_path,
            input.clone(),
            Some(run.run_id.clone()),
            run.retry_source_run_id.clone(),
            resume.as_ref(),
        )
    })();
    drop(sampler);
    // A parked run stays live with its park recorded; nothing finishes.
    if let Ok(result) = &outcome
        && result.parked.is_some()
    {
        return Ok(());
    }
    let finished_at = Utc::now();
    super::audit::record_worker_resource_limit(
        rt.stored(),
        run,
        started_at,
        finished_at,
        outcome.as_ref(),
    );
    finalize_v2_pipeline_run(
        rt,
        run,
        &input,
        started_at,
        finished_at,
        outcome.as_ref(),
        V2RunFinalizationOptions::DETACHED_WORKER,
    )?;
    // A claimed leaf's settlement that did not reach its owner is retried
    // here, after the run is final, rather than in terminalization.
    JobPullSettlement(rt).retry_leaf_settlement(&run.run_id);
    outcome.map(|_| ())
}

/// When `run_id` is a running run parked on an auto-task step and due,
/// the park this worker must adopt.
fn due_parked_run(rt: &Stored, run_id: &str) -> Result<Option<chrono::DateTime<Utc>>, OrbitError> {
    let Some(run) = get_job_run_backend(rt, run_id)? else {
        return Ok(None);
    };
    if run.state != JobRunState::Running {
        return Ok(None);
    }
    Ok(read_run_state(rt, run_id)?
        .and_then(|state| state.parked_wait().cloned())
        .filter(|park| park.wake_at <= Utc::now())
        .map(|park| park.parked_at))
}

/// Adopt a due parked run and continue it. Losing the compare-and-set to
/// another worker is not an error. The job's current catalog state still
/// governs: a job disabled or removed while its run was parked cancels the
/// run, as a disabled job's queued run is.
fn resume_parked_pipeline_run(
    rt: &Run,
    run_id: &str,
    parked_at: chrono::DateTime<Utc>,
) -> Result<(), OrbitError> {
    if !rt
        .stored()
        .stores()
        .jobs()
        .adopt_parked_job_run(run_id, parked_at, std::process::id())?
    {
        tracing::info!(
            target: "orbit.core.job_run",
            run_id,
            "another worker adopted the parked run first",
        );
        return Ok(());
    }
    let run = show_job_run(rt, run_id)?;
    let enabled = load_v2_job_asset_by_name(rt.host(), &run.job_id)
        .is_ok_and(|(_, spec)| spec.state == JobScheduleState::Enabled);
    if !enabled {
        log_best_effort(
            "cancel parked run of a disabled job",
            &run.run_id,
            cancel_job_run(rt, &run.run_id),
        );
        return Err(OrbitError::InvalidInput(format!(
            "job '{}' is disabled or missing; its parked run was cancelled",
            run.job_id
        )));
    }
    let (yaml_path, _) = resolve_run_definition(rt.host(), &run)?;
    let started_at = run.started_at.unwrap_or(run.scheduled_at);
    execute_started_pipeline_run(rt, &run, &yaml_path, started_at, false)
}
