//! The runtime's side of the engine's job-level final recovery hook
//! [ORB-13907].
//!
//! Admission records the hook in the run's state before the activity runs,
//! which is what makes it once per run across crashes and resumes. A decision
//! is then recorded in the same place and, unless it is `resume`, applied:
//! through the deterministic applier for a task this workspace owns, or left
//! for the claim settlement when the run is a claimed leaf, whose task lives
//! on its owner. A local `resume_run` is refused and escalates, because the run
//! applying it is still live.
//!
//! A local settlement is crash-safe without a journal of its own. The
//! decision is recorded in run state before the task is touched. The
//! applier's write is idempotent per admitting run, and the outcome is
//! recorded last. A crash between any two steps leaves state that a retry or
//! a resumed run replays to the same outcome. When only the last write fails,
//! the task's own record of the decision shows that it was applied.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_engine::{
    FinalRecoveryAdmission, FinalRecoveryAdmissionRequest, FinalRecoveryApplication,
    FinalRecoveryApplied,
};
use orbit_types::workflow::{
    FinalRecoveryAct, FinalRecoveryCheckpoint, FinalRecoveryCheckpointOutcome,
    FinalRecoveryDecision, FinalRecoveryKey, FinalRecoveryObservedTask, JobRunState,
    MAX_DECISION_TEXT_CHARS, RunStateUpdate,
};

use crate::app::run::claimed_leaf_admission;
use crate::app::run::terminal_run_error;
use crate::app::task;
use crate::app::task::{
    FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest, FinalRecoveryRequeueBound,
    FinalRecoveryTaskRevision, TERMINAL_REFUSAL_MARK,
};
use crate::runtime::Run;
use crate::runtime::Stored;

/// The part of a proposed run ID that a refusal shows. An answer may name any
/// text, so it can be longer than a real ID.
const MAX_SHOWN_RUN_ID_CHARS: usize = 200;

/// Admit a failed run's final recovery, recording it in the run's state so
/// it never runs again for this run or any run resumed from it. Skips when
/// `workflow.purpose_crews.final_recovery` is empty, the run already spent it, or
/// the run is no longer running.
pub(crate) fn admit_run_final_recovery(
    rt: &Stored,
    run_id: &str,
    request: &FinalRecoveryAdmissionRequest,
) -> Result<FinalRecoveryAdmission, OrbitError> {
    admit(rt, run_id, request)
}

/// Record an admitted final recovery's decision and act on it: `resume`
/// is the engine's, a claimed leaf's decision waits for its failure
/// settlement, and any other decision goes through the applier.
pub(crate) fn apply_run_final_recovery(
    rt: &Run,
    run_id: &str,
    application: &FinalRecoveryApplication,
) -> Result<FinalRecoveryApplied, OrbitError> {
    apply(rt, run_id, application)
}

fn admit(
    runtime: &Stored,
    run_id: &str,
    request: &FinalRecoveryAdmissionRequest,
) -> Result<FinalRecoveryAdmission, OrbitError> {
    if runtime.base().settings().final_recovery_crews().is_empty() {
        return Ok(skipped(
            "final recovery is disabled: `workflow.purpose_crews.final_recovery` is []",
        ));
    }
    // A claimed leaf's task belongs to its owner; the owner re-reads it when
    // it applies the settled decision, so nothing is observed here.
    let Some(run) = runtime.stores().jobs().get_job_run(run_id)? else {
        return Ok(skipped("the run does not exist"));
    };
    if run
        .input
        .as_ref()
        .and_then(|input| input.get(orbit_types::workflow::SOURCE_REPAIR_KEY))
        .and_then(|admission| admission.get("authorizer_provenance"))
        .and_then(serde_json::Value::as_str)
        == Some(orbit_types::workflow::RESIDENT_SOURCE_REPAIR_PROVENANCE)
    {
        return Ok(skipped(
            "resident recovery already used this leaf's recovery attempt",
        ));
    }
    let observed = if claimed_leaf_admission(runtime, run_id)?.is_some() {
        None
    } else {
        let task = task::get_task(runtime, &request.task_id)?;
        let revision = task::final_recovery_revision(runtime, &task)?;
        Some(FinalRecoveryObservedTask {
            status: revision.status,
            updated_at: revision.updated_at,
            lifecycle_digest: revision.lifecycle_digest,
        })
    };
    let mut refusal = None;
    let update = runtime
        .stores()
        .jobs()
        .update_run_state(run_id, &mut |run_state, state| {
            if run_state != JobRunState::Running {
                refusal = Some(format!("the run is {run_state}, not running"));
            } else if state.final_recovery.is_some() {
                refusal = Some(
                    "final recovery already ran for this run or the run it resumed".to_string(),
                );
            } else {
                state.final_recovery = Some(FinalRecoveryCheckpoint {
                    key: FinalRecoveryKey {
                        run_id: run_id.to_string(),
                        attempt: run.attempt,
                    },
                    failed_step_id: request.failed_step_id.clone(),
                    task_id: request.task_id.clone(),
                    observed: observed.clone(),
                    base_ref: request.base_ref.clone(),
                    admitted_at: Utc::now(),
                    decision: None,
                    fault: Default::default(),
                    repair_commit: None,
                    resume_context: None,
                    outcome: None,
                });
                state.updated_at = Utc::now();
            }
            Ok(())
        })?;
    if update != RunStateUpdate::Updated {
        return Ok(skipped(
            "the run has no persisted state to record final recovery in",
        ));
    }
    Ok(match refusal {
        Some(reason) => skipped(&reason),
        None => FinalRecoveryAdmission::Admitted,
    })
}

fn apply(
    runtime: &Run,
    run_id: &str,
    application: &FinalRecoveryApplication,
) -> Result<FinalRecoveryApplied, OrbitError> {
    let mut checkpoint = runtime
        .stored()
        .stores()
        .jobs()
        .read_run_state(run_id)?
        .and_then(|state| state.final_recovery);
    // This read lets a refused decision stop early. `record_decision` makes
    // the same check again in the write itself, where it is binding.
    let checkpoint = admitted_for(run_id, application, checkpoint.as_mut())?.clone();
    let decision = &application.decision;
    if let Some(state) = runtime.stored().stores().jobs().get_job_run_state(run_id)?
        && state.is_terminal()
    {
        // Replaying an already-recorded outcome on a terminal run is a pure
        // read; a terminal run must never apply a new decision or mutate the
        // task or run state.
        if checkpoint.decision.as_ref() == Some(decision)
            && let Some(outcome) = checkpoint.outcome
        {
            return Ok(applied_from_checkpoint_outcome(outcome));
        }
        return Err(terminal_run_error(run_id, state));
    }
    if matches!(decision, FinalRecoveryDecision::Resume { .. }) {
        record_decision(
            runtime.stored(),
            run_id,
            &checkpoint.key,
            application,
            Some(&FinalRecoveryApplied::Resume),
        )?;
        return Ok(FinalRecoveryApplied::Resume);
    }
    // The intent is durable before the task is touched. If recording it
    // fails, the task stays as the failure left it.
    if checkpoint.decision.is_none() {
        record_decision(runtime.stored(), run_id, &checkpoint.key, application, None)?;
    }

    if claimed_leaf_admission(runtime.stored(), run_id)?.is_some() {
        // The recorded decision is what the leaf's failure settlement
        // carries; the owner applies it.
        let outcome = "recorded for the claim settlement; the owner applies it".to_string();
        let applied = match decision {
            FinalRecoveryDecision::Escalate { .. } => FinalRecoveryApplied::Escalated { outcome },
            _ => FinalRecoveryApplied::Settled { outcome },
        };
        if let Err(error) = record_decision(
            runtime.stored(),
            run_id,
            &checkpoint.key,
            application,
            Some(&applied),
        ) {
            tracing::warn!(
                target: "orbit.core.final_recovery",
                run_id,
                error = %error,
                "claimed leaf final recovery outcome not recorded; its recorded decision still \
                 rides on the settlement",
            );
        }
        return Ok(applied);
    }

    let observed = checkpoint.observed.ok_or_else(|| {
        OrbitError::Execution(format!(
            "run '{run_id}' admitted final recovery without observing task '{}'",
            application.task_id
        ))
    })?;
    // Keyed by the admitting run, so a run resumed from this state replays
    // the same application rather than making a second one.
    let request = FinalRecoveryRequest {
        task_id: application.task_id.clone(),
        run_id: checkpoint.key.run_id.clone(),
        observed: FinalRecoveryTaskRevision {
            status: observed.status,
            updated_at: observed.updated_at,
            lifecycle_digest: observed.lifecycle_digest,
        },
        repo_root: application.workspace_path.clone(),
        base_ref: checkpoint.base_ref.clone().unwrap_or_default(),
        completion: if application.completion_done {
            FinalRecoveryCompletion::Done
        } else {
            FinalRecoveryCompletion::Review
        },
        requeue_bound: FinalRecoveryRequeueBound::default(),
    };
    let output = without_resume_run(decision)
        .to_attributed_value(&application.fault)
        .map_err(|error| OrbitError::Execution(format!("encode decision: {error}")))?;
    // When a write after the applier's own fails, the task's record of this
    // run's decision is the authority. Reporting an error would escalate
    // settled work into the failure path.
    let recorded = || {
        task::recorded_final_recovery(
            runtime.stored(),
            &application.task_id,
            &checkpoint.key.run_id,
        )
        .ok()
        .flatten()
    };
    // Only the engine's own classification carries `infrastructure`.
    let infra =
        application
            .infrastructure
            .map(|class| orbit_types::workflow::TransientInfraBlock {
                schema_version: 1,
                run_id: checkpoint.key.run_id.clone(),
                failed_step_id: application.failed_step_id.clone(),
                class,
            });
    let outcome = match task::apply_classified_final_recovery(
        runtime,
        &request,
        Some(&output),
        infra,
        application.completion_observation,
    ) {
        Ok(outcome) => outcome,
        Err(error) => {
            let Some(outcome) = recorded() else {
                return Err(error);
            };
            warn_applied_despite(run_id, application, &error);
            outcome
        }
    };
    let applied = applied_from(outcome.clone());
    if let Err(error) = record_decision(
        runtime.stored(),
        run_id,
        &checkpoint.key,
        application,
        Some(&applied),
    ) {
        let reflected = recorded().is_some_and(|recorded| {
            std::mem::discriminant(&recorded) == std::mem::discriminant(&outcome)
        });
        if !reflected {
            return Err(error);
        }
        warn_applied_despite(run_id, application, &error);
    }
    Ok(applied)
}

/// `decision` with `resume_run` replaced by an escalation that says why.
///
/// The run applying the decision is still live, so resuming another run would
/// put two runs on one task. The engine does not offer `resume_run` here, but
/// the answer may name it anyway. The blocked-task backstop and the owner of a
/// settled claim apply it after the failed run has ended.
fn without_resume_run(decision: &FinalRecoveryDecision) -> FinalRecoveryDecision {
    let FinalRecoveryDecision::ResumeRun { run_id, reason } = decision else {
        return decision.clone();
    };
    // The explanation comes first and each proposed text has its own limit, so
    // no accepted answer can push it out of the bounded diagnosis.
    let run_id: String = run_id.trim().chars().take(MAX_SHOWN_RUN_ID_CHARS).collect();
    let reason: String = reason
        .trim()
        .chars()
        .take(MAX_DECISION_TEXT_CHARS / 2)
        .collect();
    FinalRecoveryDecision::Escalate {
        act: Some(FinalRecoveryAct::Reversible),
        diagnosis: format!(
            "`resume_run` refused: the failed run is still live. Proposed run: {run_id}. Proposed \
             reason: {reason}"
        ),
        human_action: "The details give the reason. Decide whether the task should be tried again."
            .to_string(),
        summary: Some(
            "Orbit wanted to resume the run while it was still working, which is not possible."
                .to_string(),
        ),
    }
}

fn warn_applied_despite(run_id: &str, application: &FinalRecoveryApplication, error: &OrbitError) {
    tracing::warn!(
        target: "orbit.core.final_recovery",
        run_id,
        task_id = application.task_id.as_str(),
        error = %error,
        "final recovery bookkeeping failed after the task took the decision; the decision stands",
    );
}

/// The engine's view of the outcome a run's checkpoint recorded.
fn applied_from_checkpoint_outcome(
    outcome: FinalRecoveryCheckpointOutcome,
) -> FinalRecoveryApplied {
    match outcome {
        FinalRecoveryCheckpointOutcome::Resume => FinalRecoveryApplied::Resume,
        FinalRecoveryCheckpointOutcome::Settled { detail } => {
            FinalRecoveryApplied::Settled { outcome: detail }
        }
        FinalRecoveryCheckpointOutcome::Escalated { detail } => {
            FinalRecoveryApplied::Escalated { outcome: detail }
        }
    }
}

/// The engine's view of what the applier did.
///
/// A refusal because the task changed after the failure means a later
/// decision stands. The run's ordinary failure path still preserves its
/// work, so that refusal is an escalation. A refusal because the task is
/// already terminal settles the run: the failure activity must not run
/// over work final recovery will not reopen.
fn applied_from(outcome: FinalRecoveryOutcome) -> FinalRecoveryApplied {
    match outcome {
        FinalRecoveryOutcome::Resume { .. } => FinalRecoveryApplied::Resume,
        FinalRecoveryOutcome::Completed {
            status,
            evidence_commit,
        } => FinalRecoveryApplied::Settled {
            outcome: format!("completed to {status} on {evidence_commit}"),
        },
        FinalRecoveryOutcome::Rejected => FinalRecoveryApplied::Settled {
            outcome: "rejected".to_string(),
        },
        FinalRecoveryOutcome::Archived => FinalRecoveryApplied::Settled {
            outcome: "archived".to_string(),
        },
        FinalRecoveryOutcome::Requeued => FinalRecoveryApplied::Settled {
            outcome: "requeued to backlog".to_string(),
        },
        FinalRecoveryOutcome::Escalated { reason } => FinalRecoveryApplied::Escalated {
            outcome: match reason {
                Some(reason) => format!("blocked for a human: {reason}"),
                None => "blocked for a human".to_string(),
            },
        },
        FinalRecoveryOutcome::Refused { reason } => {
            let settles = reason.contains(TERMINAL_REFUSAL_MARK);
            let outcome = format!("refused: {reason}");
            if settles {
                FinalRecoveryApplied::Settled { outcome }
            } else {
                FinalRecoveryApplied::Escalated { outcome }
            }
        }
    }
}

/// The run's checkpoint, when it admitted this task and holds no other
/// decision.
///
/// A replay must not replace a different decision already recorded, including
/// a resume over a settlement that may already have touched the task. The same
/// decision, resume included, may be recorded again.
fn admitted_for<'a>(
    run_id: &str,
    application: &FinalRecoveryApplication,
    checkpoint: Option<&'a mut FinalRecoveryCheckpoint>,
) -> Result<&'a mut FinalRecoveryCheckpoint, OrbitError> {
    let checkpoint = checkpoint
        .filter(|checkpoint| checkpoint.task_id == application.task_id)
        .ok_or_else(|| {
            OrbitError::Execution(format!(
                "run '{run_id}' has no final recovery admitted for task '{}'",
                application.task_id
            ))
        })?;
    if let Some(recorded) = checkpoint
        .decision
        .as_ref()
        .filter(|recorded| **recorded != application.decision)
    {
        return Err(OrbitError::Execution(format!(
            "run '{run_id}' already recorded final recovery decision `{}`; refusing `{}`",
            recorded.kind(),
            application.decision.kind()
        )));
    }
    Ok(checkpoint)
}

/// Record the decision, and its outcome once known (`None` records the
/// intent alone, and never clears an outcome already recorded). A `resume`
/// also drops the step checkpoints it makes stale, so an interrupted rerun
/// resumes from there.
///
/// The admission named by `key` and any decision it already holds are checked
/// in the same transaction, so of two decisions arriving together one is
/// recorded and the other is refused with nothing stored.
fn record_decision(
    runtime: &Stored,
    run_id: &str,
    key: &FinalRecoveryKey,
    application: &FinalRecoveryApplication,
    applied: Option<&FinalRecoveryApplied>,
) -> Result<(), OrbitError> {
    let outcome = applied.map(|applied| match applied {
        FinalRecoveryApplied::Resume => FinalRecoveryCheckpointOutcome::Resume,
        FinalRecoveryApplied::Settled { outcome } => FinalRecoveryCheckpointOutcome::Settled {
            detail: outcome.clone(),
        },
        FinalRecoveryApplied::Escalated { outcome } => FinalRecoveryCheckpointOutcome::Escalated {
            detail: outcome.clone(),
        },
    });
    let update = runtime
        .stores()
        .jobs()
        .update_run_state(run_id, &mut |run_state, state| {
            if run_state.is_terminal() {
                return Err(terminal_run_error(run_id, run_state));
            }
            let checkpoint = admitted_for(run_id, application, state.final_recovery.as_mut())?;
            if checkpoint.key != *key {
                return Err(OrbitError::Execution(format!(
                    "run '{run_id}' replaced the final recovery admission this decision answers"
                )));
            }
            checkpoint.decision = Some(application.decision.clone());
            checkpoint.fault = application.fault.clone();
            if outcome.is_some() {
                checkpoint.outcome = outcome.clone();
            }
            checkpoint.repair_commit = application.repair_commit.clone();
            checkpoint.resume_context = application.resume_context.clone();
            if let Some(from) = application.resume_step_index {
                // Preserved steps keep host history evidence available to the
                // replay's exact candidate check. Validation and review never
                // belong there.
                state.rewind_for_final_recovery(from, &application.preserved_steps);
            }
            state.updated_at = Utc::now();
            Ok(())
        })?;
    if update != RunStateUpdate::Updated {
        return Err(OrbitError::Execution(format!(
            "run '{run_id}' has no persisted state to record its final recovery decision in"
        )));
    }
    Ok(())
}

fn skipped(reason: &str) -> FinalRecoveryAdmission {
    FinalRecoveryAdmission::Skipped {
        reason: reason.to_string(),
    }
}
