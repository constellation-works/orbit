use orbit_types::workflow::{
    FaultAttribution, FinalRecoveryDecision, FinalRecoveryRepairCommit, RunCompletion,
    run_completion,
};

use super::types;
use crate::activity_job::job_executor::*;
use crate::context::{
    FinalRecoveryApplication, FinalRecoveryApplied, TaskAutomationUpdate, VcsEnvironment,
};
use crate::executor::automation::vcs::absorbed::AbsorbedCandidate;
use crate::executor::automation::vcs::git::{git_output, is_ancestor};

/// Hand the host a `complete_no_diff` for a verified absorbed candidate's
/// covering commit, as the decision no agent needed to make.
pub(super) fn settle_absorbed(
    job: &JobV2,
    ctx: &ExecCtx<'_>,
    step: &JobV2Step,
    activity: &ResolvedRecoveryActivity,
    task_id: String,
    worktree: types::RunWorktree,
    candidate: &AbsorbedCandidate,
) -> types::FinalRecoveryVerdict {
    let application = FinalRecoveryApplication {
        task_id,
        failed_step_id: step.id.clone(),
        decision: FinalRecoveryDecision::CompleteNoDiff {
            evidence_commit: candidate.covering_commit.clone(),
            rationale: format!(
                "conflict recovery left the candidate on base {} with no commit of its own; \
                 {} on '{}' already carries its change. Verified by the engine; no final \
                 recovery agent was dispatched.",
                candidate.base_sha, candidate.covering_commit, candidate.base_ref
            ),
        },
        // The task's change reached the base some other way; nothing here
        // says whose fault the failed run was.
        fault: FaultAttribution::unknown(format!(
            "run {} failed at `{}` on a candidate its base already carries at {}",
            ctx.run_id, step.id, candidate.covering_commit
        )),
        resume_step_index: None,
        preserved_steps: Vec::new(),
        repair_commit: None,
        resume_context: None,
        workspace_path: worktree.workspace_path.into(),
        completion_done: run_completion(&ctx.input) == Some(RunCompletion::Done),
        infrastructure: None,
        completion_observation: false,
    };
    conclude(job, ctx, step, activity, &application, None, None)
}

pub(super) fn observe_repair_commit(
    process_env: &dyn VcsEnvironment,
    workspace_path: &str,
    head_before: Option<&str>,
) -> Option<FinalRecoveryRepairCommit> {
    let workspace_path = std::path::Path::new(workspace_path).canonicalize().ok()?;
    let head_sha_before = head_before?.to_string();
    let head_sha = git_output(
        process_env,
        &workspace_path,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    )
    .ok()?;
    if head_sha == head_sha_before
        || !is_ancestor(process_env, &workspace_path, &head_sha_before, &head_sha).ok()?
    {
        return None;
    }
    Some(FinalRecoveryRepairCommit {
        workspace_path,
        head_sha_before,
        head_sha,
    })
}

/// Hand `application` to the host and turn its answer into the verdict.
pub(super) fn conclude(
    job: &JobV2,
    ctx: &ExecCtx<'_>,
    step: &JobV2Step,
    activity: &ResolvedRecoveryActivity,
    application: &FinalRecoveryApplication,
    resume_index: Option<usize>,
    downgrade: Option<&str>,
) -> types::FinalRecoveryVerdict {
    // [ORB-23322] A `complete_no_diff` under completion authority settles in
    // `review` when a `completion.hold` rule matches the task.
    let hold = completion_hold(ctx, application);
    let lowered;
    let application = match &hold {
        Some(_) => {
            lowered = FinalRecoveryApplication {
                completion_done: false,
                ..application.clone()
            };
            &lowered
        }
        None => application,
    };
    let applied = ctx.host.apply_final_recovery(&ctx.run_id, application);
    if let (Some(Some(hold)), Ok(FinalRecoveryApplied::Settled { .. })) = (&hold, &applied)
        && let Err(error) =
            crate::executor::automation::vcs::completion_hold::record_completion_hold(
                ctx.host,
                std::slice::from_ref(&application.task_id),
                hold,
            )
    {
        tracing::warn!(
            target: "orbit.engine.job_executor",
            run_id = %ctx.run_id,
            error = %error,
            "final recovery completion hold not recorded on the task"
        );
    }
    let kind = Some(application.decision.kind());
    match (applied, resume_index) {
        (Ok(FinalRecoveryApplied::Resume), Some(index)) => {
            let Some(context) = application.resume_context.as_ref() else {
                return types::FinalRecoveryVerdict::RecoveryApplicationFailed;
            };
            let mut detail = format!(
                "rerunning from step `{}`: {}",
                job.steps[index].id, context.rationale
            );
            if let Some(downgrade) = downgrade {
                detail.push_str(&format!("; {downgrade}"));
                if let Err(error) = ctx.host.apply_task_automation_update(
                    &application.task_id,
                    TaskAutomationUpdate {
                        append_comments: vec![orbit_types::task::TaskComment {
                            actor: None,
                            at: chrono::Utc::now(),
                            by: "system".to_string(),
                            message: format!("Final recovery for run `{}`: {detail}.", ctx.run_id),
                            operation_id: None,
                        }],
                        ..Default::default()
                    },
                ) {
                    tracing::warn!(
                        target: "orbit.engine.job_executor",
                        run_id = %ctx.run_id,
                        error = %error,
                        "final recovery resume downgrade task comment not recorded"
                    );
                    detail.push_str(&format!("; task comment could not be recorded: {error}"));
                }
            }
            emit_final_recovery_event(ctx, step, activity, "resume", kind, Some(&detail));
            types::FinalRecoveryVerdict::Resume(index, Box::new(context.clone()))
        }
        (Ok(FinalRecoveryApplied::Settled { outcome }), _) => {
            emit_final_recovery_event(ctx, step, activity, "settled", kind, Some(&outcome));
            types::FinalRecoveryVerdict::Settled
        }
        (Ok(FinalRecoveryApplied::Escalated { outcome }), _) => {
            emit_final_recovery_event(ctx, step, activity, "escalated", kind, Some(&outcome));
            types::FinalRecoveryVerdict::Escalated
        }
        (Ok(FinalRecoveryApplied::Resume), None) => {
            let detail = "the host answered resume for a decision that names no step";
            emit_final_recovery_event(ctx, step, activity, "escalated", kind, Some(detail));
            types::FinalRecoveryVerdict::RecoveryApplicationFailed
        }
        (Err(error), _) => {
            let detail = format!("applying the decision failed: {error}");
            emit_final_recovery_event(ctx, step, activity, "escalated", kind, Some(&detail));
            types::FinalRecoveryVerdict::RecoveryApplicationFailed
        }
    }
}

pub(super) fn emit_final_recovery_event(
    ctx: &ExecCtx<'_>,
    step: &JobV2Step,
    activity: &ResolvedRecoveryActivity,
    outcome: &str,
    decision: Option<&str>,
    detail: Option<&str>,
) {
    emit_job_event_lossy(
        &ctx.audit,
        ctx.task_id(),
        V2AuditEventKind::FinalRecoveryAttempted {
            step_id: step.id.clone(),
            final_recovery_activity: activity.name.clone(),
            outcome: outcome.to_string(),
            decision: decision.map(str::to_string),
            detail: detail.map(redacted_recovery_diagnostic),
        },
    );
}

/// The `completion.hold` verdict for a `complete_no_diff` this run is
/// authorized to settle as `done`: `None` when completion is not authorized,
/// the decision is another kind or no rule matches; `Some(Some(hold))` when a
/// rule holds the task; `Some(None)` when the rules could not be evaluated,
/// which also settles in `review` rather than risk an unheld `done`.
fn completion_hold(
    ctx: &ExecCtx<'_>,
    application: &FinalRecoveryApplication,
) -> Option<Option<orbit_types::workflow::CompletionHold>> {
    if !application.completion_done
        || !matches!(
            application.decision,
            FinalRecoveryDecision::CompleteNoDiff { .. }
        )
    {
        return None;
    }
    let rules = &ctx.host.run_settings().completion_hold_rules;
    if rules.is_empty() {
        return None;
    }
    let evaluated = ctx.host.get_task(&application.task_id).and_then(|task| {
        crate::executor::automation::vcs::completion_hold::evaluate_completion_hold(
            rules,
            std::slice::from_ref(&task),
            &crate::executor::automation::vcs::completion_hold::ChangedPaths::NoDiff,
            &ctx.run_id,
        )
    });
    match evaluated {
        Ok(hold) => hold.map(Some),
        Err(error) => {
            tracing::warn!(
                target: "orbit.engine.job_executor",
                run_id = %ctx.run_id,
                error = %error,
                "completion.hold could not be evaluated; settling in review"
            );
            Some(None)
        }
    }
}
