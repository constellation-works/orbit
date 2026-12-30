use orbit_common::OrbitError;
use orbit_engine::JobOutcome;
use orbit_store::contract::{JobRunFinalization, JobRunStepParams, TaskReservationReleaseReason};
use orbit_types::record::OrbitEvent;
use orbit_types::workflow::{
    HeldFailure, HeldStepCause, JobRun, JobRunState, JobRunTrigger, JobTargetType, PipelineState,
    PrOpenGraphqlQuotaHold, ReviewGateRefusal, RunStateUpdate, SOURCE_REPAIR_KEY, is_claimed_run,
};
use serde_json::{Value, json};

use super::entry::V2JobRunResult;
use crate::app::port::JobGc;
use crate::app::port::JobReview;
use crate::app::run::JobGcPort;
use crate::app::run::ResumePlan;
use crate::app::run::ReviewAdmissionHook;
use crate::app::run::diagnostic_step;
use crate::app::run::get_job_run_backend;
use crate::app::run::log_best_effort;
use crate::app::run::reconcile_resume_task_ownership;
use crate::app::run::record::{
    LiveRunSteps, RunStateCreation, finalize_job_run_transition, update_or_create_run_state,
};
use crate::app::run::record_held_deferral;
use crate::app::run::stamp_run_starter;
use crate::app::run::{PrOpenQuotaRecovery, record_pr_open_quota_hold};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::audit::run::AuditStepOutcome;

/// Path-specific durable records retained while finalizing a v2 run.
///
/// The foreground path predates per-step checkpointing, so its legacy summary
/// row and synthetic success step remain observable API. Detached workers
/// already persist their authoritative per-step checkpoints and must not add a
/// synthetic step 0 that can obscure them. Keeping that distinction explicit
/// lets both paths share the terminal-state, reservation, and event sequence.
#[derive(Debug, Clone, Copy)]
pub(crate) struct V2RunFinalizationOptions {
    write_legacy_summary_step: bool,
    record_synthetic_success_step: bool,
}

impl V2RunFinalizationOptions {
    pub(crate) const DIRECT: Self = Self {
        write_legacy_summary_step: true,
        record_synthetic_success_step: true,
    };

    pub(crate) const DETACHED_WORKER: Self = Self {
        write_legacy_summary_step: false,
        record_synthetic_success_step: false,
    };
}

/// Seed a persisted run before either the foreground or detached path
/// executes it. A resume re-keys checkpoints and reconciles the failed
/// lineage's task ownership before admission evaluates the first step.
pub(crate) fn seed_v2_pipeline_run(
    rt: &Host,
    run: &JobRun,
    input: &Value,
    resume: Option<&ResumePlan>,
    mut trigger: JobRunTrigger,
) -> Result<(), OrbitError> {
    let mut initial_state = match resume.and_then(|plan| plan.resume_state.as_ref()) {
        Some(source_state) => super::seeded_resume_state(source_state, run),
        None => PipelineState::new(run.run_id.clone(), run.job_id.clone(), input.clone()),
    };
    stamp_run_starter(&mut trigger, || rt.local_record_actor());
    initial_state.trigger = Some(trigger);
    update_or_create_run_state(
        rt.stored(),
        &run.run_id,
        &run.job_id,
        Some(input),
        RunStateCreation::CreateIfMissing,
        &mut |_, state| {
            let recorded = std::mem::replace(state, initial_state.clone());
            keep_recorded_controls(state, recorded);
            Ok(())
        },
    )?;
    if let Some(plan) = resume
        && input
            .get(orbit_types::workflow::SOURCE_REPAIR_KEY)
            .is_none()
    {
        reconcile_resume_task_ownership(rt.stored(), plan, &run.run_id)?;
    }
    Ok(())
}

/// Carry what this run already recorded into the state that seeds it.
///
/// [ORB-11283] A queued drain can carry an operator stop (or worker ceiling,
/// or window extension) written before its worker started. Those were written
/// for this run, so each wins over the value a resumed run copied from its
/// source; dropping one would silently resume admissions.
fn keep_recorded_controls(seeded: &mut PipelineState, recorded: PipelineState) {
    let controls = recorded.pull_drain;
    let drain = &mut seeded.pull_drain;
    drain.drain_worker_limit = controls
        .drain_worker_limit
        .or(drain.drain_worker_limit.take());
    drain.drain_admissions_stop = controls
        .drain_admissions_stop
        .or(drain.drain_admissions_stop.take());
    drain.drain_window_extension = controls
        .drain_window_extension
        .or(drain.drain_window_extension.take());
    drain.drain_cancel = controls.drain_cancel.or(drain.drain_cancel.take());
    // A graceful cancel records what happens to its tasks beside the request.
    seeded.task_cancellation_policy = recorded
        .task_cancellation_policy
        .or(seeded.task_cancellation_policy.take());
    if seeded.child_dispatches.is_empty() {
        seeded.child_dispatches = recorded.child_dispatches;
    }
    if recorded.trigger.is_some() {
        seeded.trigger = recorded.trigger;
    }
}

/// Persist the common terminal lifecycle for foreground and detached v2
/// execution without changing their established checkpoint conventions.
pub(crate) fn finalize_v2_pipeline_run(
    rt: &Run,
    run: &JobRun,
    input: &Value,
    started_at: chrono::DateTime<chrono::Utc>,
    finished_at: chrono::DateTime<chrono::Utc>,
    outcome: Result<&V2JobRunResult, &OrbitError>,
    options: V2RunFinalizationOptions,
) -> Result<(), OrbitError> {
    // Once the run is already terminal — reconciled `interrupted`, cancelled,
    // or a gracefully cancelled pull drain that ended itself — the late worker
    // must not overwrite pipeline state, append late steps, clean up a
    // preserved worktree, mutate coupled tasks, or emit another completion
    // event. Releasing this run's own reservations and review attempts is
    // idempotent and scoped strictly to `run.run_id`.
    if rt
        .stored()
        .stores()
        .jobs()
        .get_job_run_state(&run.run_id)?
        .is_some_and(JobRunState::is_terminal)
    {
        release_late_worker(rt, &run.run_id, finished_at);
        return Ok(());
    }
    let duration_ms = Some(
        finished_at
            .signed_duration_since(started_at)
            .num_milliseconds()
            .max(0) as u64,
    );
    // Whether the run ended before its final state was stored. A store fault is
    // logged and the run finalizes without its summary.
    let ended_before_persist = |operation, result: &V2JobRunResult, final_state| {
        persist_v2_run_state(rt.stored(), run, input, result, final_state, options).unwrap_or_else(
            |error| {
                log_best_effort(operation, &run.run_id, Err::<(), _>(error));
                false
            },
        )
    };
    let live_steps = LiveRunSteps(rt.stored().stores().jobs());
    // Listed by Incidents only once this worker's outcome is the run's.
    let mut deferral = None;
    // Commented on the delivery's tasks only once this worker's hold is the run's.
    let mut pr_open_quota = None;
    let mut pr_open_quota_recovery = PrOpenQuotaRecovery::Operator;
    let final_state = match outcome {
        Ok(result) if result.evidence_hold.is_some() => {
            // Final summaries are best-effort for every outcome: a store
            // fault must not turn an evidence hold into a worker failure.
            if ended_before_persist("persist held run state", result, JobRunState::Held) {
                release_late_worker(rt, &run.run_id, finished_at);
                return Ok(());
            }
            log_best_effort(
                "record held step",
                &run.run_id,
                diagnostic_step(
                    &live_steps,
                    run,
                    started_at,
                    finished_at,
                    (Some(ReviewGateRefusal::AwaitingEvidence.error_code()), None),
                    "Delivery awaits named external evidence; receipt queues a fresh review.",
                    JobRunState::Held,
                ),
            );
            JobRunState::Held
        }
        Ok(result) if result.forge_hold.is_some() => {
            // [ORB-14617] The forge, not the candidate, refused the push:
            // no failure step, no task block. The clock resumes the run.
            if ended_before_persist("persist held run state", result, JobRunState::Held) {
                release_late_worker(rt, &run.run_id, finished_at);
                return Ok(());
            }
            let fallback = "the forge refused the delivery push past its retry budget";
            log_best_effort(
                "record held step",
                &run.run_id,
                diagnostic_step(
                    &live_steps,
                    run,
                    started_at,
                    finished_at,
                    (
                        Some(orbit_types::workflow::FORGE_UNAVAILABLE_ERROR_CODE),
                        None,
                    ),
                    result.message.as_deref().unwrap_or(fallback),
                    JobRunState::Held,
                ),
            );
            JobRunState::Held
        }
        Ok(result) if result.child_cancelled => {
            // [ORB-15202] An operator cancelled the child this run waited
            // on. The parent did not fail; it ends with its child.
            if ended_before_persist(
                "persist cancelled run state",
                result,
                JobRunState::Cancelled,
            ) {
                release_late_worker(rt, &run.run_id, finished_at);
                return Ok(());
            }
            let fallback = "a child run this run waited on was cancelled";
            log_best_effort(
                "record cancelled step",
                &run.run_id,
                // Run-level errors are projected from recorded steps.
                // Retain the cancellation explanation as step output, not
                // an error; the activity audit still names the child too.
                record_synthetic_v2_terminal_step(
                    rt.stored(),
                    run,
                    started_at,
                    finished_at,
                    json!({"message": result.message.as_deref().unwrap_or(fallback)}),
                    JobRunState::Cancelled,
                ),
            );
            JobRunState::Cancelled
        }
        Ok(result) if result.success => {
            // Summary persistence follows completed execution. Its failure
            // must not replace success or escape before the terminal write.
            if ended_before_persist("persist successful run state", result, JobRunState::Success) {
                release_late_worker(rt, &run.run_id, finished_at);
                return Ok(());
            }
            if options.record_synthetic_success_step {
                log_best_effort(
                    "record success step",
                    &run.run_id,
                    record_synthetic_v2_terminal_step(
                        rt.stored(),
                        run,
                        started_at,
                        finished_at,
                        result.pipeline.clone(),
                        JobRunState::Success,
                    ),
                );
            } else {
                log_best_effort(
                    "persist worker step summary",
                    &run.run_id,
                    persist_detached_worker_steps(
                        rt.stored(),
                        run,
                        started_at,
                        finished_at,
                        result,
                    ),
                );
            }
            JobRunState::Success
        }
        Ok(result) => {
            let fallback = "job completed with success=false but emitted no failure detail";
            let message = result.message.as_deref().unwrap_or(fallback);
            let held = held_failure(
                &run.job_id,
                result.failure_code.as_ref().map(|code| code.as_str()),
                Some(message),
            );
            let final_state = held.map_or(JobRunState::Failed, |_| JobRunState::Held);
            let message = held.map_or_else(|| message.to_string(), |held| held.diagnostic(message));
            let operation = if held.is_some() {
                "persist held run state"
            } else {
                "persist failed run state"
            };
            if ended_before_persist(operation, result, final_state) {
                release_late_worker(rt, &run.run_id, finished_at);
                return Ok(());
            }
            log_best_effort(
                "record failure step",
                &run.run_id,
                diagnostic_step(
                    &live_steps,
                    run,
                    started_at,
                    finished_at,
                    (
                        held.map(HeldFailure::error_code).or_else(|| {
                            result
                                .failure_code
                                .as_ref()
                                .map(orbit_types::workflow::StepFailureCode::as_str)
                        }),
                        None,
                    ),
                    &message,
                    final_state,
                ),
            );
            deferral = Some((held, message));
            final_state
        }
        Err(error) => {
            // A retry needs its prior push time during execution only. Errors
            // bypass persist_v2_run_state, including errors that hold the run.
            if run.retry_source_run_id.is_some() {
                log_best_effort(
                    "clear inherited forge hold",
                    &run.run_id,
                    rt.stored().stores().jobs().update_run_state(
                        &run.run_id,
                        &mut |status, state| {
                            if !status.is_terminal() {
                                state.pull_drain.forge_hold = None;
                            }
                            Ok(())
                        },
                    ),
                );
            }
            // [ORB-15202] A red base or a refusal awaiting a recorded
            // decision kept its candidate: the run holds, it did not fail.
            // So do local provider capacity/limit/unavailability/refusal holds,
            // local upgrade-admission refusals (`upgrade_pending`),
            // and a claimed leaf its provider's usage limit stopped [ORB-15517].
            let typed_code = error.step_failure_code();
            let held = held_error(&run.job_id, error);
            let final_state = held.map_or(JobRunState::Failed, |_| JobRunState::Held);
            let message = held.map_or_else(
                || error.to_string(),
                |held| held.diagnostic(&error.to_string()),
            );
            let code = match held {
                Some(held) => Some(held.error_code()),
                None => matches!(error, OrbitError::ProtocolSkew(_))
                    .then_some("protocol_skew")
                    .or_else(|| typed_code.as_ref().map(|code| code.as_str())),
            };
            let held_cause = match error {
                OrbitError::DeliveryRefused {
                    cause:
                        Some(HeldStepCause::PrOpenGraphqlQuota {
                            reset_epoch_seconds,
                            delivery_task_ids,
                        }),
                    ..
                } if held.is_some() => {
                    pr_open_quota = Some((*reset_epoch_seconds, delivery_task_ids));
                    None
                }
                OrbitError::DeliveryRefused {
                    cause: Some(HeldStepCause::CompletionQuotaObservation),
                    ..
                } => None,
                OrbitError::DeliveryRefused { cause, .. } if held.is_some() => cause.clone(),
                _ => None,
            };
            if let Some((reset_epoch_seconds, delivery_task_ids)) = pr_open_quota
                && !is_claimed_run(input)
            {
                if input.get(SOURCE_REPAIR_KEY).is_some() {
                    pr_open_quota_recovery = PrOpenQuotaRecovery::SourceRepair;
                } else {
                    match persist_pr_open_graphql_quota_hold(
                        rt.stored(),
                        run,
                        input,
                        PrOpenGraphqlQuotaHold {
                            reset_epoch_seconds,
                            held_at: finished_at,
                            delivery_task_ids: delivery_task_ids.clone(),
                        },
                    ) {
                        Ok(true) => {
                            release_late_worker(rt, &run.run_id, finished_at);
                            return Ok(());
                        }
                        Ok(false) => pr_open_quota_recovery = PrOpenQuotaRecovery::Clock,
                        // The clock reads only the stored hold.
                        Err(error) => log_best_effort(
                            "persist pr_open quota hold",
                            &run.run_id,
                            Err::<(), _>(error),
                        ),
                    }
                }
            }
            log_best_effort(
                "record failure step",
                &run.run_id,
                diagnostic_step(
                    &live_steps,
                    run,
                    started_at,
                    finished_at,
                    (code, held_cause),
                    &message,
                    final_state,
                ),
            );
            deferral = Some((held, message));
            final_state
        }
    };
    let transition = finalize_job_run_transition(
        rt,
        &run.run_id,
        final_state,
        finished_at,
        duration_ms,
        TaskReservationReleaseReason::RunTerminal,
        None,
    )?;
    // What follows belongs to whoever made the transition. Another writer may
    // have finished the run after the summary above, perhaps with the same
    // state, or deleted it: a late worker must not reclaim the worktree a
    // cancel preserves, nor report a completion of its own. A differing outcome
    // is recorded as a conflict.
    if transition != JobRunFinalization::Finalized {
        return Ok(());
    }
    if let Some((held, message)) = deferral {
        record_held_deferral(rt.stored(), run, held, &message);
    }
    if let Some((reset_epoch_seconds, delivery_task_ids)) = pr_open_quota {
        record_pr_open_quota_hold(
            rt,
            &run.run_id,
            delivery_task_ids,
            reset_epoch_seconds,
            pr_open_quota_recovery,
        );
    }
    if final_state == JobRunState::Success {
        record_delivered_worktree_cleanup(rt, &run.run_id);
    }
    crate::runtime::record_event(
        rt.base(),
        OrbitEvent::JobRunCompleted {
            job_id: run.job_id.clone(),
            run_id: run.run_id.clone(),
            state: final_state.to_string(),
        },
    )
}

/// Release what a worker still holds for a run that ended without it.
fn release_late_worker(rt: &Run, run_id: &str, finished_at: chrono::DateTime<chrono::Utc>) {
    rt.stored()
        .best_effort_release_task_reservations_for_owner_run_id(
            run_id,
            TaskReservationReleaseReason::RunTerminal,
        );
    ReviewAdmissionHook::release_run_review_attempts(&JobReview(rt.stored()), run_id, finished_at);
}

/// Reap a delivered run only after its terminal state is durable. Cleanup
/// is best-effort: a retained report makes a failed Git safety check
/// visible to `run show`, while the hourly GC routine remains the backstop
/// for an infrastructure error here.
pub(in crate::app::run) fn record_delivered_worktree_cleanup(rt: &Run, run_id: &str) {
    let cleanup = match JobGc(rt).cleanup_delivered_worktree(run_id) {
        Ok(Some(result)) => serde_json::to_value(result).unwrap_or_else(|error| {
            json!({
                "dry_run": false,
                "bytes_reclaimed": 0,
                "reports": [],
                "error": format!("failed to serialize delivery cleanup report: {error}"),
            })
        }),
        Ok(None) => return,
        Err(error) => json!({
            "dry_run": false,
            "bytes_reclaimed": 0,
            "reports": [],
            "error": error.to_string(),
        }),
    };

    let update = rt
        .stored()
        .stores()
        .jobs()
        .update_run_state(run_id, &mut |_, state| {
            if let Some(object) = state.pipeline.as_object_mut() {
                object.insert("worktree_cleanup".to_string(), cleanup.clone());
            }
            Ok(())
        });
    match update {
        Ok(RunStateUpdate::Updated) => {}
        Ok(RunStateUpdate::NoState | RunStateUpdate::NotFound) => tracing::warn!(
            run_id,
            "delivery cleanup completed but the run has no pipeline state to report it in",
        ),
        Err(error) => tracing::warn!(
            run_id,
            %error,
            "delivery cleanup completed but its report could not be persisted",
        ),
    }
}

/// Store the run's final pipeline. `true` when the run had already ended, so
/// nothing of this outcome was stored.
fn persist_v2_run_state(
    rt: &Stored,
    run: &JobRun,
    input: &Value,
    result: &V2JobRunResult,
    final_state: JobRunState,
    options: V2RunFinalizationOptions,
) -> Result<bool, OrbitError> {
    let mut already_ended = false;
    update_or_create_run_state(
        rt,
        &run.run_id,
        &run.job_id,
        Some(input),
        RunStateCreation::CreateIfMissing,
        &mut |run_state, state| {
            // A cancel or reconciliation that finished the run first keeps
            // the state it recorded; the late result does not replace it.
            already_ended = run_state.is_terminal();
            if already_ended {
                return Ok(());
            }
            state.sync_pipeline(result.pipeline.clone());
            // A resumed run starts from its source's hold; its own outcome
            // replaces it, so only a run that is held carries one.
            state.pull_drain.forge_hold = result.forge_hold.clone();
            state.pull_drain.pr_open_graphql_quota_hold = None;
            // [ORB-10002] Per-step checkpoints already maintain step records
            // for this run; only fall back to the legacy single-summary step
            // record when no checkpoint was ever written, so a later `resume`
            // never sees a whole-run summary clobbering step 0's real
            // checkpoint.
            if options.write_legacy_summary_step && state.step_states.is_empty() {
                state.record_step(0, final_state, Some(result.pipeline.clone()), None);
            }
            Ok(())
        },
    )?;
    Ok(already_ended)
}

/// Store the typed `pr_open` GraphQL quota hold on the run's pipeline state.
/// `true` when the run had already ended, so nothing was stored.
fn persist_pr_open_graphql_quota_hold(
    rt: &Stored,
    run: &JobRun,
    input: &Value,
    hold: PrOpenGraphqlQuotaHold,
) -> Result<bool, OrbitError> {
    let mut already_ended = false;
    update_or_create_run_state(
        rt,
        &run.run_id,
        &run.job_id,
        Some(input),
        RunStateCreation::CreateIfMissing,
        &mut |run_state, state| {
            already_ended = run_state.is_terminal();
            if already_ended {
                return Ok(());
            }
            state.pull_drain.pr_open_graphql_quota_hold = Some(hold.clone());
            Ok(())
        },
    )?;
    Ok(already_ended)
}

/// Record a terminal summary without promoting its output to a run error.
fn record_synthetic_v2_terminal_step(
    rt: &Stored,
    run: &JobRun,
    started_at: chrono::DateTime<chrono::Utc>,
    finished_at: chrono::DateTime<chrono::Utc>,
    output: Value,
    state: JobRunState,
) -> Result<(), OrbitError> {
    let duration_ms = Some(
        finished_at
            .signed_duration_since(started_at)
            .num_milliseconds()
            .max(0) as u64,
    );
    // Cancellation diagnostics used to append after any stored steps;
    // keep that history while successful summaries retain step 0.
    let step_index = if state == JobRunState::Cancelled {
        get_job_run_backend(rt, &run.run_id)?
            .and_then(|current| current.steps.iter().map(|step| step.step_index).max())
            .map_or(0, |index| index.saturating_add(1) as usize)
    } else {
        0
    };
    rt.stores().jobs().complete_live_job_run_step(
        &run.run_id,
        &JobRunStepParams {
            lock_wait_ms: None,
            step_index,
            target_type: JobTargetType::Job,
            target_id: run.job_id.clone(),
            started_at,
            finished_at,
            duration_ms,
            exit_code: (state == JobRunState::Success).then_some(0),
            agent_response_json: Some(output),
            state,
            error_code: None,
            error_message: None,
        },
        None,
    )?;
    Ok(())
}

/// Persist a step summary on the run record for the detached worker path
/// [ORB-12255]. Replay already writes a synthetic step 0; workers used to
/// leave `JobRun::steps` empty and only reconstruct from audit at `run
/// show`. MCP readers never reconstructed, so they saw `steps: []`.
///
/// Audit-derived rows are preferred so the stored summary matches the
/// reconstructed view. The synthetic job-level step is the fallback when
/// the trail is empty, matching replay.
fn persist_detached_worker_steps(
    rt: &Stored,
    run: &JobRun,
    started_at: chrono::DateTime<chrono::Utc>,
    finished_at: chrono::DateTime<chrono::Utc>,
    result: &V2JobRunResult,
) -> Result<(), OrbitError> {
    let current = get_job_run_backend(rt, &run.run_id)?;
    if current.is_some_and(|stored| !stored.steps.is_empty()) {
        return Ok(());
    }

    let audit_steps = rt.collect_run_audit_steps(&run.run_id).unwrap_or_default();
    if audit_steps.is_empty() {
        return record_synthetic_v2_terminal_step(
            rt,
            run,
            started_at,
            finished_at,
            result.pipeline.clone(),
            JobRunState::Success,
        );
    }

    for step in audit_steps {
        let step_started = step.started_at.unwrap_or(started_at);
        let step_finished = step.finished_at.unwrap_or(finished_at);
        let duration_ms = Some(
            step_finished
                .signed_duration_since(step_started)
                .num_milliseconds()
                .max(0) as u64,
        );
        let state = AuditStepOutcome::job_run_state(step.outcome.as_ref());
        rt.stores().jobs().complete_live_job_run_step(
            &run.run_id,
            &JobRunStepParams {
                lock_wait_ms: step.lock_wait_ms,
                step_index: step.step_index as usize,
                target_type: JobTargetType::Activity,
                target_id: step.step_id,
                started_at: step_started,
                finished_at: step_finished,
                duration_ms,
                exit_code: None,
                agent_response_json: None,
                state,
                error_code: step.error_code,
                error_message: step
                    .error_message
                    .map(|m| orbit_common::security::redaction::redact_all(&m)),
            },
            None,
        )?;
    }
    Ok(())
}

/// The hold an unsuccessful run of `job_id` ends on instead of failing, if
/// its typed `error_code` or failure `message` names one. Owner-local runs hold on upgrade
/// refusals and provider capacity, usage limits, unavailability and refusals; claimed leaves
/// hold on usage limits.
fn held_failure(
    job_id: &str,
    error_code: Option<&str>,
    message: Option<&str>,
) -> Option<HeldFailure> {
    if orbit_types::workflow::is_claimed_delivery_leaf_job(job_id) {
        HeldFailure::of_claimed_leaf(error_code, message)
    } else {
        HeldFailure::of_local(error_code, message)
    }
}

/// The refusal identity retained across the engine/core error boundary.
fn delivery_refusal_code(error: &OrbitError) -> Option<&'static str> {
    match error {
        OrbitError::DeliveryRefused { refusal, .. } => Some(refusal.error_code()),
        _ => None,
    }
}

fn held_error(job_id: &str, error: &OrbitError) -> Option<HeldFailure> {
    // Only the sandbox's refusal or bounded fetch timeout establishes these
    // host conditions. A message or failure code supplied by the provider
    // cannot establish them.
    if matches!(error, OrbitError::GitObjectLinkEscape(_)) {
        return Some(HeldFailure::GitObjectLinkEscape);
    }
    if matches!(error, OrbitError::SourceInspectionFetchTimeout(_)) {
        return Some(HeldFailure::SourceInspectionFetchTimeout);
    }
    let typed_code = error.step_failure_code();
    held_failure(
        job_id,
        delivery_refusal_code(error).or_else(|| typed_code.as_ref().map(|code| code.as_str())),
        Some(&error.to_string()),
    )
}

/// The audit label of a finished v2 job, using the same typed failure code
/// finalization holds on. A code-only hold whose message lacks the matching
/// text is `held`, not `failed` or `error`.
pub(crate) fn audit_terminal_outcome(
    job_id: &str,
    outcome: &Result<JobOutcome, OrbitError>,
) -> (&'static str, Option<String>) {
    match outcome {
        Ok(o) if o.parked.is_some() => ("parked", o.message.clone()),
        Ok(o) if o.evidence_hold.is_some() => ("held", None),
        Ok(o) if o.forge_hold.is_some() => ("held", o.message.clone()),
        Ok(o) if o.child_cancelled => ("cancelled", None),
        Ok(o) if o.success => ("success", None),
        Ok(o)
            if held_failure(
                job_id,
                o.failure_code.as_ref().map(|code| code.as_str()),
                o.message.as_deref(),
            )
            .is_some() =>
        {
            ("held", o.message.clone())
        }
        Ok(o) => ("failed", o.message.clone()),
        Err(err) if held_error(job_id, err).is_some() => ("held", Some(err.to_string())),
        Err(err) => ("error", Some(err.to_string())),
    }
}

/// [ORB-10002] Re-key a source run's checkpoint state onto the resumed run.
///
/// Only the pipeline document's run id changes. Ownership fields inside step
/// outputs and the copied input (`job_run_id`, `batch_id`) stay the batch that
/// created the worktree: delivery and validation keep naming that owner, and
/// lineage reconcile restamps the task onto it. Rewriting those fields onto
/// the new run would make validation name a run that does not own the task.
/// A binding outside the lineage never reaches this copy; planning refuses it.
/// Forge-hold expiry is run-local and starts unacknowledged.
/// Interrupted-review preservation is run-local too: the source keeps its
/// record and repair ref, but neither suppresses preservation in the new run.
pub(in crate::app::run) fn seeded_resume_state(
    source_state: &PipelineState,
    run: &JobRun,
) -> PipelineState {
    let mut seeded = source_state.clone();
    seeded.run_id = run.run_id.clone();
    // [ORB-20158] The resumed run keeps the frozen definitions, admission
    // time, deadline, bindings and receipts; only the park belonged to the
    // source run's continuation.
    if let Some(checkpoint) = seeded.auto_task.as_mut() {
        checkpoint.parked = None;
    }
    seeded.job_id = run.job_id.clone();
    seeded.pull_drain.forge_hold_expired_at = None;
    seeded.pull_drain.pr_open_graphql_quota_hold = None;
    // The resumed run's own outcome decides whether it echoes a child.
    seeded.root_cause = None;
    // A steering watermark names what this run's own prompts carried; the
    // resumed run's agents have seen nothing yet.
    seeded.steering_watermarks.clear();
    // Steering rounds are the source run's budget, not the resumed run's.
    seeded.steering_rounds.clear();
    if let Some(pipeline) = seeded.pipeline.as_object_mut() {
        pipeline.remove(orbit_engine::review_gate::INTERRUPTED_REVIEW_KEY);
    }
    seeded.updated_at = chrono::Utc::now();
    seeded
}
