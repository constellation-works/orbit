//! Concluding a final recovery: deterministic, rate-limit, completion and provider outcomes.

use orbit_types::workflow::{
    FaultAttribution, FinalRecoveryDecision, FinalRecoveryRepairCommit, FinalRecoveryResume,
    RecoveryFault,
};

use super::admit::{Attempt, CheckoutSnapshot};
use crate::activity_job::job_executor::final_recovery::{decision, input, settlement, types};
use crate::activity_job::job_executor::{
    DispatchError, JobV2Step, MAX_RECOVERY_ERROR_MESSAGE_BYTES, Value, bounded_recovery_input,
    bounded_recovery_text, recovery, redacted_recovery_diagnostic,
};
use crate::context::retry_wait::fixed_wait;
use crate::context::{CompletionObservationAdmission, FinalRecoveryApplication};
use crate::executor::automation::vcs;

/// What the card says when a repair final recovery made was not admitted.
const REPAIR_REFUSED: &str = "Orbit repaired this run, but the repair was not accepted.";

/// How long the authenticated completion retry waits before it reads the
/// pull request again [ORB-17140].
const COMPLETION_OBSERVATION_RETRY_BACKOFF: std::time::Duration =
    std::time::Duration::from_secs(10);

/// The provider's answer to the failure, before the engine admits any resume.
pub(super) struct ProviderAnswer {
    decision: FinalRecoveryDecision,
    fault: FaultAttribution,
    /// The dispatched spec's resolved model [ORB-16768].
    model: Option<String>,
    /// A resume's evidence, held until its step and repair commit are admitted.
    repair_evidence: Option<Value>,
}

/// What the engine admitted of the provider's answer.
pub(super) struct RecoveryOutcome {
    decision: FinalRecoveryDecision,
    fault: FaultAttribution,
    /// The admitted top-level step to resume from, when the decision resumes.
    resume_index: Option<usize>,
    downgrade: Option<String>,
    repair_commit: Option<FinalRecoveryRepairCommit>,
}

/// Phase two: conclude the failures no agent should judge, or prepare the
/// provider's input. Returns the terminal verdict or the input outcome.
pub(super) fn deterministic_recovery(
    attempt: &Attempt<'_, '_>,
) -> Result<Result<Value, String>, types::FinalRecoveryVerdict> {
    if let Some(verdict) = conclude_infrastructure(attempt)
        .or_else(|| conclude_rate_limit(attempt))
        .or_else(|| conclude_completion_observation(attempt))
    {
        return Err(verdict);
    }
    provider_input(attempt)
}

/// A deterministic delivery step that lost only to a lock or a locked
/// store judged nothing about the candidate, and no agent can make the
/// holder let go. The host blocks the task on that condition; once the run
/// has stopped, a passing probe requeues it onto the same candidate
/// (`orbit task recheck-blocked --confirm` and the owner's clock tick).
/// A claimed leaf is left to its agent: its task is the owner's, which
/// settles the claim through its own recovery and never sees this class.
fn conclude_infrastructure(attempt: &Attempt<'_, '_>) -> Option<types::FinalRecoveryVerdict> {
    let step = attempt.step;
    let infra_failure = match attempt.error {
        DispatchError::DeterministicActionFailed { action, message } => {
            orbit_types::workflow::TransientInfrastructure::of_action_failure(action, message)
        }
        // A tag-instructions load surfaces an owner's host-config refusal as
        // a CLI invocation failure, not a delivery action; it still judged
        // nothing about the candidate.
        DispatchError::CliInvocationFailed(message) => {
            orbit_types::workflow::TransientInfrastructure::of_action_failure(&step.id, message)
                .filter(|class| {
                    *class == orbit_types::workflow::TransientInfrastructure::HostConfiguration
                })
        }
        _ => None,
    };
    let class = infra_failure.filter(|_| !attempt.claimed())?;
    let decision = FinalRecoveryDecision::Escalate {
        act: Some(orbit_types::workflow::FinalRecoveryAct::Reversible),
        diagnosis: format!(
            "step `{}` failed on transient infrastructure ({}): {}; the candidate was not \
             judged. Original error: {}",
            step.id,
            class.as_str(),
            class.describe(),
            bounded_recovery_text(
                "error",
                &attempt.ctx.run_id,
                attempt.error_message,
                4 * 1024
            ),
        ),
        human_action: "Nothing, unless it recurs: once this run has stopped and the \
                       condition clears, `orbit task recheck-blocked --confirm` (and the \
                       clock tick) requeue the task onto the candidate its failure handoff \
                       published. After the run stops, `orbit task requeue` does it at \
                       once."
            .into(),
        summary: None,
    };
    let fault = FaultAttribution::new(
        RecoveryFault::Infrastructure,
        format!(
            "run {} step `{}` failed on transient infrastructure ({})",
            attempt.ctx.run_id,
            step.id,
            class.as_str()
        ),
    );
    let application = FinalRecoveryApplication {
        infrastructure: Some(class),
        ..attempt.application(decision, fault)
    };
    Some(attempt.conclude(&application))
}

/// [ORB-25864] GitHub rate-limited the automation account's read. The
/// quota is shared by every pipeline on the host and resets within the
/// hour; no agent can outlast it, and the candidate was not judged. The
/// unchanged publication is requeued, not escalated: the next run's
/// completion waits for the reset within its own fresh budget. A claimed
/// leaf's task is its owner's, as above.
fn conclude_rate_limit(attempt: &Attempt<'_, '_>) -> Option<types::FinalRecoveryVerdict> {
    let rate_limited = match attempt.error {
        DispatchError::DeterministicActionFailed { action, message } => {
            orbit_types::workflow::is_github_rate_limit_failure(action, message)
        }
        _ => false,
    };
    if !rate_limited || attempt.claimed() {
        return None;
    }
    let step = attempt.step;
    let decision = FinalRecoveryDecision::Requeue {
        after: None,
        reason: format!(
            "provider-rate-limit: GitHub rate-limited a read of step `{}` before the \
             automation account's quota reset; requeue the unchanged publication, whose \
             next completion waits for the reset within its own budget",
            step.id
        ),
    };
    let fault = FaultAttribution::new(
        RecoveryFault::Infrastructure,
        format!(
            "run {} step `{}` was rate-limited by GitHub: {}",
            attempt.ctx.run_id,
            step.id,
            bounded_recovery_text(
                "error",
                &attempt.ctx.run_id,
                attempt.error_message,
                MAX_RECOVERY_ERROR_MESSAGE_BYTES,
            )
        ),
    );
    Some(attempt.conclude(&attempt.application(decision, fault)))
}

/// Read-only completion transport failures spend the same durable final
/// recovery budget, but need neither an agent nor a replacement candidate.
/// The single retry waits out a short outage first; the cumulative
/// completion deadline keeps counting through the wait.
fn conclude_completion_observation(
    attempt: &Attempt<'_, '_>,
) -> Option<types::FinalRecoveryVerdict> {
    if !attempt.completion_observation_unavailable() {
        return None;
    }
    let ctx = attempt.ctx;
    let step = attempt.step;
    let error_message = attempt.error_message;
    let authentication =
        ctx.host
            .completion_observation_admission(&ctx.run_id, &attempt.task_id, &step.id);
    let refusal = match authentication {
        Ok(CompletionObservationAdmission::Retry) => {
            fixed_wait(COMPLETION_OBSERVATION_RETRY_BACKOFF);
            let rationale =
                "transient-observation: authenticated unchanged publication; retry current completion observation"
                    .to_string();
            let application = FinalRecoveryApplication {
                resume_step_index: Some(attempt.step_index as u32),
                resume_context: Some(FinalRecoveryResume {
                    step_id: step.id.clone(),
                    failed_step_id: step.id.clone(),
                    rationale: rationale.clone(),
                    refusal: bounded_recovery_text(
                        "refusal",
                        &ctx.run_id,
                        error_message,
                        MAX_RECOVERY_ERROR_MESSAGE_BYTES,
                    ),
                    refused_output: Value::Null,
                }),
                ..attempt.application(
                    FinalRecoveryDecision::Resume {
                        step_id: step.id.clone(),
                        rationale,
                    },
                    FaultAttribution::new(
                        RecoveryFault::Infrastructure,
                        format!(
                            "run {} step `{}` could not observe completion of an unchanged, \
                             authenticated publication",
                            ctx.run_id, step.id
                        ),
                    ),
                )
            };
            return Some(settlement::conclude(
                attempt.job,
                ctx,
                step,
                attempt.activity,
                &application,
                Some(attempt.step_index),
                None,
            ));
        }
        Ok(CompletionObservationAdmission::PolicyChanged { reason }) => {
            // The ordinary bounded requeue preserves the publication and
            // admits a fresh run under current policy; no old gate is reused.
            let application = attempt.application(
                FinalRecoveryDecision::Requeue {
                    after: None,
                    reason: format!(
                        "policy-changed: {reason}; transient completion observation requires current-policy source repair"
                    ),
                },
                FaultAttribution::unknown(format!(
                    "run {} step `{}` could not observe completion and its policy changed \
                     since publication",
                    ctx.run_id, step.id
                )),
            );
            return Some(
                attempt
                    .conclude(&application)
                    .held_for_completion_observation(),
            );
        }
        Ok(CompletionObservationAdmission::Stopped { reason }) => {
            // The worker is gone, so the in-worker retry cannot run. Requeue
            // the unchanged publication under current policy. This is not a
            // candidate change and it does not ask for a manual inspect.
            let application = attempt.application(
                FinalRecoveryDecision::Requeue {
                    after: None,
                    reason: format!(
                        "stopped-run: {reason}; requeue the unchanged publication under current policy"
                    ),
                },
                FaultAttribution::unknown(format!(
                    "run {} step `{}` could not observe completion of an unchanged publication \
                     after the run stopped: {}",
                    ctx.run_id,
                    step.id,
                    bounded_recovery_text(
                        "error",
                        &ctx.run_id,
                        error_message,
                        MAX_RECOVERY_ERROR_MESSAGE_BYTES,
                    )
                )),
            );
            return Some(
                attempt
                    .conclude(&application)
                    .held_for_completion_observation(),
            );
        }
        Ok(CompletionObservationAdmission::Unavailable) => {
            "host has no authenticated completion prefix".to_string()
        }
        Err(error) => error.to_string(),
    };
    // A refusal must not reach an agent that can request the same stale
    // prefix again. Preserve the publication for explicit governed repair.
    // [ORB-27875] The escalation stays recorded and nothing is retried,
    // but a read-only observation that changed nothing on the forge ends
    // the run held, not failed, when the host applied the park.
    let application = attempt.application(
        FinalRecoveryDecision::Escalate {
            act: Some(orbit_types::workflow::FinalRecoveryAct::Reversible),
            diagnosis: format!(
                "unchanged completion reuse refused: candidate-changed: {refusal}. Inspect the \
                 publication and admit current-policy source repair when its evidence or inputs \
                 changed. Original error: {error_message}"
            ),
            human_action: "Look at the pull request and check that its change is still the right \
                           one."
                .into(),
            summary: Some(
                "The run could not follow its pull request to the end, and Orbit could not \
                 confirm that the published change is still the same."
                    .into(),
            ),
        },
        FaultAttribution::unknown(format!(
            "run {} step `{}` could not observe completion and reuse of its publication \
             was refused",
            ctx.run_id, step.id
        )),
    );
    Some(
        attempt
            .conclude(&application)
            .held_for_completion_observation(),
    )
}

/// The provider's input for a failure no deterministic case concluded, or the
/// reason it could not be built. A completion that spent its watch budget
/// concludes here instead.
fn provider_input(
    attempt: &Attempt<'_, '_>,
) -> Result<Result<Value, String>, types::FinalRecoveryVerdict> {
    let ctx = attempt.ctx;
    let step = attempt.step;
    match input::final_recovery_input(
        attempt.job,
        ctx,
        attempt.step_index,
        &attempt.task_id,
        &attempt.worktree,
        attempt.error_message,
    ) {
        Ok(input::FinalRecoveryInput::BaseRed(reason)) => {
            let fault = FaultAttribution::new(RecoveryFault::External, &reason);
            let application = attempt.application(
                FinalRecoveryDecision::Requeue {
                    reason,
                    after: Some(orbit_types::workflow::FinalRecoveryAfter::BaseGreen),
                },
                fault,
            );
            Err(attempt.conclude(&application))
        }
        Ok(input::FinalRecoveryInput::Wait(reason)) => {
            // Completion spent its watch budget. Preserve the publication and
            // use the existing bounded requeue, rather than starting another
            // watch or asking an agent to diagnose unconcluded checks.
            let application = attempt.application(
                FinalRecoveryDecision::Requeue {
                    reason,
                    after: None,
                },
                FaultAttribution::unknown(format!(
                    "run {} step `{}` spent its watch budget before the required checks \
                     concluded",
                    ctx.run_id, step.id
                )),
            );
            Err(attempt.conclude(&application))
        }
        Ok(input::FinalRecoveryInput::Ready(mut input)) => {
            if let Some(refusal) = &attempt.absorbed_refusal {
                input["absorbed_refusal"] = refusal.evidence();
            }
            Ok(Ok(input))
        }
        Err(error) => Ok(Err(error)),
    }
}

/// Phase three, dispatch: ask the provider and read its answer. A dispatch
/// that failed or a decision its parser refused escalates.
pub(super) fn provider_answer(
    attempt: &Attempt<'_, '_>,
    input: Result<Value, String>,
) -> ProviderAnswer {
    let step = attempt.step;
    let error_message = attempt.error_message;
    let dispatch = input.and_then(|input| {
        decision::dispatch_final_recovery(attempt.ctx, step, attempt.activity, &input)
    });
    match dispatch {
        Ok(dispatched) => {
            if let Some((first_error, correction_error, had_repair_evidence)) =
                dispatched.malformed_after_correction
            {
                let mut diagnosis = if had_repair_evidence {
                    format!(
                        "final recovery activity `{}` did not return a decision: invalid final \
                         recovery decision: {first_error}; after contract correction: \
                         {correction_error}; inspect the failed run and its final-recovery \
                         invocation",
                        attempt.activity.name
                    )
                } else {
                    format!(
                        "final recovery returned a malformed decision: {first_error}; after \
                         contract correction: {correction_error}"
                    )
                };
                append_original_failure(&mut diagnosis, step, error_message);
                let fault_evidence = if had_repair_evidence {
                    format!(
                        "final recovery activity `{}` for run {} returned no decision: \
                         {first_error}; after contract correction: {correction_error}",
                        attempt.activity.name, attempt.ctx.run_id
                    )
                } else {
                    format!(
                        "final recovery returned a malformed decision: {first_error}; after \
                         contract correction: {correction_error}"
                    )
                };
                return ProviderAnswer {
                    decision: FinalRecoveryDecision::Escalate {
                        act: Some(orbit_types::workflow::FinalRecoveryAct::Reversible),
                        diagnosis,
                        human_action: orbit_types::workflow::LOOK_AT_THE_RUN.to_string(),
                        summary: Some(
                            "The run stopped, and Orbit's own look at it gave no usable answer."
                                .to_string(),
                        ),
                    },
                    fault: FaultAttribution::unknown(fault_evidence).judged_by(dispatched.judge),
                    model: dispatched.model,
                    repair_evidence: None,
                };
            }
            let malformed = FinalRecoveryDecision::parse_attributed(&dispatched.payload).is_err();
            let (mut decision, fault) =
                FinalRecoveryDecision::from_attributed_output(Some(&dispatched.payload));
            // A malformed answer escalates, and nothing in it names what
            // failed. Carry the original failed step and its bounded,
            // redacted error next to the parser error, so the operator sees
            // both failures in one handoff. The decision stays an
            // escalation: the refused response authorizes nothing.
            if malformed && let FinalRecoveryDecision::Escalate { diagnosis, .. } = &mut decision {
                append_original_failure(diagnosis, step, error_message);
            }
            ProviderAnswer {
                decision,
                fault: fault.judged_by(dispatched.judge),
                model: dispatched.model,
                repair_evidence: dispatched.repair_evidence,
            }
        }
        // No usable answer reaches here: a dispatch that failed or a decision
        // refused by its parser. Like a malformed answer above, it names the
        // failed step, so the one escalation carries both failures.
        Err(message) => {
            let mut diagnosis = format!(
                "final recovery activity `{}` did not return a decision: {message}; inspect the \
                 failed run and its final-recovery invocation",
                attempt.activity.name
            );
            append_original_failure(&mut diagnosis, step, error_message);
            ProviderAnswer {
                decision: FinalRecoveryDecision::Escalate {
                    act: Some(orbit_types::workflow::FinalRecoveryAct::Reversible),
                    diagnosis,
                    human_action: orbit_types::workflow::LOOK_AT_THE_RUN.to_string(),
                    summary: Some(
                        "The run failed, and Orbit's own look at it ended without an answer."
                            .to_string(),
                    ),
                },
                fault: FaultAttribution::unknown(format!(
                    "final recovery activity `{}` for run {} returned no decision",
                    attempt.activity.name, attempt.ctx.run_id
                )),
                model: None,
                repair_evidence: None,
            }
        }
    }
}

/// Phase three, admission: admit the resume step, commit the repair, observe
/// it and write the delayed evidence. Any refusal escalates and drops the
/// resume.
pub(super) fn admit_provider_answer(
    attempt: &Attempt<'_, '_>,
    snapshot: &CheckoutSnapshot,
    answer: ProviderAnswer,
) -> RecoveryOutcome {
    let job = attempt.job;
    let ProviderAnswer {
        decision,
        fault,
        model,
        repair_evidence,
    } = answer;
    let (mut decision, mut resume_index, downgrade) =
        decision::admit_resume_step(job, attempt.step_index, decision);
    let commit_index = job.steps[1..=attempt.step_index]
        .iter()
        .position(|step| step.deterministic_action() == Some("git_commit"))
        .map(|index| index + 1);
    if resume_index.is_some()
        && let Some(index) = commit_index
        && let Err(refusal) = recovery::commit_final_recovery_repair(
            attempt.ctx,
            recovery::FinalRecoveryRepair {
                step: attempt.step,
                activity: attempt.activity,
                commit_step: &job.steps[index],
                task_id: &attempt.task_id,
                worktree: &attempt.worktree,
                source_before: snapshot.ownership(),
                recovery_model: model.as_deref(),
            },
        )
    {
        decision = refused_repair_escalation(attempt, &refusal);
        resume_index = None;
    }
    let repair_commit = resume_index.and_then(|_| {
        settlement::observe_repair_commit(
            &attempt.ctx.host.run_settings().execution.delivery,
            &attempt.worktree.workspace_path,
            snapshot.head.as_deref(),
        )
    });
    if repair_commit.is_some()
        && let Some(commit_index) = commit_index
    {
        // A repair is a new candidate. Even a request to resume settlement
        // must rerun commit, validation, admission and review first.
        let index = resume_index.unwrap_or(attempt.step_index).min(commit_index);
        if let FinalRecoveryDecision::Resume { step_id, .. } = &mut decision {
            *step_id = job.steps[index].id.clone();
        }
        resume_index = Some(index);
    }
    // Evidence is written only once its resume is admitted: the step and any
    // repair commit have passed their gates. A refused write escalates with the
    // failed step's diagnostic. The repair commit that was observed stays on the
    // record, since the candidate's HEAD has moved.
    if let Some(evidence) = repair_evidence
        && resume_index.is_some()
        && let Err(error) = decision::persist_repair_evidence(
            attempt.ctx,
            &attempt.task_id,
            &attempt.worktree.workspace_path,
            &evidence,
        )
    {
        let mut diagnosis = format!(
            "{error}; inspect the refused repair evidence and its candidate before resuming the run"
        );
        append_original_failure(&mut diagnosis, attempt.step, attempt.error_message);
        decision = FinalRecoveryDecision::Escalate {
            act: Some(orbit_types::workflow::FinalRecoveryAct::Reversible),
            diagnosis,
            human_action: orbit_types::workflow::LOOK_AT_THE_RUN.to_string(),
            summary: Some(REPAIR_REFUSED.to_string()),
        };
        resume_index = None;
    }
    RecoveryOutcome {
        decision,
        fault,
        resume_index,
        downgrade,
        repair_commit,
    }
}

/// The escalation for a repair its commit step refused, with the uncommitted
/// diff saved for the operator.
fn refused_repair_escalation(
    attempt: &Attempt<'_, '_>,
    refusal: &impl std::fmt::Display,
) -> FinalRecoveryDecision {
    let ctx = attempt.ctx;
    let artifact_name = if attempt.step.id == "landing_review" {
        format!("landing-recovery-uncommitted-{}.patch", ctx.run_id)
    } else {
        format!("recovery-uncommitted-{}.patch", ctx.run_id)
    };
    let saved_diff = match vcs::persist_uncommitted_diff_artifact(
        ctx.host,
        &attempt.task_id,
        std::path::Path::new(&attempt.worktree.workspace_path),
        &artifact_name,
    ) {
        Ok(Some(location)) => format!("; uncommitted diff saved to {location}"),
        Ok(None) => String::new(),
        Err(error) => format!("; failed to capture uncommitted diff: {error}"),
    };
    FinalRecoveryDecision::Escalate {
        act: Some(orbit_types::workflow::FinalRecoveryAct::Reversible),
        diagnosis: format!(
            "{refusal}{saved_diff}; inspect the refused repair and its candidate ownership before \
             resuming the run; original error before recovery: {}",
            attempt.error_message
        ),
        human_action: orbit_types::workflow::LOOK_AT_THE_RUN.to_string(),
        summary: Some(REPAIR_REFUSED.to_string()),
    }
}

/// Phase three, application: hand the admitted outcome to the host.
pub(super) fn conclude_outcome(
    attempt: &Attempt<'_, '_>,
    outcome: RecoveryOutcome,
) -> types::FinalRecoveryVerdict {
    let RecoveryOutcome {
        decision,
        fault,
        resume_index,
        downgrade,
        repair_commit,
    } = outcome;
    let ctx = attempt.ctx;
    let step = attempt.step;
    // The context names the admitted step, not the decision's text, which
    // admission matched after trimming. The resumed agent gets the same bounded
    // copies final recovery read: an unbounded diagnostic would make the
    // provider refuse the resumed turn before it starts [ORB-12467]. The full
    // error stays in the step record.
    let resume_context = match (&decision, resume_index) {
        (FinalRecoveryDecision::Resume { rationale, .. }, Some(index)) => {
            Some(FinalRecoveryResume {
                step_id: attempt.job.steps[index].id.clone(),
                failed_step_id: step.id.clone(),
                rationale: rationale.clone(),
                refusal: bounded_recovery_text(
                    "refusal",
                    &ctx.run_id,
                    attempt.error_message,
                    MAX_RECOVERY_ERROR_MESSAGE_BYTES,
                ),
                refused_output: bounded_recovery_input(
                    &ctx.run_id,
                    input::refused_step_output(ctx, step),
                ),
            })
        }
        _ => None,
    };
    let preserved_steps = if resume_index.is_some() && repair_commit.is_none() {
        decision::preserved_publication_steps(attempt.job, ctx, &attempt.task_id, &attempt.worktree)
    } else {
        Vec::new()
    };
    let requeued = matches!(decision, FinalRecoveryDecision::Requeue { .. });
    let application = FinalRecoveryApplication {
        resume_step_index: resume_index.map(|index| index as u32),
        preserved_steps,
        repair_commit,
        resume_context,
        ..attempt.application(decision, fault)
    };
    let verdict = settlement::conclude(
        attempt.job,
        ctx,
        step,
        attempt.activity,
        &application,
        resume_index,
        downgrade.as_deref(),
    );
    // A recovery agent cannot be dispatched for a completion observation
    // (the deterministic phase intercepts it), but a requeue decided on this
    // path for one holds the same way.
    if attempt.completion_observation_unavailable() && requeued {
        verdict.held_for_completion_observation()
    } else {
        verdict
    }
}

/// Name the failed step and its bounded, redacted original failure in an
/// escalation that could not use the agent's answer [ORB-27944]. The host
/// receives one escalation carrying the refusal and the failure it answered.
fn append_original_failure(diagnosis: &mut String, step: &JobV2Step, error_message: &str) {
    diagnosis.push_str(&format!(
        "; the original failure was step `{}`: {}",
        step.id,
        redacted_recovery_diagnostic(error_message)
    ));
}
