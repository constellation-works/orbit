use orbit_types::workflow::{PipelineState, SOURCE_REPAIR_KEY};

use super::checkpoint::{
    checkpoint_completed_step, checkpoint_skipped_step, compound_outputs_since,
    exposed_output_sets, forget_step_outputs_from, step_is_compound,
};
use super::quota::{completion_quota_refusal, lineage_forge_hold};
use super::seed::{
    seed_diagnostics_from_resume, seed_pipeline_from_resume, step_completed_in_resume,
    verify_resumed_output_sets,
};
use crate::activity_job::job_executor::*;
use crate::activity_job::job_executor::{recovery, validate};
use crate::activity_job::{V2ActivityCatalog, resolve_job_target_refs};
use crate::executor::automation::vcs;

pub(in crate::activity_job::job_executor) fn panic_payload_message(
    payload: &(dyn std::any::Any + Send),
) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

pub fn resolve_job_catalog_refs_for_execution(
    job: &mut JobV2,
    catalog: &V2ActivityCatalog,
) -> Result<(), DispatchError> {
    resolve_job_target_refs(job, catalog)
        .map_err(|err| DispatchError::JobValidation(err.to_string()))
}

/// [`resolve_job_catalog_refs_for_execution`] for a caller that loaded the
/// workspace's script catalog, so `target: script:<name>` steps resolve
/// (and are granted and run by the host at dispatch) instead of failing to
/// load.
pub fn resolve_job_catalog_refs_with_scripts_for_execution(
    job: &mut JobV2,
    catalog: &V2ActivityCatalog,
    scripts: &crate::activity_job::V2ScriptCatalog,
) -> Result<(), DispatchError> {
    crate::activity_job::resolve_job_target_refs_with_scripts(job, catalog, scripts)
        .map_err(|err| DispatchError::JobValidation(err.to_string()))
}

/// [ORB-10002] Execute a v2 Job, optionally resuming from a persisted
/// checkpoint state.
///
/// When `resume` is `Some`, top-level steps whose global index is recorded
/// as `success` in `resume.step_states` are skipped (a `step.skipped` audit
/// event is emitted) and their recorded outputs are pre-seeded into the
/// pipeline map so later steps see them through `{{ steps.<id>.output.* }}`
/// templates. Checkpoint granularity is the top-level step: `parallel:` /
/// `fan_out:` / `loop:` blocks re-run as a whole if they did not complete,
/// and a completed one restores every pipeline entry it exposed (nested
/// step outputs and fan-in aliases), not only its own output.
/// In-memory agent sessions are not restorable across processes, so resumed
/// steps that share a session start it fresh.
pub fn execute_job_with_resume(
    job: &JobV2,
    input: Value,
    run_id: &str,
    audit: Arc<V2AuditWriter>,
    host: &dyn RuntimeHost,
    resume: Option<&PipelineState>,
) -> Result<JobOutcome, DispatchError> {
    validate_job(job)?;
    // [ORB-10385] Catalog/runtime skew is caught here, before the first step
    // runs — so a job whose (possibly terminal) activity names an action this
    // binary cannot dispatch never reaches `worktree_setup`'s task admission.
    validate_job_deterministic_actions(job, host)?;
    let recovery_validation_continuations = validate::recovery_validation_continuations(
        job,
        resume,
        host.worker_claim().as_ref(),
        run_id,
    );

    let base_input = merge_job_input(job.default_input.as_ref(), &input);
    let recovery_activity = match (&job.recovery_activity, &job.resolved_recovery_activity) {
        (Some(name), Some(activity)) => Some(ResolvedRecoveryActivity {
            name: name.clone(),
            spec: activity.spec.clone(),
        }),
        _ => None,
    };
    let failure_activity = match (&job.failure_activity, &job.resolved_failure_activity) {
        (Some(name), Some(activity)) => Some(ResolvedRecoveryActivity {
            name: name.clone(),
            spec: activity.spec.clone(),
        }),
        _ => None,
    };
    let final_recovery_activity = match (
        &job.final_recovery_activity,
        &job.resolved_final_recovery_activity,
    ) {
        (Some(name), Some(activity)) => Some(ResolvedRecoveryActivity {
            name: name.clone(),
            spec: activity.spec.clone(),
        }),
        _ => None,
    };

    let (pipeline, output_sets) = seed_pipeline_from_resume(job, resume);
    verify_resumed_output_sets(host, run_id, &output_sets)?;
    let preparation_refresh = if let Some(resume) = resume {
        vcs::reconcile_resumed_failure_handoff(host, job, run_id, resume, &pipeline)?
    } else {
        None
    };

    let mut ctx = ExecCtx {
        run_id: run_id.to_string(),
        audit: audit.clone(),
        host,
        input: base_input.clone(),
        pipeline: Arc::new(Mutex::new(pipeline_steps_from_raw(pipeline, output_sets))),
        implementer: Default::default(),
        resumed_diagnostics: Arc::new(Mutex::new(seed_diagnostics_from_resume(job, resume))),
        recovery_activity,
        failure_activity,
        final_recovery_activity,
        check_repair_activity: recovery::check_repair_activity(job),
        recovery_validation_continuations,
        item: None,
        iteration: None,
        restored_branches: (!job.auto_task_steps().is_empty()).then(|| {
            Arc::new(
                resume
                    .and_then(|state| state.auto_task.as_ref())
                    .map(|checkpoint| checkpoint.branches.clone())
                    .unwrap_or_default(),
            )
        }),
    };

    // [ORB-13907] Final recovery runs at most once per run: a run resumed
    // from state that recorded it never dispatches it again, and replays a
    // recorded decision other than `resume`.
    let mut final_recovery = FinalRecoveryBudget::from_resume(resume);
    let replay_from = resume.and_then(|state| final_recovery_replay_from(job, state));
    let mut rerunning = false;
    let mut resume_context = resume
        .and_then(|state| state.final_recovery.as_ref())
        .and_then(|checkpoint| checkpoint.resume_context.clone());
    // Mid-run steering: the round the promotion gate sent the run back for,
    // as its top-level step index and the context that step receives.
    let mut steering_round: Option<(usize, Value)> = None;
    let mut overall_ok = true;
    let mut overall_message = None;
    let mut overall_failure_code: Option<orbit_types::workflow::StepFailureCode> = None;
    let mut evidence_hold = None;
    let mut forge_hold = None;
    let mut child_cancelled = false;
    let mut parked = None;
    let mut index = 0;
    while let Some(step) = job.steps.get(index) {
        ctx.ensure_run_not_terminal()?;
        let step_index = index as u32;
        if replay_from == Some(index) {
            // Retained host history is provenance, never permission to skip a
            // replay after an interruption. Drop it from template context.
            forget_step_outputs_from(&ctx, job, index);
            rerunning = true;
        }
        let refreshes_preparation = preparation_refresh
            .as_ref()
            .is_some_and(|refresh| refresh.step_index == step_index);
        if !rerunning && step_completed_in_resume(resume, step_index) && !refreshes_preparation {
            emit_job_event_lossy(
                &ctx.audit,
                ctx.task_id(),
                V2AuditEventKind::StepSkipped {
                    step_id: step.id.clone(),
                    reason: format!(
                        "resume: step already completed in checkpointed run (index {step_index})"
                    ),
                },
            );
            index += 1;
            continue;
        }
        match run_steering_gate(job, &ctx, step) {
            SteeringGateOutcome::Proceed => {}
            SteeringGateOutcome::Round {
                index: target,
                context,
            } => {
                forget_step_outputs_from(&ctx, job, target);
                steering_round = Some((target, context));
                rerunning = true;
                index = target;
                continue;
            }
            SteeringGateOutcome::Stop(message) => {
                overall_ok = false;
                overall_message = Some(message);
                break;
            }
        }
        // A steering round reruns its step even when its `when:` is false:
        // a carried candidate still gets the agent step that delivers.
        let round = steering_round.take_if(|(round_index, _)| *round_index == index);
        let forced_step;
        let step = match round {
            Some(_) => {
                forced_step = JobV2Step {
                    when: None,
                    ..step.clone()
                };
                &forced_step
            }
            None => step,
        };
        // Compound steps write nested entries into the shared pipeline; the
        // pre-step map is what tells them apart from earlier steps' entries.
        let pipeline_before = step_is_compound(step).then(|| ctx.pipeline_snapshot());
        // Only the resumed phase receives the context. Nested targets inherit
        // it, even when their default_input replaces the job's input.
        if let Some(input) = ctx.input.as_object_mut() {
            input.remove(STEERING_ROUND_KEY);
            if let Some((_, context)) = round.as_ref() {
                input.insert(STEERING_ROUND_KEY.to_string(), context.clone());
            }
            input.remove("final_recovery_resume");
            if let Some(context) = resume_context
                .as_ref()
                .filter(|context| context.step_id == step.id)
            {
                input.insert(
                    "final_recovery_resume".to_string(),
                    serde_json::to_value(context)
                        .map_err(|error| DispatchError::JobExecution(error.to_string()))?,
                );
            }
        }
        // A step its `when:` skipped checkpoints with a skip marker, so a
        // resumed run leaves its output absent as this run does.
        let mut skipped = false;
        let ran = match step_skipped_by_when(step, &ctx) {
            Ok(true) => {
                skipped = true;
                Ok(skipped_step_outcome())
            }
            Ok(false) => run_admitted_step(step, &ctx),
            Err(error) => Err(error),
        };
        if !skipped && let Some(state) = ctx.terminal_run_state()? {
            // A gracefully cancelled pull drain ends itself `cancelled` inside
            // its final pass; stop cleanly without checkpointing or advancing.
            if ran.as_ref().is_ok_and(|outcome| outcome.success)
                && ctx.is_graceful_drain_cancel(state)
            {
                break;
            }
            return Err(DispatchError::RunTerminal {
                run_id: ctx.run_id.clone(),
                state,
            });
        }
        let failure = match ran {
            Ok(outcome) if outcome.success => Ok(outcome),
            Ok(outcome) => {
                let failure_code = outcome.failure_code.clone();
                let message = outcome
                    .message
                    .unwrap_or_else(|| format!("step `{}` completed with success=false", step.id));
                Err((
                    DispatchError::JobExecution(message.clone()),
                    Some(message),
                    failure_code,
                ))
            }
            Err(error) => {
                let error = completion_quota_refusal(&ctx, step, error);
                let failure_code = error.step_failure_code();
                // The typed code rides on the job outcome: an `Err` would
                // collapse at the `OrbitError` boundary and persist no code.
                let unsuccessful = matches!(error, DispatchError::InspectionCrewUnavailable(_))
                    .then(|| error.to_string());
                Err((error, unsuccessful, failure_code))
            }
        };
        let mut outcome = match failure {
            Ok(outcome) => outcome,
            Err((DispatchError::ReviewEvidenceHold(hold), _, _)) => {
                record_pipeline(
                    &ctx,
                    &step.id,
                    serde_json::json!({
                        "gate": "awaiting_evidence",
                        "evidence_hold": hold,
                    }),
                );
                overall_ok = false;
                evidence_hold = Some(*hold);
                break;
            }
            Err((DispatchError::ForgeUnavailableHold(hold), _, _)) => {
                let hold = lineage_forge_hold(*hold, &step.id, resume);
                record_pipeline(
                    &ctx,
                    &step.id,
                    serde_json::json!({
                        "gate": "forge_unavailable",
                        "forge_hold": hold,
                    }),
                );
                overall_ok = false;
                overall_message = Some(hold.text(&format!(
                    "step `{}` held: the forge refused the push of {} to {} {} times over {} s",
                    step.id,
                    hold.head_sha,
                    hold.target_ref,
                    hold.attempts,
                    hold.waited_ms / 1000,
                )));
                forge_hold = Some(hold);
                break;
            }
            Err((DispatchError::AutoTaskParked(park), _, _)) => {
                // Not a failure: no final recovery or failure handoff runs.
                // The park must be durable before the worker lets go.
                ctx.host.park_job_run(run_id, &park).map_err(|error| {
                    DispatchError::JobExecution(format!(
                        "step `{}` parked but the park was not recorded: {error}",
                        step.id
                    ))
                })?;
                overall_ok = false;
                overall_message = Some(park.reason.clone());
                parked = Some(*park);
                break;
            }
            Err((error @ DispatchError::ChildRunCancelled { .. }, _, _)) => {
                overall_ok = false;
                overall_message = Some(format!("step `{}` {error}", step.id));
                child_cancelled = true;
                break;
            }
            // A terminal run admits no further work: do not run final recovery,
            // failure handoff, or later steps, and do not checkpoint late results.
            Err((error @ DispatchError::RunTerminal { .. }, _, _)) => return Err(error),
            // A parked delivery already recorded its stop. Neither repair nor
            // failure handoff may change its task or candidate on this run.
            Err((error @ DispatchError::DeliveryRefused { .. }, _, _)) => return Err(error),
            // The deferred footprint stayed held past its wait and no editor
            // started: the published candidate is exactly as adopted, so
            // neither final recovery nor the failure handoff may touch it.
            // Finalization holds the run for a later admission.
            Err((error @ DispatchError::FootprintUnavailable(_), _, _)) => return Err(error),
            // The host refused sandbox setup before the agent could start.
            // Retry and recovery cannot repair the host checkout.
            Err((error @ DispatchError::GitObjectLinkEscape(_), _, _)) => return Err(error),
            // A bounded full-ancestry source-inspection fetch timed out before
            // the provider started. Drop the slot and hold the run for later
            // admission without spending final recovery or failure handoff.
            Err((error @ DispatchError::SourceInspectionFetchTimeout(_), _, _)) => {
                return Err(error);
            }
            // A fresh claim can retry against the new primary baseline.
            // There is no checkout repair or failure handoff to run.
            Err((error @ DispatchError::ClaimedPrimaryCheckoutMoved { .. }, _, code)) => {
                overall_ok = false;
                overall_message = Some(error.to_string());
                overall_failure_code = code;
                break;
            }
            Err((error, unsuccessful, failure_code)) => {
                let verdict = attempt_final_recovery(
                    job,
                    &ctx,
                    index,
                    &error,
                    failure_code.as_ref(),
                    &mut final_recovery,
                );
                // Re-check in case the run turned terminal while final recovery
                // was running; neither resume nor failure handoff may proceed.
                ctx.ensure_run_not_terminal()?;
                if let FinalRecoveryVerdict::Resume(target, context) = verdict {
                    resume_context = Some(*context);
                    forget_step_outputs_from(&ctx, job, target);
                    rerunning = true;
                    index = target;
                    continue;
                }
                // [ORB-19430] A read-only completion observation whose bounded
                // retry is spent, or that has none, holds: nothing changed on
                // the forge, so the held run resumes completion once it answers.
                // [ORB-25661] The same hold follows a park or current-policy
                // requeue final recovery successfully applied for the verified
                // unchanged candidate: its recorded disposition stands, and no
                // failure handoff runs over it.
                if let (
                    FinalRecoveryVerdict::Skipped | FinalRecoveryVerdict::CompletionObservationHeld,
                    DispatchError::CompletionObservationUnavailable { action, message },
                ) = (&verdict, &error)
                {
                    return Err(DispatchError::DeliveryRefused {
                        cause: None,
                        action: action.clone(),
                        refusal:
                            orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
                        message: if ctx.input.get(SOURCE_REPAIR_KEY).is_some() {
                            vcs::source_repair_forge_observation_hold_message(
                                &ctx.run_id,
                                message,
                                false,
                            )
                        } else {
                            vcs::forge_observation_hold_message(message)
                        },
                    });
                }
                if verdict.runs_failure_activity() {
                    attempt_failure_activity(step, &ctx, &error, failure_code.as_ref());
                }
                match unsuccessful {
                    Some(message) => {
                        overall_ok = false;
                        overall_message = Some(message);
                        overall_failure_code = failure_code;
                        break;
                    }
                    None => return Err(error),
                }
            }
        };
        if refreshes_preparation && let Some(refresh) = preparation_refresh.as_ref() {
            refresh.annotate_output(&mut outcome.output)?;
            record_pipeline(&ctx, &step.id, outcome.output.clone());
            skipped = false;
        }
        if skipped {
            checkpoint_skipped_step(&ctx, step_index, &step.id);
            index += 1;
            continue;
        }
        let compound_outputs = pipeline_before
            .map(|before| compound_outputs_since(&ctx, step, &before))
            .unwrap_or_default();
        let script_outputs = exposed_output_sets(&ctx, &step.id, &compound_outputs);
        checkpoint_completed_step(
            &ctx,
            step_index,
            &step.id,
            &outcome.output,
            &compound_outputs,
            &script_outputs,
        );
        index += 1;
    }

    Ok(JobOutcome {
        success: overall_ok,
        evidence_hold,
        forge_hold,
        child_cancelled,
        pipeline: ctx.pipeline_value(),
        message: (!overall_ok).then_some(overall_message).flatten(),
        failure_code: overall_failure_code,
        audit_failures: audit.audit_failure_count(),
        degraded_audit: audit.degraded_audit(),
        telemetry_failures: audit.telemetry_failure_count(),
        degraded_telemetry: audit.degraded_telemetry(),
        parked,
    })
}
