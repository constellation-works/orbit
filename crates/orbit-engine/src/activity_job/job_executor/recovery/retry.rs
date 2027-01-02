//! Recovery admission and the post-recovery retry loop.

use orbit_types::workflow::AgentBlocker;
use orbit_types::workflow::{
    PR_CONFLICT_RECOVERY_ACTIVITY, STEP_FAILURE_RECOVERY_ACTIVITY, is_claimed_run,
};

use super::commit::commit_recovery_repair_for_retry;
use super::decision::{PendingRecoveryAttempt, RecoveryAdmission, attempt_recovery_activity};
use super::input::bind_recovery_context;
use super::*;
use crate::executor::automation::vcs::RecoveryCommitRefusal;

/// Most `pr_conflict_recovery` rounds one failing step gets [ORB-14332].
///
/// A rebase stops once per conflicting commit it replays, and a delivery
/// candidate carries its implementation commit plus at most one reviewer
/// commit per review round (before-PR review and two completion re-reviews).
/// Each round resolves one stop; a retry that stops yet again past this
/// bound fails the step like any other failed post-recovery attempt.
const MAX_CONFLICT_RECOVERY_ROUNDS: u32 = 4;

/// The failure that sends a step into recovery.
///
/// [DANI-10438] A CLI agent that finishes and declares `status: "failed"` in
/// its envelope reaches the executor as `Ok(StepOutcome { success: false })`,
/// not as an `Err` — and that is the case a recovery leaf exists for (red
/// gate, transient tooling, flaky test). Recovery is keyed on this enum so both
/// shapes take the same path; only the returned-unrecovered value differs.
pub(in crate::activity_job::job_executor) enum StepFailure {
    Error(DispatchError),
    Outcome(StepOutcome),
}

impl StepFailure {
    /// The diagnostic handed to the recovery activity and kept on the terminal
    /// error [ORB-10449].
    pub(super) fn diagnostic(&self) -> String {
        match self {
            Self::Error(error) => error.to_string(),
            Self::Outcome(outcome) => outcome
                .message
                .clone()
                .unwrap_or_else(|| "step completed with success=false".to_string()),
        }
    }

    /// The typed step-failure code parsed once at ingestion, when the
    /// failure declared one.
    pub(super) fn failure_code(&self) -> Option<orbit_types::workflow::StepFailureCode> {
        match self {
            Self::Error(error) => error.step_failure_code(),
            Self::Outcome(outcome) => outcome.failure_code.clone(),
        }
    }

    /// Hand the original failure back unchanged when recovery is absent,
    /// refused, or fails.
    fn into_result(self) -> Result<StepOutcome, DispatchError> {
        match self {
            Self::Error(error) => Err(error),
            Self::Outcome(outcome) => Ok(outcome),
        }
    }

    /// [ORB-14268] Fail the step as the blocker its recovery declared. The
    /// marker leads the message, so final recovery skips it and the failure
    /// handoff blocks the task with the kind, as for an implementer blocker
    /// (or holds it in the backlog, for an upgrade refusal).
    fn into_blocked(self, blocker: &AgentBlocker) -> Result<StepOutcome, DispatchError> {
        let message = format!(
            "{}\noriginal error before recovery: {}",
            blocker.step_failure_message(),
            self.diagnostic()
        );
        match self {
            Self::Error(_) => Err(DispatchError::JobExecution(message)),
            Self::Outcome(outcome) => Ok(StepOutcome {
                success: false,
                output: outcome.output,
                message: Some(message),
                failure_code: outcome.failure_code,
            }),
        }
    }

    /// [ORB-14822] Fail the step without its retry: the host refused to
    /// commit the repair recovery left, and nothing was committed.
    fn into_refused_repair(
        self,
        refusal: &RecoveryCommitRefusal,
    ) -> Result<StepOutcome, DispatchError> {
        let message = format!(
            "{refusal}; original error before recovery: {}",
            self.diagnostic()
        );
        match self {
            Self::Error(_) => Err(DispatchError::JobExecution(message)),
            Self::Outcome(outcome) => Ok(StepOutcome {
                success: false,
                output: outcome.output,
                message: Some(message),
                failure_code: outcome.failure_code,
            }),
        }
    }
}

/// How the post-recovery attempt of a failed step ended.
enum PostRecovery {
    /// Recovered, or failed for good with the original diagnostic attached.
    Settled(Result<StepOutcome, DispatchError>),
    /// The retry stopped on a different typed rebase conflict, or handed
    /// over a newly admitted `--auto-fix` check repair, and a further
    /// recovery round is admitted.
    RecoverAgain(DispatchError),
}

pub(in crate::activity_job::job_executor) fn recover_or_return_original(
    step: &JobV2Step,
    ctx: &ExecCtx<'_>,
    failure: StepFailure,
    attempt: u32,
    max_attempts: u32,
    settles_quota: bool,
) -> Result<StepOutcome, DispatchError> {
    // An admitted `--auto-fix` check repair carries hosted job logs as its
    // evidence, which may quote any unrepairable marker; only its own
    // marker decides it.
    let diagnostic = failure.diagnostic();
    let check_repair = orbit_types::workflow::is_pr_auto_fix_check_repair(&diagnostic);
    // No class in the one unrepairable table can be repaired by an agent:
    // it cannot make a provider usable, give its selected model capacity
    // or its account usage, get past its content policy, install a tool
    // required validation could not find, reach a claimed task's owner,
    // record the owner approval the step waits on, fix a required command
    // the base itself fails, clear a blocker already declared, or run
    // `orbit` while an upgrade refuses the step's agents. Preserve the
    // marker for claimed-leaf settlement.
    if !check_repair
        && super::unrepairable_failure(failure.failure_code().as_ref(), Some(&diagnostic)).is_some()
    {
        return failure.into_result();
    }
    let Some(declared) = recovery_activity_for_step(step, ctx) else {
        // The watcher writes this handoff only after admitting an in-budget
        // repair. A step and job with no declared recovery cannot run it, so
        // the run holds here just as it does for a declared conflict leaf
        // with no `step_failure_recovery` below.
        if check_repair {
            return hold_absent_check_repair(failure);
        }
        return failure.into_result();
    };

    // Each conflict recovery round resolves one stop of the rebase. A retry
    // that stops on a later commit of that rebase, or on a base that moved
    // again, is a new typed conflict for the next round, up to the bound. A
    // retry reporting the very conflict just recovered made no progress, so
    // another round would only repeat it. An `--auto-fix` check repair the
    // completion watcher admitted for a new head is a further round under
    // the same bound; the watcher's durable ledger admits each one.
    let original = failure.diagnostic();
    let mut failure = failure;
    let mut round = 1;
    loop {
        ctx.ensure_run_not_terminal()?;
        let check_repair =
            orbit_types::workflow::is_pr_auto_fix_check_repair(&failure.diagnostic());
        let recovery = match check_repair_route(&declared, ctx, check_repair) {
            Some(recovery) => recovery,
            // The watcher writes this handoff only after admitting an
            // in-budget repair. A job with no `step_failure_recovery` cannot
            // run it, so the run holds instead of recording the handoff as
            // the terminal step failure. The watcher's exhausted-budget stop
            // is not this handoff and still fails on the ordinary path.
            None if check_repair => return hold_absent_check_repair(failure),
            None => return failure.into_result(),
        };
        enum RetryPlan {
            NoCommit,
            Commit {
                recovery_model: Option<String>,
                bound: Value,
            },
        }
        let emit_audit = |audit: Option<PendingRecoveryAttempt>| {
            if let Some(audit) = audit {
                audit.emit(ctx);
            }
        };
        let check_repair_step = check_repair && recovery.name == STEP_FAILURE_RECOVERY_ACTIVITY;
        let (admission, mut pending_audit) =
            attempt_recovery_activity(step, ctx, &recovery, &failure, attempt, max_attempts);
        let retry_plan = match admission {
            RecoveryAdmission::Retry(recovery_model) if check_repair_step => {
                let mut bound = Value::Object(serde_json::Map::new());
                let check = bind_recovery_context(step, ctx, &mut bound)
                    .map_err(|error| RecoveryCommitRefusal::Uncommittable(error.to_string()))
                    .and_then(|()| {
                        super::check_scope::bind(ctx, step, &failure.diagnostic(), &mut bound)
                    });
                match check {
                    Ok(super::check_scope::CheckScopeBind::NoEdit) => {
                        emit_audit(pending_audit.take());
                        RetryPlan::NoCommit
                    }
                    Ok(super::check_scope::CheckScopeBind::Bound) => RetryPlan::Commit {
                        recovery_model,
                        bound,
                    },
                    Err(refusal) => {
                        if let Some(mut audit) = pending_audit.take() {
                            audit.refuse_retry(&refusal);
                            audit.emit(ctx);
                        }
                        return failure.into_refused_repair(&refusal);
                    }
                }
            }
            RecoveryAdmission::Retry(recovery_model) => {
                if recovery.name == STEP_FAILURE_RECOVERY_ACTIVITY {
                    let mut bound = Value::Object(serde_json::Map::new());
                    if let Err(error) = bind_recovery_context(step, ctx, &mut bound) {
                        let refusal = RecoveryCommitRefusal::Uncommittable(error.to_string());
                        if let Some(mut audit) = pending_audit.take() {
                            audit.refuse_retry(&refusal);
                            audit.emit(ctx);
                        }
                        return failure.into_refused_repair(&refusal);
                    }
                    RetryPlan::Commit {
                        recovery_model,
                        bound,
                    }
                } else {
                    RetryPlan::NoCommit
                }
            }
            // A check repair that made no edit and wrote no scope record may
            // have written `not_recovered` or omitted the decision file. Record
            // the unchanged head and retry completion once so the watcher can
            // rerun the failed checks instead of holding prematurely.
            RecoveryAdmission::Original {
                no_edit_eligible: true,
            } if check_repair_step => {
                let mut bound = Value::Object(serde_json::Map::new());
                let recorded = bind_recovery_context(step, ctx, &mut bound)
                    .map_err(|error| RecoveryCommitRefusal::Uncommittable(error.to_string()))
                    .and_then(|()| {
                        super::check_scope::bind_no_edit_only(
                            ctx,
                            step,
                            &failure.diagnostic(),
                            &bound,
                        )
                    });
                match recorded {
                    Ok(true) => {
                        if let Some(mut audit) = pending_audit.take() {
                            audit.admit_no_edit_retry();
                            audit.emit(ctx);
                        }
                        RetryPlan::NoCommit
                    }
                    Ok(false) => {
                        emit_audit(pending_audit.take());
                        return hold_unrepaired_check_repair(failure);
                    }
                    Err(ref refusal) => {
                        emit_audit(pending_audit.take());
                        return failure.into_refused_repair(refusal);
                    }
                }
            }
            // The watcher admitted this in-budget repair and the recovery ran,
            // but it did not repair the head or admit a retry. Recording the
            // handoff as the terminal step failure would fail a run still
            // inside its repair budget, so it holds instead.
            RecoveryAdmission::Original { .. } if check_repair => {
                emit_audit(pending_audit.take());
                return hold_unrepaired_check_repair(failure);
            }
            RecoveryAdmission::Original { .. } => {
                emit_audit(pending_audit.take());
                return failure.into_result();
            }
            RecoveryAdmission::Blocked(blocker) => {
                emit_audit(pending_audit.take());
                return failure.into_blocked(&blocker);
            }
            RecoveryAdmission::Held(error) => {
                emit_audit(pending_audit.take());
                if matches!(error, DispatchError::ClaimedPrimaryCheckoutMoved { .. })
                    && matches!(
                        &failure,
                        StepFailure::Error(DispatchError::WorktreeIntegrity { .. })
                    )
                {
                    return failure.into_result();
                }
                return Err(error);
            }
        };
        // [ORB-14822] The agent cannot commit its repair; the host does,
        // and the retry below runs on that commit.
        ctx.ensure_run_not_terminal()?;
        if let RetryPlan::Commit {
            recovery_model,
            bound,
        } = retry_plan
        {
            // A reviewed head's check repair is re-reviewed before
            // the completion step publishes it.
            let review_follows = check_repair
                && bound
                    .pointer("/failed_step_input/re_review_on_conflict")
                    .and_then(Value::as_bool)
                    == Some(true);
            if let Err(refusal) = commit_recovery_repair_for_retry(
                step,
                ctx,
                &recovery,
                &bound,
                review_follows,
                recovery_model.as_deref(),
            ) {
                if let Some(mut audit) = pending_audit.take() {
                    audit.refuse_retry(&refusal);
                    audit.emit(ctx);
                }
                return failure.into_refused_repair(&refusal);
            }
        }
        emit_audit(pending_audit.take());
        ctx.ensure_run_not_terminal()?;
        let rounds_left = round < MAX_CONFLICT_RECOVERY_ROUNDS;
        let recovered_conflict = (declared.name == PR_CONFLICT_RECOVERY_ACTIVITY && rounds_left)
            .then(|| failure.diagnostic());
        match post_recovery_attempt(
            step,
            ctx,
            &recovery,
            &original,
            recovered_conflict,
            rounds_left,
            settles_quota,
        ) {
            PostRecovery::RecoverAgain(next) => {
                failure = StepFailure::Error(next);
                round += 1;
            }
            PostRecovery::Settled(Err(DispatchError::ClaimedPrimaryCheckoutMoved { .. }))
                if matches!(
                    &failure,
                    StepFailure::Error(DispatchError::WorktreeIntegrity { .. })
                ) =>
            {
                return failure.into_result();
            }
            PostRecovery::Settled(result) => return result,
        }
    }
}

/// The recovery a failure goes to. An `--auto-fix` check repair, which the
/// conflict leaf cannot address, goes to the job's `step_failure_recovery`.
/// A job without one routes it nowhere; the caller holds that handoff.
fn check_repair_route(
    declared: &ResolvedRecoveryActivity,
    ctx: &ExecCtx<'_>,
    check_repair: bool,
) -> Option<ResolvedRecoveryActivity> {
    if check_repair && declared.name == PR_CONFLICT_RECOVERY_ACTIVITY {
        return ctx.check_repair_activity.clone();
    }
    Some(declared.clone())
}

/// Hold an admitted check repair the job cannot route.
///
/// The original handoff stays in the message, including its attempt counter,
/// so a reader can see the repair was still inside its budget.
fn hold_absent_check_repair(failure: StepFailure) -> Result<StepOutcome, DispatchError> {
    let diagnostic = failure.diagnostic();
    Err(DispatchError::DeliveryRefused {
        cause: None,
        action: check_repair_hold_action(&failure),
        refusal: orbit_types::workflow::DeliveryRefusal::CheckRepairActivityAbsent,
        message: format!(
            "admitted check repair has no step_failure_recovery on this job; the run holds \
             and no repair agent runs. The admission remains recorded and spends one repair \
             attempt. Because this held run is terminal, configuring step_failure_recovery and \
             starting a new authorized delivery run on the same head admits another repair \
             attempt while per-PR budget remains, or repair and publish a new head, then start \
             a new delivery attempt. Exhausting the per-PR budget fails the run. {diagnostic}"
        ),
    })
}

/// Hold an admitted check repair whose recovery ran and did not repair.
///
/// The recovery activity returned an unsuccessful outcome (or its decision
/// admitted no retry), so the head is unrepaired. The admission stays recorded
/// as a dispatched repair for the head and the run is still inside its budget;
/// the original handoff, with its attempt counter, stays in the message.
fn hold_unrepaired_check_repair(failure: StepFailure) -> Result<StepOutcome, DispatchError> {
    let diagnostic = failure.diagnostic();
    let held_cause = orbit_types::workflow::HeldStepCause::UnrepairedCheckRepair;
    Err(DispatchError::DeliveryRefused {
        cause: Some(held_cause),
        action: check_repair_hold_action(&failure),
        refusal: orbit_types::workflow::DeliveryRefusal::RepairDispatched,
        message: format!(
            "admitted check repair ran step_failure_recovery and it did not repair the head; \
             the run holds. The admission remains recorded and spends one repair attempt. \
             Inspect the recovery attempt; because this held run is terminal, starting a new \
             authorized delivery run on the same head admits another repair attempt while \
             per-PR budget remains, or repair and publish a new head, then start a new delivery \
             attempt. Exhausting the per-PR budget fails the run. {diagnostic}"
        ),
    })
}

fn check_repair_hold_action(failure: &StepFailure) -> String {
    match failure {
        StepFailure::Error(DispatchError::DeterministicActionFailed { action, .. }) => {
            action.clone()
        }
        _ => "pr_complete".to_string(),
    }
}

fn post_recovery_attempt(
    step: &JobV2Step,
    ctx: &ExecCtx<'_>,
    recovery: &ResolvedRecoveryActivity,
    original: &str,
    recovered_conflict: Option<String>,
    rounds_left: bool,
    settles_quota: bool,
) -> PostRecovery {
    let reattempt = run_step_body(step, ctx);
    let (outcome, error_message) = match &reattempt {
        Ok(outcome) if outcome.success => ("success", None),
        Ok(outcome) => (
            "failed",
            Some(
                outcome
                    .message
                    .clone()
                    .unwrap_or_else(|| "step completed with success=false".to_string()),
            ),
        ),
        // [ORB-14668] The recovery worked: the base already held the
        // candidate, which final recovery settles.
        Err(error @ DispatchError::CandidateAbsorbed { .. }) => {
            ("absorbed", Some(error.to_string()))
        }
        // A typed stop the retry met is attributed as the stop it is, as a
        // direct one is on `step.finished`.
        Err(DispatchError::ReviewEvidenceHold(_) | DispatchError::DeliveryRefused { .. }) => {
            ("held", None)
        }
        Err(error @ DispatchError::ClaimedPrimaryCheckoutMoved { .. }) => {
            ("held", Some(error.to_string()))
        }
        // Only an owner-local top-level step settles this refusal as a hold.
        // Nested steps can be masked by their join and are audited as errors.
        Err(error @ DispatchError::PrOpenGraphqlQuota { .. })
            if settles_quota && !is_claimed_run(&ctx.input) =>
        {
            ("held", Some(error.to_string()))
        }
        Err(error @ DispatchError::ChildRunCancelled { .. }) => {
            ("cancelled", Some(error.to_string()))
        }
        Err(error) => ("error", Some(error.to_string())),
    };
    let error_message = error_message.map(|message| redacted_recovery_diagnostic(&message));
    emit_job_event_lossy(
        &ctx.audit,
        ctx.task_id(),
        V2AuditEventKind::StepPostRecoveryAttempt {
            step_id: step.id.clone(),
            recovery_activity: recovery.name.clone(),
            outcome: outcome.to_string(),
            error_message: error_message.clone(),
            output: reattempt.as_ref().ok().map(|outcome| {
                bounded_recovery_input(
                    &ctx.run_id,
                    orbit_common::security::redaction::redact_all_json(outcome.output.clone()),
                )
            }),
        },
    );

    match reattempt {
        Ok(outcome) if outcome.success => PostRecovery::Settled(Ok(outcome)),
        Err(conflict @ DispatchError::RecoverableVcsConflict(_))
            if recovered_conflict
                .as_deref()
                .is_some_and(|recovered| recovered != conflict.to_string()) =>
        {
            PostRecovery::RecoverAgain(conflict)
        }
        Err(handoff)
            if rounds_left
                && orbit_types::workflow::is_pr_auto_fix_check_repair(&handoff.to_string()) =>
        {
            PostRecovery::RecoverAgain(handoff)
        }
        Err(error @ DispatchError::RunTerminal { .. }) => PostRecovery::Settled(Err(error)),
        Err(DispatchError::DeliveryRefused {
            cause,
            action,
            refusal,
            message,
        }) => PostRecovery::Settled(Err(DispatchError::DeliveryRefused {
            cause,
            action,
            refusal,
            message: format!("{message}; original error before recovery: {original}"),
        })),
        Err(hold @ DispatchError::ForgeUnavailableHold(_)) => PostRecovery::Settled(Err(hold)),
        // [ORB-14313] A settled review awaiting named evidence holds the run
        // whether the first attempt or the retry after recovery reached it:
        // neither final recovery nor the failure handoff may run for it.
        Err(
            hold @ (DispatchError::ReviewEvidenceHold(_)
            | DispatchError::ClaimedPrimaryCheckoutMoved { .. }),
        ) => PostRecovery::Settled(Err(hold)),
        // [ORB-15202] Nor for a child the retry found cancelled: an
        // operator's cancel is not a parent failure. The original error
        // stays on the message for diagnosis.
        Err(DispatchError::ChildRunCancelled { message }) => {
            PostRecovery::Settled(Err(DispatchError::ChildRunCancelled {
                message: format!("{message}; original error before recovery: {original}"),
            }))
        }
        // [ORB-23470] A post-recovery owner-route failure keeps its typed
        // variant, as an initial one does: final recovery must skip it and
        // core must classify a claimed leaf as `owner_route`, not as a
        // candidate failure. The original diagnostic stays on the message.
        Err(DispatchError::OwnerRouteUnavailable { action, message }) => {
            PostRecovery::Settled(Err(DispatchError::OwnerRouteUnavailable {
                action,
                message: format!("{message}; original error before recovery: {original}"),
            }))
        }
        // A typed setup failure keeps its facts, as an initial one does: the
        // step records them for the drain hold, and final recovery reads the
        // payload fault. The original diagnostic stays on the message.
        Err(DispatchError::WorktreeSetupFailed {
            action,
            message,
            before_admission,
            unreadable_task_id,
            payload_fault,
        }) => PostRecovery::Settled(Err(DispatchError::WorktreeSetupFailed {
            action,
            message: format!("{message}; original error before recovery: {original}"),
            before_admission,
            unreadable_task_id,
            payload_fault,
        })),
        // [ORB-27443] A transient forge read the post-recovery `pr_complete`
        // met keeps its typed variant, as an initial one does: `execute` and
        // final recovery hold it as `ForgeObservationUnavailable` instead of
        // failing the run. The original diagnostic stays on the message.
        Err(DispatchError::CompletionObservationUnavailable { action, message }) => {
            PostRecovery::Settled(Err(DispatchError::CompletionObservationUnavailable {
                action,
                message: format!(
                    "post-recovery attempt {outcome}: {message}; original error before recovery: {original}"
                ),
            }))
        }
        // Keep the typed quota hold so `execute` can persist the refusal and
        // stop the run instead of turning an unsent merge into a failure.
        Err(DispatchError::CompletionCoreQuota { hold, message }) => {
            PostRecovery::Settled(Err(DispatchError::CompletionCoreQuota {
                hold,
                message: format!(
                    "post-recovery attempt {outcome}: {message}; original error before recovery: {original}"
                ),
            }))
        }
        // Keep the typed quota refusal so `execute` holds the run until the
        // quota resets. A claimed leaf keeps the ordinary failure below.
        Err(DispatchError::PrOpenGraphqlQuota {
            reset_epoch_seconds,
            delivery_task_ids,
            resource,
            message,
        }) if !is_claimed_run(&ctx.input) => {
            PostRecovery::Settled(Err(DispatchError::PrOpenGraphqlQuota {
                reset_epoch_seconds,
                delivery_task_ids,
                resource,
                message: format!(
                    "post-recovery attempt {outcome}: {message}; original error before recovery: {original}"
                ),
            }))
        }
        // The unsuccessful-outcome form of the same failure: keep the
        // outcome shape (and its typed code) so `execute` records
        // `owner_route_unavailable` instead of a code-less `JobExecution`.
        Ok(failed)
            if failed
                .failure_code
                .as_ref()
                .is_some_and(|code| code.is_owner_route_unavailable()) =>
        {
            PostRecovery::Settled(Ok(StepOutcome {
                success: false,
                output: failed.output,
                message: Some(format!(
                    "post-recovery attempt {outcome}: {}; original error before recovery: {original}",
                    error_message.unwrap_or_else(|| "no diagnostic".to_string()),
                )),
                failure_code: failed.failure_code,
            }))
        }
        Err(DispatchError::CandidateAbsorbed { candidate, .. }) => {
            PostRecovery::Settled(Err(DispatchError::CandidateAbsorbed {
                candidate,
                message: format!(
                    "job executor: post-recovery attempt {outcome}: {}; original error before recovery: {original}",
                    error_message.unwrap_or_else(|| "no diagnostic".to_string()),
                ),
            }))
        }
        Ok(_) | Err(_) => PostRecovery::Settled(Err(DispatchError::JobExecution(format!(
            "post-recovery attempt {outcome}: {}; original error before recovery: {original}",
            error_message.unwrap_or_else(|| "no diagnostic".to_string()),
        )))),
    }
}

fn recovery_activity_for_step(
    step: &JobV2Step,
    ctx: &ExecCtx<'_>,
) -> Option<ResolvedRecoveryActivity> {
    match (
        step.recovery_activity.as_ref(),
        step.resolved_recovery_activity.as_ref(),
    ) {
        (Some(name), Some(activity)) => Some(ResolvedRecoveryActivity {
            name: name.clone(),
            spec: activity.spec.clone(),
        }),
        (Some(_), None) => None,
        _ => ctx.recovery_activity.clone(),
    }
}
