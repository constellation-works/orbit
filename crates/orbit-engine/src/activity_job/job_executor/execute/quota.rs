use orbit_types::workflow::{
    HeldStepCause, PipelineState, RunCompletion, SOURCE_REPAIR_KEY, github_quota_reset_text,
    is_claimed_run, pr_completion_has_merge_provenance, pr_completion_has_mutation_provenance,
    pr_open_quota_source_repair_guidance, run_completion,
};

use crate::activity_job::cli_runner::task_ids_from_input;
use crate::activity_job::job_executor::*;
use crate::executor::automation::vcs;

pub(super) fn completion_quota_refusal(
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
pub(in crate::activity_job::job_executor) fn pr_open_quota_hold(
    ctx: &ExecCtx<'_>,
    error: DispatchError,
) -> DispatchError {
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
pub(super) fn lineage_forge_hold(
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
