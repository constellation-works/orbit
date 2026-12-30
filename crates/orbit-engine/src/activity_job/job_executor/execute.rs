//! Job execution, resume seeding, and top-level checkpoints.

use orbit_types::workflow::activity_job::{ScriptOutputSet, script_failure};
use orbit_types::workflow::{
    HeldStepCause, JobRunState, PipelineState, RunCompletion, SOURCE_REPAIR_KEY,
    SuccessfulCheckpoint, github_quota_reset_text, is_claimed_run,
    pr_completion_has_merge_provenance, pr_completion_has_mutation_provenance,
    pr_open_quota_source_repair_guidance, run_completion,
};
use std::collections::BTreeMap;

use super::*;
use crate::activity_job::cli_runner::task_ids_from_input;
use crate::activity_job::{V2ActivityCatalog, resolve_job_target_refs};
use crate::executor::automation::vcs;

pub(super) fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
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
    let recovery_validation_continuations = super::validate::recovery_validation_continuations(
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
        check_repair_activity: super::recovery::check_repair_activity(job),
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

fn completion_quota_refusal(
    ctx: &ExecCtx<'_>,
    step: &JobV2Step,
    error: DispatchError,
) -> DispatchError {
    if let DispatchError::DeliveryRefused {
        cause,
        action,
        refusal,
        message,
    } = error
    {
        let quota_reset = matches!(cause, Some(HeldStepCause::CompletionQuotaObservation));
        let cause = if quota_reset { None } else { cause };
        let message = if refusal
            == orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable
            && ctx.input.get(SOURCE_REPAIR_KEY).is_some()
        {
            // Step inputs for `pr_complete` omit `SOURCE_REPAIR_KEY`; replace
            // the generic-resume tail using the typed quota-reset marker.
            vcs::adapt_forge_observation_hold_for_source_repair(&ctx.run_id, message, quota_reset)
        } else {
            message
        };
        return DispatchError::DeliveryRefused {
            cause,
            action,
            refusal,
            message,
        };
    }
    let DispatchError::CompletionCoreQuota { hold, message } = error else {
        return error;
    };
    if run_completion(&ctx.input) != Some(RunCompletion::Done) {
        return unadmitted_completion_quota(hold, message);
    }
    match ctx
        .host
        .record_completion_core_quota_hold(&ctx.run_id, &step.id, &hold)
    {
        Ok(true) => {
            return DispatchError::DeliveryRefused {
                cause: None,
                action: "pr_complete".into(),
                refusal: match hold.fallback {
                    Some(orbit_types::workflow::DeliveryRefusal::MergeQuotaUnsent) => {
                        orbit_types::workflow::DeliveryRefusal::MergeQuotaUnsent
                    }
                    _ => orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
                },
                message,
            };
        }
        Ok(false) => {}
        Err(error) => tracing::warn!(
            run_id = ctx.run_id,
            step_id = step.id,
            %error,
            "completion quota hold could not be authenticated",
        ),
    }
    if hold.fallback.is_none() && declined_quota_can_hold(ctx) {
        let reset = github_quota_reset_text(hold.reset_epoch_seconds);
        let cause = format!("{message}; `core` reads may resume at {reset}");
        let message = if ctx.input.get(SOURCE_REPAIR_KEY).is_some() {
            // Operator source-repair authority covers one attempt only, so
            // generic resume rejects this held run before checking the hold.
            vcs::source_repair_forge_observation_hold_message(&ctx.run_id, &cause, true)
        } else {
            // Without the authenticated record this is an ordinary observation
            // hold: a resume reads the forge and applies every gate again.
            vcs::forge_observation_hold_message(&cause)
        };
        return DispatchError::DeliveryRefused {
            cause: None,
            action: "pr_complete".into(),
            refusal: orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
            message,
        };
    }
    let message = if hold.fallback
        == Some(orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable)
        && ctx.input.get(SOURCE_REPAIR_KEY).is_some()
    {
        // `repaired_quota_failure` runs inside `pr_complete`, whose step input
        // omits `SOURCE_REPAIR_KEY`; replace the generic-resume tail here.
        vcs::adapt_forge_observation_hold_for_source_repair(&ctx.run_id, message, true)
    } else {
        message
    };
    unadmitted_completion_quota(hold, message)
}

/// Hold an owner-local run whose `pr_open` call was refused on GitHub quota
/// with a known reset: the candidate was not judged and the reset is known.
/// A claimed leaf keeps the failure, which its owner settles.
/// The run is not settled yet, so finalization writes the task comment.
pub(super) fn pr_open_quota_hold(ctx: &ExecCtx<'_>, error: DispatchError) -> DispatchError {
    match error {
        DispatchError::PrOpenGraphqlQuota {
            reset_epoch_seconds,
            delivery_task_ids,
            resource,
            message,
        } if !is_claimed_run(&ctx.input) => {
            let reset = github_quota_reset_text(reset_epoch_seconds);
            let calls = resource.map_or_else(
                || "GitHub calls".to_string(),
                |resource| format!("`{resource}` reads"),
            );
            let recovery = if ctx.input.get(SOURCE_REPAIR_KEY).is_some() {
                pr_open_quota_source_repair_guidance(&ctx.run_id)
            } else {
                format!(
                    "after the reset, `orbit job resume {}` looks for an open pull request \
                     again before creating one",
                    ctx.run_id
                )
            };
            DispatchError::DeliveryRefused {
                cause: Some(HeldStepCause::PrOpenGraphqlQuota {
                    reset_epoch_seconds,
                    delivery_task_ids,
                }),
                action: "pr_open".into(),
                refusal: orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
                message: format!(
                    "{}: pr_open hit GitHub quota ({message}); {calls} may resume at \
                     {reset}; the run is held and the task stays in progress; {recovery}",
                    orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable
                        .error_code(),
                ),
            }
        }
        other => other,
    }
}

/// Whether a quota refusal the host declined to record may still hold the run.
/// A claimed leaf, a recorded or possibly sent merge or auto-merge request and
/// an unreadable history stay failures, as does a repaired publication unless
/// this run is itself a source repair.
fn declined_quota_can_hold(ctx: &ExecCtx<'_>) -> bool {
    if is_claimed_run(&ctx.input) {
        return false;
    }
    let source_repair = ctx.input.get(SOURCE_REPAIR_KEY).is_some();
    let task_ids = task_ids_from_input(&ctx.input);
    !task_ids.is_empty()
        && task_ids
            .iter()
            .all(|task_id| match ctx.host.get_task_history(task_id) {
                Ok(history) => {
                    !pr_completion_has_merge_provenance(&history)
                        && (source_repair || !pr_completion_has_mutation_provenance(&history))
                }
                Err(error) => {
                    tracing::warn!(
                        run_id = ctx.run_id,
                        task_id,
                        %error,
                        "task history unreadable; the quota refusal stays a failure",
                    );
                    false
                }
            })
}

fn unadmitted_completion_quota(
    hold: orbit_common::GithubCoreQuotaHold,
    message: String,
) -> DispatchError {
    match hold.fallback {
        Some(refusal) => DispatchError::DeliveryRefused {
            cause: None,
            action: "pr_complete".into(),
            refusal,
            message,
        },
        None => DispatchError::action_failed("pr_complete", format!("execution failed: {message}")),
    }
}

/// [ORB-14617] Keep the original retry window only for the same push.
fn lineage_forge_hold(
    mut hold: orbit_types::workflow::ForgeUnavailableHold,
    step_id: &str,
    resume: Option<&PipelineState>,
) -> orbit_types::workflow::ForgeUnavailableHold {
    step_id.clone_into(&mut hold.step_id);
    if let Some(earlier) = resume.and_then(|state| state.pull_drain.forge_hold.as_ref())
        && earlier.step_id == step_id
        && earlier.target_ref == hold.target_ref
        && earlier.head_sha == hold.head_sha
    {
        hold.held_since = hold.held_since.min(earlier.held_since);
    }
    hold
}

/// [ORB-10002] Seed the executor pipeline map from successful checkpoints so
/// resume-skipped steps' outputs stay visible without exposing failed or
/// timed-out data. A step its `when:` skipped (`skipped_steps`) stays absent,
/// as it was in the source run; an executed step's null output is restored.
///
/// Per completed step, in step order (so a later step's write wins, as it
/// did in the source run): its own output, a top-level fan-in `collect`
/// alias (always the same value as that output, so it is derived rather
/// than stored), then the nested entries in `compound_outputs`. Checkpoints
/// recorded before `compound_outputs` existed restore the first two only.
///
/// The second map holds the script output sets behind `steps.<id>.files`,
/// by pipeline key. A step's recorded sets are restored only for keys that
/// step wrote, and a later step's write of a key drops an earlier set, so a
/// set never outlives the output it belongs to.
fn seed_pipeline_from_resume(
    job: &JobV2,
    resume: Option<&PipelineState>,
) -> (HashMap<String, Value>, HashMap<String, ScriptOutputSet>) {
    let Some(state) = resume else {
        return (HashMap::new(), HashMap::new());
    };

    let mut seeded = HashMap::new();
    let mut sets: HashMap<String, ScriptOutputSet> = HashMap::new();
    for (index, step) in job.steps.iter().enumerate() {
        let step_index = index as u32;
        if state.step_states.get(&step_index) != Some(&JobRunState::Success) {
            continue;
        }
        // A step its `when:` skipped exposed nothing; its null checkpoint
        // output is not one to restore.
        if state.skipped_steps.contains(&step_index) {
            continue;
        }
        let Some(output) = state.step_outputs.get(&step_index) else {
            continue;
        };
        insert_checkpointed_step_outputs(step, step_index, output, state, &mut seeded, &mut sets);
    }
    (seeded, sets)
}

/// Reconstruct the `steps.*` template map visible immediately before top-level
/// `step_index`, rejecting any checkpoint whose step output and pipeline entry
/// disagree.
pub(super) fn seed_pipeline_before_step(
    job: &JobV2,
    state: &PipelineState,
    step_index: usize,
) -> Result<PipelineSteps, DispatchError> {
    let Some(prior_steps) = job.steps.get(..step_index) else {
        return Err(DispatchError::JobExecution(format!(
            "step index {step_index} is out of bounds for job with {} steps",
            job.steps.len()
        )));
    };

    let mut seeded = HashMap::new();
    let mut sets: HashMap<String, ScriptOutputSet> = HashMap::new();
    for (index, step) in prior_steps.iter().enumerate() {
        let Ok(prior_index) = u32::try_from(index) else {
            continue;
        };
        if state.skipped_steps.contains(&prior_index) {
            continue;
        }
        match state.successful_checkpoint(prior_index, &step.id) {
            SuccessfulCheckpoint::Recorded(output) => {
                insert_checkpointed_step_outputs(
                    step,
                    prior_index,
                    output,
                    state,
                    &mut seeded,
                    &mut sets,
                );
            }
            SuccessfulCheckpoint::Inconsistent => {
                return Err(DispatchError::JobExecution(format!(
                    "step checkpoint '{}' (index {prior_index}) is inconsistent between step \
                     output and pipeline state",
                    step.id
                )));
            }
            SuccessfulCheckpoint::Absent => {}
        }
    }
    Ok(pipeline_steps_from_raw(seeded, sets))
}

fn insert_checkpointed_step_outputs(
    step: &JobV2Step,
    step_index: u32,
    output: &Value,
    state: &PipelineState,
    seeded: &mut HashMap<String, Value>,
    sets: &mut HashMap<String, ScriptOutputSet>,
) {
    // A guarded fan-out checkpoints null when skipped. It did not
    // publish its collect alias; restoring that null can overwrite a
    // sibling's real collection (notably the empty verification path).
    let mut written: Vec<&str> = Vec::new();
    if let Some(alias) = fan_in_alias(step)
        && output.is_array()
    {
        seeded.insert(alias.to_string(), output.clone());
        written.push(alias);
    }
    seeded.insert(step.id.clone(), output.clone());
    written.push(&step.id);
    if let Some(nested) = state.compound_outputs.get(&step_index) {
        seeded.extend(
            nested
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
        written.extend(nested.keys().map(String::as_str));
    }
    let recorded = state.script_output_sets.get(&step_index);
    for key in written {
        match recorded.and_then(|recorded| recorded.get(key)) {
            Some(set) => sets.insert(key.to_string(), set.clone()),
            None => sets.remove(key),
        };
    }
}

/// Refuse a resume whose recorded output sets are not the ones their
/// producer stored: a descriptor is a claim, honoured only while it names
/// the pipeline key it backs, came from this run or a run it resumes, and
/// the host's producer record and the stored bytes still match it. A
/// missing, edited, forged or foreign set stops the run (or the restored
/// branch) before any step uses it, rather than handing a later step
/// references to files that are gone or different. Restoring the set is
/// never replaced by re-running its producer, which would hide the loss.
pub(super) fn verify_resumed_output_sets<'a>(
    host: &(impl Dispatch + ?Sized),
    run_id: &str,
    sets: impl IntoIterator<Item = (&'a String, &'a ScriptOutputSet)>,
) -> Result<(), DispatchError> {
    let mut sets: Vec<(&String, &ScriptOutputSet)> = sets.into_iter().collect();
    sets.sort_by_key(|(key, _)| *key);
    for (key, set) in sets {
        let refused = |reason: String| DispatchError::ScriptOutputFiles {
            code: script_failure::OUTPUTS_UNAVAILABLE,
            step_id: key.clone(),
            message: format!(
                "resume refused: the checkpointed output set {} {reason}",
                set.set_id
            ),
        };
        if set.step_id != *key {
            return Err(refused(format!(
                "was produced by step `{}`, not this step",
                set.step_id
            )));
        }
        if !set.identity_matches() {
            return Err(refused("does not match its own identity".to_string()));
        }
        host.verify_script_output_set(run_id, set)
            .map_err(refused)?;
    }
    Ok(())
}

/// The script output sets behind the entries a completed top-level step
/// exposed (its own id and its compound entries), for its checkpoint.
fn exposed_output_sets(
    ctx: &ExecCtx<'_, impl ?Sized>,
    step_id: &str,
    compound_outputs: &BTreeMap<String, Value>,
) -> BTreeMap<String, ScriptOutputSet> {
    let pipeline = ctx.pipeline_snapshot();
    std::iter::once(step_id)
        .chain(compound_outputs.keys().map(String::as_str))
        .filter_map(|key| {
            let set = step_output_set(pipeline.get(key)?)?;
            Some((key.to_string(), set))
        })
        .collect()
}

/// Carry only conflict diagnostics for incomplete steps, without turning
/// their persisted output into a usable success checkpoint.
///
/// This is the seed. A conflict observed later replaces that step's entry
/// through `record_conflict_diagnostics`; final recovery does not.
fn seed_diagnostics_from_resume(
    job: &JobV2,
    resume: Option<&PipelineState>,
) -> HashMap<String, Value> {
    let Some(state) = resume else {
        return HashMap::new();
    };
    job.steps
        .iter()
        .enumerate()
        .filter(|(index, _)| state.step_states.get(&(*index as u32)) != Some(&JobRunState::Success))
        .filter_map(|(_, step)| {
            let output = state.pipeline_step_output(&step.id)?;
            let diagnostics: serde_json::Map<String, Value> = CONFLICT_DIAGNOSTIC_KEYS
                .into_iter()
                .filter_map(|key| {
                    output
                        .get(key)
                        .map(|value| (key.to_string(), value.clone()))
                })
                .collect();
            (!diagnostics.is_empty()).then(|| (step.id.clone(), Value::Object(diagnostics)))
        })
        .collect()
}

fn step_is_compound(step: &JobV2Step) -> bool {
    matches!(
        step.body,
        JobV2StepBody::Parallel { .. } | JobV2StepBody::FanOut { .. } | JobV2StepBody::Loop { .. }
    )
}

/// The `collect` alias a fan-out step records next to its own id.
pub(super) fn fan_in_alias(step: &JobV2Step) -> Option<&str> {
    match &step.body {
        JobV2StepBody::FanOut { fan_in, .. } => fan_in.collect.as_deref(),
        _ => None,
    }
}

/// Pipeline entries a completed compound step wrote besides its own output:
/// every key whose value differs from the pre-step map. The step's own id
/// and a top-level fan-in alias are excluded — the checkpoint output already
/// carries both. A rewrite with an unchanged value is omitted, which resumes
/// identically because the earlier writer's checkpoint restores that value.
///
/// A failed branch tolerated by a successful `any` / `quorum` parallel join
/// keeps whatever it recorded, exactly as the uninterrupted run exposed it:
/// the resumed pipeline mirrors what downstream steps saw, not a filtered
/// view. (Fan-out workers write into their own map and never reach this one.)
fn compound_outputs_since(
    ctx: &ExecCtx<'_, impl ?Sized>,
    step: &JobV2Step,
    before: &PipelineSteps,
) -> BTreeMap<String, Value> {
    let alias = fan_in_alias(step);
    ctx.pipeline_snapshot()
        .iter()
        .filter(|(key, _)| key.as_str() != step.id && Some(key.as_str()) != alias)
        .filter(|(key, value)| before.get(key.as_str()) != Some(*value))
        .map(|(key, value)| (key.clone(), unwrap_step_output(value)))
        .collect()
}

/// [ORB-10002] True when the resume snapshot records this top-level step as
/// completed successfully; such steps are skipped instead of re-executed.
fn step_completed_in_resume(resume: Option<&PipelineState>, step_index: u32) -> bool {
    resume.is_some_and(|state| state.step_states.get(&step_index) == Some(&JobRunState::Success))
}

/// [ORB-13907] Drop what the steps from `index` on recorded, before a
/// final-recovery `resume` reruns them: their own outputs, fan-in aliases,
/// and nested entries. A rerun step whose `when:` is now false must not leave
/// the previous pass's output visible to later templates.
fn forget_step_outputs_from(ctx: &ExecCtx<'_, impl ?Sized>, job: &JobV2, index: usize) {
    let mut keys = Vec::new();
    for step in &job.steps[index..] {
        collect_step_keys(step, &mut keys);
    }
    let mut steps = ctx.pipeline.lock().unwrap_or_else(PoisonError::into_inner);
    let steps = Arc::make_mut(&mut steps);
    for key in keys {
        steps.remove(key);
    }
}

pub(super) fn collect_step_keys<'a>(step: &'a JobV2Step, keys: &mut Vec<&'a str>) {
    keys.push(&step.id);
    match &step.body {
        JobV2StepBody::Parallel { parallel } => {
            for branch in &parallel.branches {
                collect_step_keys(branch, keys);
            }
        }
        JobV2StepBody::FanOut { fan_out, fan_in } => {
            keys.extend(fan_in.collect.as_deref());
            keys.extend(fan_in.errors.as_deref());
            collect_step_keys(&fan_out.worker, keys);
        }
        JobV2StepBody::Loop { loop_ } => {
            for nested in &loop_.steps {
                collect_step_keys(nested, keys);
            }
        }
        JobV2StepBody::Target(_) | JobV2StepBody::TargetRef(_) => {}
    }
}

/// [`checkpoint_completed_step`] for a top-level step its `when:` skipped.
fn checkpoint_skipped_step(
    ctx: &ExecCtx<'_, impl Recovery + ?Sized>,
    step_index: u32,
    step_id: &str,
) {
    if let Err(error) = ctx
        .host
        .checkpoint_skipped_step(&ctx.run_id, step_index, step_id)
    {
        tracing::warn!(
            target: "orbit.engine.job_executor",
            run_id = %ctx.run_id,
            step_id,
            step_index,
            error = %error,
            "skipped step checkpoint persistence failed; run continues without a durable checkpoint",
        );
    }
}

/// [ORB-10002] Persist a checkpoint for a completed top-level step through
/// the host. The payload is what this step exposed — its output plus any
/// compound entries; the host accumulates by step, so persisted bytes per
/// checkpoint stay O(step output). Non-fatal: a checkpoint write failure
/// degrades resumability but must never fail an otherwise-successful run.
fn checkpoint_completed_step(
    ctx: &ExecCtx<'_, impl Recovery + ?Sized>,
    step_index: u32,
    step_id: &str,
    output: &Value,
    compound_outputs: &BTreeMap<String, Value>,
    script_outputs: &BTreeMap<String, ScriptOutputSet>,
) {
    if let Err(error) = ctx.host.checkpoint_step(
        &ctx.run_id,
        step_index,
        step_id,
        output,
        compound_outputs,
        script_outputs,
    ) {
        tracing::warn!(
            target: "orbit.engine.job_executor",
            run_id = %ctx.run_id,
            step_id,
            step_index,
            error = %error,
            "step checkpoint persistence failed; run continues without a durable checkpoint",
        );
    }
}
