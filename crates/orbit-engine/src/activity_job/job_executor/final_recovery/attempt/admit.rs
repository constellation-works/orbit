//! Admitting a failure for final recovery: the attempt, its checkout snapshot and skip reasons.

use orbit_common::ArtifactPayloadFault;
use orbit_types::workflow::{
    FaultAttribution, FinalRecoveryDecision, RunCompletion, SYNC_BASE_STEP_ID, WORKTREE_STEP_ID,
    is_claimed_run, run_completion,
};

use super::conclude::{
    admit_provider_answer, conclude_outcome, deterministic_recovery, provider_answer,
};
use crate::activity_job::job_executor::final_recovery::{input, settlement, types};
use crate::activity_job::job_executor::{
    DispatchError, ExecCtx, JobV2, JobV2Step, ResolvedRecoveryActivity, UnrepairableFailure,
    unrepairable_failure,
};
use crate::context::{
    FinalRecoveryAdmission, FinalRecoveryAdmissionRequest, FinalRecoveryApplication,
};
use crate::executor::automation::vcs::candidate::absorbed::{
    AbsorbedRefusal, verify_absorbed_candidate,
};
use crate::executor::automation::vcs::git::git_output;

/// A failure admitted for final recovery: what the phases below read.
pub(super) struct Attempt<'a, 'c> {
    pub(super) job: &'a JobV2,
    pub(super) ctx: &'a ExecCtx<'c>,
    pub(super) step_index: usize,
    pub(super) step: &'a JobV2Step,
    pub(super) activity: &'a ResolvedRecoveryActivity,
    pub(super) error: &'a DispatchError,
    pub(super) error_message: &'a str,
    pub(super) task_id: String,
    pub(super) worktree: types::RunWorktree,
    /// Why an absorbed candidate was not settled without an agent.
    pub(super) absorbed_refusal: Option<AbsorbedRefusal>,
}

impl Attempt<'_, '_> {
    /// An application of `decision` that resumes nothing: the starting point
    /// every deterministic conclusion and the provider path build on.
    pub(super) fn application(
        &self,
        decision: FinalRecoveryDecision,
        fault: FaultAttribution,
    ) -> FinalRecoveryApplication {
        FinalRecoveryApplication {
            task_id: self.task_id.clone(),
            failed_step_id: self.step.id.clone(),
            decision,
            fault,
            resume_step_index: None,
            preserved_steps: Vec::new(),
            repair_commit: None,
            resume_context: None,
            workspace_path: self.worktree.workspace_path.clone().into(),
            completion_done: run_completion(&self.ctx.input) == Some(RunCompletion::Done),
            infrastructure: None,
            completion_observation: self.completion_observation_unavailable(),
        }
    }

    /// Hand a resume-free `application` to the host.
    pub(super) fn conclude(
        &self,
        application: &FinalRecoveryApplication,
    ) -> types::FinalRecoveryVerdict {
        settlement::conclude(
            self.job,
            self.ctx,
            self.step,
            self.activity,
            application,
            None,
            None,
        )
    }

    pub(super) fn claimed(&self) -> bool {
        is_claimed_run(&self.ctx.input)
    }

    pub(super) fn completion_observation_unavailable(&self) -> bool {
        matches!(
            self.error,
            DispatchError::CompletionObservationUnavailable { .. }
        )
    }
}

/// The checkout the recovery agent starts from.
///
/// These observations belong to the engine, not the activity's response. A
/// worktree without a resolvable HEAD may still settle a task, but cannot
/// authorize a moved HEAD in a later commit step.
pub(super) struct CheckoutSnapshot {
    pub(super) head: Option<String>,
    pub(super) root: Option<std::path::PathBuf>,
    pub(super) branch: Option<String>,
}

impl CheckoutSnapshot {
    fn observe(ctx: &ExecCtx<'_>, workspace_path: &str) -> Self {
        let workspace = std::path::Path::new(workspace_path);
        Self {
            head: git_output(
                &ctx.host.run_settings().execution.delivery,
                workspace,
                &["rev-parse", "--verify", "HEAD^{commit}"],
            )
            .ok(),
            root: workspace.canonicalize().ok(),
            branch: git_output(
                &ctx.host.run_settings().execution.delivery,
                workspace,
                &["symbolic-ref", "--quiet", "HEAD"],
            )
            .ok(),
        }
    }

    /// The root, HEAD and branch together, only when all three were observed.
    pub(super) fn ownership(&self) -> Option<(&std::path::Path, &str, &str)> {
        self.root
            .as_deref()
            .zip(self.head.as_deref())
            .zip(self.branch.as_deref())
            .map(|((root, head), branch)| (root, head, branch))
    }
}

/// Run the job's final recovery for the failure of top-level step
/// `step_index`, at most once per run. `budget` is the executor's own guard;
/// it is spent as soon as the host is asked, whatever it answers.
pub(in crate::activity_job::job_executor) fn attempt_final_recovery(
    job: &JobV2,
    ctx: &ExecCtx<'_>,
    step_index: usize,
    error: &DispatchError,
    failure_code: Option<&orbit_types::workflow::StepFailureCode>,
    budget: &mut types::FinalRecoveryBudget,
) -> types::FinalRecoveryVerdict {
    let error_text = error.to_string();
    let attempt = match admit_attempt(
        job,
        ctx,
        step_index,
        error,
        &error_text,
        failure_code,
        budget,
    ) {
        Ok(attempt) => attempt,
        Err(verdict) => return verdict,
    };
    let recovery_input = match deterministic_recovery(&attempt) {
        Ok(input) => input,
        Err(verdict) => return verdict,
    };
    let snapshot = CheckoutSnapshot::observe(ctx, &attempt.worktree.workspace_path);
    let answer = provider_answer(&attempt, recovery_input);
    if ctx.terminal_run_state().ok().flatten().is_some() {
        return types::FinalRecoveryVerdict::Settled;
    }
    let outcome = admit_provider_answer(&attempt, &snapshot, answer);
    conclude_outcome(&attempt, outcome)
}

fn skip(
    ctx: &ExecCtx<'_>,
    step: &JobV2Step,
    activity: &ResolvedRecoveryActivity,
    reason: &str,
) -> types::FinalRecoveryVerdict {
    settlement::emit_final_recovery_event(ctx, step, activity, "skipped", None, Some(reason));
    types::FinalRecoveryVerdict::Skipped
}

/// Phase one: read the failure, run context, worktree and budget; evaluate
/// the skip guards; spend or replay the budget; verify an absorbed candidate;
/// ask the host to admit. Returns the terminal verdict or the admitted
/// attempt.
fn admit_attempt<'a, 'c>(
    job: &'a JobV2,
    ctx: &'a ExecCtx<'c>,
    step_index: usize,
    error: &'a DispatchError,
    error_message: &'a str,
    failure_code: Option<&orbit_types::workflow::StepFailureCode>,
    budget: &mut types::FinalRecoveryBudget,
) -> Result<Attempt<'a, 'c>, types::FinalRecoveryVerdict> {
    let Some(activity) = ctx.final_recovery_activity.as_ref() else {
        return Err(types::FinalRecoveryVerdict::Skipped);
    };
    let step = &job.steps[step_index];
    let budget_spent = matches!(budget, types::FinalRecoveryBudget::Spent);
    if let Some(reason) = skip_reason(budget_spent, step, error, error_message, failure_code) {
        return Err(skip(ctx, step, activity, reason));
    }
    let Some(task_id) = input::single_task_id(&ctx.input) else {
        return Err(skip(
            ctx,
            step,
            activity,
            "final recovery decides for exactly one task; this run carries none or several",
        ));
    };
    let Some(worktree) = input::run_worktree(job, ctx, step_index) else {
        return Err(skip(
            ctx,
            step,
            activity,
            "the run has no assigned worktree for final recovery to inspect",
        ));
    };
    let mut attempt = Attempt {
        job,
        ctx,
        step_index,
        step,
        activity,
        error,
        error_message,
        task_id,
        worktree,
        absorbed_refusal: None,
    };

    if let types::FinalRecoveryBudget::Replay(decision, fault) =
        std::mem::replace(budget, types::FinalRecoveryBudget::Spent)
    {
        return Err(replay_decision(&attempt, decision, fault));
    }
    // [ORB-14668] A candidate conflict recovery found already on the pinned
    // base is settled from the host-certified evidence, re-observed here,
    // without dispatching an agent. A refusal leaves the agent its look, and
    // tells it why.
    let absorbed = matches!(error, DispatchError::CandidateAbsorbed { .. }).then(|| {
        verify_absorbed_candidate(
            ctx.host,
            &ctx.run_id,
            &step.id,
            &attempt.task_id,
            std::path::Path::new(&attempt.worktree.workspace_path),
        )
    });
    let request = FinalRecoveryAdmissionRequest {
        task_id: attempt.task_id.clone(),
        failed_step_id: step.id.clone(),
        base_ref: attempt.worktree.base_ref.clone(),
    };
    match ctx.host.admit_final_recovery(&ctx.run_id, &request) {
        Ok(FinalRecoveryAdmission::Admitted) => {}
        Ok(FinalRecoveryAdmission::Skipped { reason }) => {
            return Err(skip(ctx, step, activity, &reason));
        }
        Err(error) => {
            return Err(skip(
                ctx,
                step,
                activity,
                &format!("admission failed: {error}"),
            ));
        }
    }
    match absorbed {
        Some(Ok(candidate)) => Err(settlement::settle_absorbed(
            job,
            ctx,
            step,
            activity,
            attempt.task_id,
            attempt.worktree,
            &candidate,
        )),
        Some(Err(refusal)) => {
            tracing::warn!(
                target: "orbit.engine.job_executor",
                run_id = %ctx.run_id,
                failed_step_id = %step.id,
                reason = refusal.reason.code(),
                detail = %refusal.detail,
                "absorbed candidate not settled without an agent"
            );
            attempt.absorbed_refusal = Some(refusal);
            Ok(attempt)
        }
        None => Ok(attempt),
    }
}

/// Why the failure never reaches final recovery, in guard order.
fn skip_reason(
    budget_spent: bool,
    step: &JobV2Step,
    error: &DispatchError,
    error_message: &str,
    failure_code: Option<&orbit_types::workflow::StepFailureCode>,
) -> Option<&'static str> {
    if budget_spent {
        return Some("final recovery already ran for this run");
    }
    // A normal base race is owned by the deterministic preparation boundary.
    // Its refusal/exhaustion preserves the candidate; an agent cannot renew
    // its host authority or replenish its bounded attempts and deadline.
    if step.id == SYNC_BASE_STEP_ID && error_message.contains("prepared_base_refresh_refused:") {
        return Some(
            "host-owned preparation recovery refused or exhausted; preserve the candidate without source repair",
        );
    }
    // No class in the one unrepairable table is judged by another agent:
    // no decision lets a lane run a required check its sandbox refuses,
    // fixes a host that lacks a tool, fixes a required command the base
    // fails the same way, clears a blocker already declared, judges a
    // candidate whose agent an upgrade refused, gives the provider's
    // model capacity, outlasts its account's usage limit, makes an
    // unusable provider usable or gets past its content policy, reaches
    // a claimed task's owner, or records the owner approval the
    // implementer is waiting on. The failure handoff keeps the candidate
    // (and a claimed leaf releases its claim). Branch on the typed code
    // the step failure carried (or the dispatch error's own); only a
    // failure with no code reaches the legacy marker fallback.
    let typed_code = failure_code.cloned().or_else(|| error.step_failure_code());
    if let Some(unrepairable) = unrepairable_failure(typed_code.as_ref(), Some(error_message)) {
        return Some(match unrepairable {
            UnrepairableFailure::ValidationRouteUnavailable => {
                "required validation cannot run in the lane that tried it and was not handed to its \
                 host replay; the candidate was not judged"
            }
            UnrepairableFailure::ValidationEnvironment => {
                "required validation lacked a tool in its environment; the candidate was not judged"
            }
            UnrepairableFailure::BaselineRed => {
                "required validation fails on the base exactly as on the candidate; the candidate \
                 did not cause it"
            }
            UnrepairableFailure::BlockedByAgent => {
                "an agent declared a blocker; the candidate was not judged by another agent"
            }
            UnrepairableFailure::UpgradePending => {
                "an Orbit upgrade refused the step's agent; the candidate was not judged"
            }
            UnrepairableFailure::ProviderCapacityExhausted => {
                "the provider reported the selected model at capacity; the candidate was not judged"
            }
            UnrepairableFailure::ProviderLimit => {
                "the provider reported its account's usage limit reached; the candidate was not judged"
            }
            UnrepairableFailure::ProviderUnavailable => {
                "the provider could not be used on this host; the candidate was not judged"
            }
            UnrepairableFailure::ModelAccessRefused => {
                "the provider refused access to the selected model"
            }
            UnrepairableFailure::ProviderRefusal => {
                "the provider's content policy refused the turn; the candidate was not judged"
            }
            UnrepairableFailure::OwnerRouteUnavailable => {
                "the claimed worker could not reach its owner through the run's coordinator; the \
                 candidate was not judged"
            }
            UnrepairableFailure::OwnerSignoffRequired => {
                "recorded owner approval is still missing; another agent cannot record it"
            }
            UnrepairableFailure::FootprintUnavailable => {
                "the resumed published delivery's deferred footprint stayed held past its \
                 wait; no editor started and the candidate was not judged"
            }
        });
    }
    // A `worktree_setup` that could not find a dependency is not transient:
    // the dependency is either resolvable through its registered owner or
    // it is not, and re-running unchanged cannot change that answer. No
    // recovery agent requeues it.
    if is_worktree_setup_dependency_not_found(&step.id, error) {
        return Some(
            "worktree_setup could not resolve a dependency (task not found); \
             re-running unchanged cannot resolve it",
        );
    }
    // A `worktree_setup` that hit a corrupt bundle referencing a missing
    // artifact blob is not transient: re-running unchanged cannot restore the
    // missing blob. Hold it for the operator repair instead of dispatching a
    // recovery agent that could requeue it.
    if is_worktree_setup_missing_artifact_blob(&step.id, error) {
        return Some(
            "worktree_setup hit a corrupt task bundle with a missing artifact blob; \
             re-running unchanged cannot restore it (use `orbit doctor artifact-blobs`)",
        );
    }
    None
}

/// Hand the host the decision a run this one resumed already made.
fn replay_decision(
    attempt: &Attempt<'_, '_>,
    decision: FinalRecoveryDecision,
    fault: FaultAttribution,
) -> types::FinalRecoveryVerdict {
    // A replayed current-policy requeue of the unchanged publication
    // holds a transient completion observation as a fresh one does
    // [ORB-25661]. A replayed candidate-change escalation for the same
    // observation holds the same way as its fresh application does
    // [ORB-27875]: the read changed nothing on the forge, the recorded
    // escalation stands, and no retry is authorized. A failed
    // application keeps its failure path through
    // `held_for_completion_observation`, and any other error keeps its
    // own verdict.
    let completion_requeue = attempt.completion_observation_unavailable()
        && matches!(
            decision,
            FinalRecoveryDecision::Requeue { .. } | FinalRecoveryDecision::Escalate { .. }
        );
    let verdict = attempt.conclude(&attempt.application(decision, fault));
    if completion_requeue {
        verdict.held_for_completion_observation()
    } else {
        verdict
    }
}

/// Whether `error` is a `worktree_setup` failure caused by a dependency
/// lookup that found no task. Only the step's own deterministic failure
/// counts, and only when it carries the remote `not_found` / `task not
/// found` text the owner lookup produces.
fn is_worktree_setup_dependency_not_found(step_id: &str, error: &DispatchError) -> bool {
    if step_id != WORKTREE_STEP_ID {
        return false;
    }
    let message = error.to_string();
    message.contains("task not found")
        && (message.contains("not_found") || message.contains("NotFound"))
}

/// Whether `error` is a `worktree_setup` failure caused by a task bundle whose
/// artifact manifest names a payload that is not stored. Only the step's own
/// typed failure counts; re-running unchanged cannot restore the payload until
/// an operator runs `orbit doctor artifact-blobs`.
fn is_worktree_setup_missing_artifact_blob(step_id: &str, error: &DispatchError) -> bool {
    step_id == WORKTREE_STEP_ID
        && matches!(
            error,
            DispatchError::WorktreeSetupFailed {
                payload_fault: Some(ArtifactPayloadFault::Missing),
                ..
            }
        )
}
