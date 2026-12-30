//! Local quota holds for completion mutations that never reached GitHub.

use orbit_common::{OrbitError, PrivateVcsFailureClass};
use orbit_tools::github_quota::{RESOURCE_CORE, RESOURCE_GRAPHQL, SharedReset};
use orbit_types::workflow::{
    DeliveryRefusal, PR_COMPLETION_MUTATION_UNSENT_EVENT, PrCompletionMutationUnsent,
    UnsentMergeCause, pr_completion_mutation_attempts,
};
use std::collections::BTreeMap;

use super::mutation;
use crate::context::{RunLifecycle, VcsEnvironment};
use crate::executor::automation::vcs::commit::handoff::HandoffContext;
use crate::executor::automation::vcs::operations::completion_deadline;
use crate::executor::automation::vcs::operations::process;

const REFUSAL: DeliveryRefusal = DeliveryRefusal::MergeQuotaUnsent;

/// Discharge the write-ahead intent only at the private merge boundary and
/// only when the quota guard reported that it never started the process.
pub(super) fn record_unsent_merge<H: RunLifecycle + ?Sized>(
    host: &H,
    context: &HandoffContext,
    attempt_id: String,
    pr_number: &str,
    mut error: OrbitError,
) -> OrbitError {
    let OrbitError::PrivateVcs(failure) = &mut error else {
        return error;
    };
    if failure.class != PrivateVcsFailureClass::LocalMergeQuotaRefused {
        return error;
    }
    let Some(throttle) = &mut failure.read_throttle else {
        return error;
    };
    let (Some(resource @ (RESOURCE_CORE | RESOURCE_GRAPHQL)), Some(reset)) =
        (throttle.resource.as_deref(), throttle.reset_epoch_seconds)
    else {
        return error;
    };
    if reset == 0 {
        return error;
    }
    let proof = PrCompletionMutationUnsent {
        attempt_id,
        run_id: context.batch_id.clone(),
        pr_number: pr_number.into(),
        cause: UnsentMergeCause::Quota {
            resource: resource.into(),
            reset_epoch_seconds: reset,
        },
    };
    if let Err(error) = record_proof(host, context, &proof) {
        return error;
    }
    let message = hold_message(pr_number, resource, reset);
    // The owner can authenticate a core hold using the same credential and
    // checkpoint evidence as the read-only completion route. The delivery
    // hold itself still stands when that route is unavailable.
    if let Some(hold) = &mut throttle.local_core_hold
        && resource == RESOURCE_CORE
        && hold.reset_epoch_seconds == reset
    {
        hold.fallback = Some(REFUSAL);
        failure.message = message;
        return error;
    }
    OrbitError::DeliveryRefused {
        cause: None,
        refusal: REFUSAL,
        message,
    }
}

/// Discharge the write-ahead intent of a merge that the last read before the
/// send refused, and answer with that refusal.
pub(super) fn record_refused_merge<H: RunLifecycle + ?Sized>(
    host: &H,
    context: &HandoffContext,
    attempt_id: String,
    pr_number: &str,
    error: OrbitError,
) -> OrbitError {
    let OrbitError::DeliveryRefused { refusal, .. } = &error else {
        return error;
    };
    let proof = PrCompletionMutationUnsent {
        attempt_id,
        run_id: context.batch_id.clone(),
        pr_number: pr_number.into(),
        cause: UnsentMergeCause::Refused { refusal: *refusal },
    };
    match record_proof(host, context, &proof) {
        Ok(()) => error,
        Err(unrecorded) => unrecorded,
    }
}

fn record_proof<H: RunLifecycle + ?Sized>(
    host: &H,
    context: &HandoffContext,
    proof: &PrCompletionMutationUnsent,
) -> Result<(), OrbitError> {
    let note = serde_json::to_string(proof).map_err(|error| {
        OrbitError::Execution(format!("could not encode unsent merge proof: {error}"))
    })?;
    mutation::append_completion_history(
        host,
        &context.tasks,
        PR_COMPLETION_MUTATION_UNSENT_EVENT,
        note,
    )
}

pub(super) fn merge_request_failure(error: OrbitError, context: String) -> OrbitError {
    if matches!(
        error,
        OrbitError::DeliveryRefused {
            refusal: REFUSAL
                | DeliveryRefusal::TaskHeld
                | DeliveryRefusal::EvidenceStale
                | DeliveryRefusal::CompletionHeld,
            ..
        }
    ) || error
        .private_vcs_failure()
        .filter(|failure| failure.class == PrivateVcsFailureClass::LocalMergeQuotaRefused)
        .and_then(|failure| failure.read_throttle.as_ref())
        .and_then(|throttle| throttle.local_core_hold.as_ref())
        .is_some_and(|hold| hold.fallback == Some(REFUSAL))
    {
        return error;
    }
    OrbitError::Execution(format!("{context}: {error}; the task stays in review"))
}

/// Honor the durable reset before reading the PR. A new exhausted window
/// keeps completion on hold. The ordinary quota admission at the request
/// boundary still protects against exhaustion after this observation.
pub(super) fn check_merge_quota_resume<H: RunLifecycle + ?Sized>(
    host: &H,
    process_env: &dyn VcsEnvironment,
    context: &HandoffContext,
    pr_number: &str,
) -> Result<bool, OrbitError> {
    let mut resets = BTreeMap::new();
    let mut same_publication = false;
    for task in &context.tasks {
        let history = host.get_task_history(&task.id)?;
        for (_, proof) in pr_completion_mutation_attempts(&history) {
            if let Some(proof) = proof.filter(|proof| proof.pr_number == pr_number)
                && let Some((resource, until)) = proof.quota()
            {
                same_publication |= proof.run_id == context.batch_id;
                let reset = resets.entry(resource.to_owned()).or_insert(0);
                *reset = (*reset).max(until);
            }
        }
    }
    if resets.is_empty() {
        return Ok(false);
    }
    let now = completion_deadline::now_ms()? / 1000;
    for (resource, reset) in &resets {
        if now < *reset {
            return Err(quota_hold(pr_number, resource, *reset));
        }
    }
    for resource in resets.keys() {
        if let SharedReset::Guarded(Some(reset)) = process::shared_exhausted_reset(
            process_env,
            &context.workspace_path,
            15_000,
            &[resource],
        )? {
            return Err(quota_hold(pr_number, resource, reset));
        }
    }
    Ok(same_publication)
}

fn quota_hold(pr_number: &str, resource: &str, reset: u64) -> OrbitError {
    OrbitError::DeliveryRefused {
        cause: None,
        refusal: REFUSAL,
        message: hold_message(pr_number, resource, reset),
    }
}

fn hold_message(pr_number: &str, resource: &str, reset: u64) -> String {
    let reset = i64::try_from(reset)
        .ok()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map_or_else(|| reset.to_string(), |time| time.to_rfc3339());
    format!(
        "pr_complete: the local GitHub `{resource}` quota is exhausted until {reset}. The merge or \
         auto-merge request for pull request #{pr_number} was never sent. The task stays in review."
    )
}
