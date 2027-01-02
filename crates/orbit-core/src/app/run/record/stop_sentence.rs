//! What stopped a run or a step, in one sentence a person can read.
//!
//! A stopped run records a typed code and the raw text of the failure. The
//! sentence is written from the code and stands beside that text on every
//! surface. A code Orbit does not define (an agent may declare its own) and a
//! failure without a code have no sentence: the raw text speaks then, and its
//! wording is never matched to guess one. One shared delivery code is the
//! exception: an unread task or delivery and a standing hold record the same
//! code, and the sentence reads the phrase Orbit itself writes for the unread
//! case.
//!
//! A sentence names no command, no internal check and no code, since its
//! reader may have only a button to press.

use orbit_types::workflow::activity_job::Provider;
use orbit_types::workflow::{
    BASELINE_RED_ERROR_CODE, CHILD_TIMEOUT_ERROR_CODE, DeliveryRefusal,
    FORGE_UNAVAILABLE_ERROR_CODE, GIT_OBJECT_LINK_ESCAPE_ERROR_CODE,
    IMAGE_INPUT_UNAVAILABLE_ERROR_CODE, JobRun, LOOP_EXHAUSTED_ERROR_CODE,
    OPERATOR_STOPPED_ERROR_CODE, PROVIDER_CAPACITY_ERROR_CODE, PROVIDER_LIMIT_ERROR_CODE,
    PROVIDER_REFUSAL_ERROR_CODE, PROVIDER_UNAVAILABLE_ERROR_CODE, ProviderLimitFailure,
    REVIEW_DECISION_PENDING_ERROR_CODE, STALLED_ERROR_CODE, StepFailureCode,
    TASK_BLOCKED_BY_AGENT_ERROR_CODE, TRANSIENT_FAILURE_ERROR_CODE, UPGRADE_PENDING_ERROR_CODE,
    VALIDATION_ENVIRONMENT_ERROR_CODE, VALIDATION_ROUTE_UNAVAILABLE_ERROR_CODE, failed_provider,
};

use super::projection::run_error_step;
use super::{
    ROUTINE_DISPATCH_WORKSPACE_MISMATCH_ERROR_CODE, WORKER_CONTAINMENT_UNAVAILABLE_ERROR_CODE,
    WORKER_RESOURCE_LIMIT_ERROR_CODE, WORKER_STARTUP_CONFIG_INVALID_ERROR_CODE,
    WORKER_TERMINATED_ERROR_CODE,
};
use crate::runtime::audit::run::RunAuditStep;
use crate::runtime::upgrade_handover::UPGRADE_QUIESCE_ERROR_CODE;

/// What stopped `run`, in one plain sentence, from the step that explains its
/// end. `None` when that step's code is not one Orbit defines.
pub(crate) fn run_stop_sentence(run: &JobRun) -> Option<String> {
    let step = run_error_step(run)?;
    stop_sentence(step.error_code.as_deref(), step.error_message.as_deref())
}

/// What stopped one audit-trail step attempt, from the code its finishing
/// event recorded. `None` when it recorded none, or one Orbit does not define.
#[must_use]
pub fn audit_step_error_sentence(step: &RunAuditStep) -> Option<String> {
    stop_sentence(step.error_code.as_deref(), step.error_message.as_deref())
}

/// The sentence for a failure recorded under `error_code`, or `None` when the
/// code is absent or not one Orbit defines.
///
/// `message` is read for two things Orbit itself stamps: the provider and the
/// reset time of a usage limit, and the unread-delivery phrase that shares a
/// hold's code.
#[must_use]
pub(super) fn stop_sentence(error_code: Option<&str>, message: Option<&str>) -> Option<String> {
    let code = error_code?;
    if let Some(refusal) = DeliveryRefusal::from_error_code(code) {
        let sentence = if refusal == DeliveryRefusal::TaskHeld {
            task_held_run_sentence(message)
        } else {
            refusal_sentence(refusal)
        };
        return Some(sentence.to_string());
    }
    let sentence = match StepFailureCode::parse(code) {
        StepFailureCode::OwnerRouteUnavailable => {
            "The worker could not reach the machine that owns the task"
        }
        StepFailureCode::WorktreeMetadataUnavailable => {
            "This machine could not write the Git data of the task's worktree"
        }
        StepFailureCode::OwnerSignoffRequired => {
            "The task needs its owner's approval, and none is recorded yet"
        }
        StepFailureCode::FootprintUnavailable => {
            "Another task held the files this one has to change, and the wait ran out"
        }
        StepFailureCode::ClaimedPrimaryCheckoutMoved => {
            "The main checkout changed while the run worked, so the run stopped"
        }
        StepFailureCode::MuseModelAccessRefused => "Muse refused the chosen model",
        StepFailureCode::AntigravityModelAccessRefused => "Antigravity refused the chosen model",
        StepFailureCode::InspectionCrewUnavailable => {
            "No crew that may take this step can read the source"
        }
        StepFailureCode::SourceInspectionFetchTimeout => {
            "Fetching the source took too long, so the agent did not start"
        }
        StepFailureCode::PreAdmissionSetupFailed => {
            "The run's worktree could not be prepared from the task as it is recorded"
        }
        StepFailureCode::ImageNotSeen => "The agent did not see the picture it was given",
        StepFailureCode::Other(code) => return other_sentence(&code, message),
    };
    Some(sentence.to_string())
}

/// The codes that are plain constants, without an enum of their own.
fn other_sentence(code: &str, message: Option<&str>) -> Option<String> {
    let provider = || {
        message
            .and_then(failed_provider)
            .and_then(|name| Provider::parse(name).ok())
            .map_or("The provider", provider_name)
    };
    let sentence = match code {
        PROVIDER_LIMIT_ERROR_CODE => {
            let reached = format!("{}'s usage limit was reached", provider());
            return Some(
                match message
                    .and_then(ProviderLimitFailure::from_text)
                    .and_then(|limit| limit.resets_at)
                {
                    Some(at) => {
                        format!("{reached}; it resets on {}", at.format("%-d %B, %H:%M UTC"))
                    }
                    None => reached,
                },
            );
        }
        PROVIDER_CAPACITY_ERROR_CODE => {
            return Some(format!("{} had no room for the chosen model", provider()));
        }
        PROVIDER_UNAVAILABLE_ERROR_CODE => {
            return Some(format!("{} could not be used on this machine", provider()));
        }
        PROVIDER_REFUSAL_ERROR_CODE => {
            return Some(format!("{} refused to work on this content", provider()));
        }
        TASK_BLOCKED_BY_AGENT_ERROR_CODE => {
            "The agent stopped because the task needs something it cannot do or decide"
        }
        // Declared by an agent whose last answer says so itself; the constant
        // belongs to the agent runtime, which this crate does not use.
        "implementation_incomplete" => "The agent stopped before the work was finished",
        STALLED_ERROR_CODE => "The agent stood still for too long and was stopped",
        TRANSIENT_FAILURE_ERROR_CODE => {
            "The step ended without a clear result, and another try may pass"
        }
        LOOP_EXHAUSTED_ERROR_CODE => {
            "The step was repeated as often as it may be and did not succeed"
        }
        IMAGE_INPUT_UNAVAILABLE_ERROR_CODE => "The chosen agent cannot look at pictures",
        VALIDATION_ENVIRONMENT_ERROR_CODE => "A check needs a tool that this machine does not have",
        VALIDATION_ROUTE_UNAVAILABLE_ERROR_CODE => {
            "A check cannot run inside the agent's sandbox on this machine"
        }
        BASELINE_RED_ERROR_CODE => {
            "A check fails on the base branch as well, so this change is not the cause"
        }
        FORGE_UNAVAILABLE_ERROR_CODE => {
            "The push did not go through, because the remote repository did not take it"
        }
        REVIEW_DECISION_PENDING_ERROR_CODE => {
            "The review did not approve the change, and someone has to decide about it"
        }
        GIT_OBJECT_LINK_ESCAPE_ERROR_CODE => {
            "Files of the repository's Git store are linked to another place, so the agent did not start"
        }
        CHILD_TIMEOUT_ERROR_CODE => {
            "The run took longer than the run that started it could wait, and was cancelled"
        }
        UPGRADE_PENDING_ERROR_CODE => {
            "Orbit was being upgraded, so the agent's calls to it were refused"
        }
        UPGRADE_QUIESCE_ERROR_CODE => "The run was stopped so that Orbit could be upgraded",
        OPERATOR_STOPPED_ERROR_CODE => "The machine's service manager stopped the run",
        WORKER_TERMINATED_ERROR_CODE => "The run's process ended before the run was finished",
        WORKER_RESOURCE_LIMIT_ERROR_CODE => {
            "The run used more of the machine than it may and was stopped"
        }
        WORKER_CONTAINMENT_UNAVAILABLE_ERROR_CODE => {
            "This machine could not keep the run within its limits, so the run did not start"
        }
        WORKER_STARTUP_CONFIG_INVALID_ERROR_CODE => {
            "The worker could not start because the effective configuration is invalid"
        }
        ROUTINE_DISPATCH_WORKSPACE_MISMATCH_ERROR_CODE => {
            "The run belonged to another workspace, so it did nothing"
        }
        _ => return None,
    };
    Some(sentence.to_string())
}

/// What a run summary says when `delivery_task_held` recorded an unread task
/// or delivery rather than a hold.
pub(crate) const fn unread_delivery_stop_sentence() -> &'static str {
    "The work is finished, but a task or its delivery could not be read, so nothing was merged"
}

/// What a readiness summary says when the stop was a hold and none remains.
pub(crate) const fn released_task_hold_sentence() -> &'static str {
    "The work is finished, and the task no longer has a hold"
}

/// The run sentence for `delivery_task_held`. An unread record does not claim
/// a hold exists; every other record of this code keeps the hold sentence.
pub(crate) fn task_held_run_sentence(message: Option<&str>) -> &'static str {
    if message.is_some_and(orbit_engine::delivery_stop_message_is_unread) {
        unread_delivery_stop_sentence()
    } else {
        refusal_sentence(DeliveryRefusal::TaskHeld)
    }
}

/// The plain sentence for a `delivery_*` refusal. It names no code. A held
/// delivery's unread record uses [`task_held_run_sentence`] instead, because
/// that code also covers a task that could not be read.
pub(crate) const fn refusal_sentence(refusal: DeliveryRefusal) -> &'static str {
    match refusal {
        DeliveryRefusal::HeadChanged => {
            "The pull request no longer holds the commit this run published"
        }
        DeliveryRefusal::EvidenceStale => "Orbit could not confirm what it was about to deliver",
        DeliveryRefusal::RepairDispatched => {
            "A check of the pull request fails, and its automatic repair was already sent"
        }
        DeliveryRefusal::PullRequestDraft => "The pull request is still a draft",
        DeliveryRefusal::PullRequestClosed => "The pull request was closed without a merge",
        DeliveryRefusal::TaskNotPromotable => {
            "The task's status changed, so its work could not be delivered"
        }
        DeliveryRefusal::LandingConflict | DeliveryRefusal::CompletionConflict => {
            "The pull request conflicts with newer work"
        }
        DeliveryRefusal::CompletionHeld => "The work is finished and needs a person's approval",
        DeliveryRefusal::TaskHeld => {
            "The work is finished and waits until the task's hold is released"
        }
        DeliveryRefusal::RequirementsUnsatisfied => "A required review or check has not passed yet",
        DeliveryRefusal::BaseChecksPending => {
            "A check failed, and Orbit waits to see whether it fails on the base branch too"
        }
        DeliveryRefusal::CandidateRerunPending => {
            "Orbit is waiting for the pull request's CI rerun"
        }
        DeliveryRefusal::CompletionBudgetExpired => {
            "The pull request was not merged in the time the run had for it"
        }
        DeliveryRefusal::MergeInProgress => {
            "The merge was under way and not finished when the run stopped"
        }
        DeliveryRefusal::MergeQuotaUnsent => {
            "The merge was not sent, because the site that holds the pull request takes only a few more requests for now"
        }
        DeliveryRefusal::BaseChaseExhausted => {
            "The base branch kept moving, and the run stopped following it"
        }
        DeliveryRefusal::CheckEvidenceInconclusive => {
            "The checks of the pull request gave no clear result"
        }
        DeliveryRefusal::RunnerOrNetwork => {
            "A check failed because of its machine or the network, not because of the change"
        }
        DeliveryRefusal::ForgeObservationUnavailable => {
            "The site that holds the pull request did not answer, so it could not be read"
        }
        DeliveryRefusal::OriginUnavailable => {
            "The remote repository could not be reached, so the work did not start"
        }
        DeliveryRefusal::DependencyNotDelivered => {
            "A task this one depends on is done, but its commits are not in the base branch"
        }
        DeliveryRefusal::CheckRepairActivityAbsent => {
            "A check failed, and this job has no step that could repair it"
        }
        DeliveryRefusal::CheckRunsAbsent => "No required check started for the pull request",
        DeliveryRefusal::LandingRepairRequeue => {
            "A required check failed because of the change, so it was not merged"
        }
        DeliveryRefusal::ReviewBudgetExhausted => {
            "The review used up its rounds or its time and did not pass"
        }
        DeliveryRefusal::SourceRepairDecision => {
            "The next run cannot go on from the published change; it has to be repaired or discarded"
        }
        DeliveryRefusal::StaleBranch => {
            "A branch or checkout left on this machine does not match the base, so the work did not start"
        }
        DeliveryRefusal::NoDiffExpectedChanged => {
            "The task was to leave the files as they are, but it changed some"
        }
        DeliveryRefusal::VisualNotEstablished => "The pictures for the review could not be taken",
        DeliveryRefusal::VisualReviewUnresolved => "The review of the pictures left something open",
    }
}

const fn provider_name(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "Claude",
        Provider::Codex => "Codex",
        Provider::Gemini => "Gemini",
        Provider::Grok => "Grok",
        Provider::Copilot => "Copilot",
        Provider::Ollama => "Ollama",
        Provider::OpenaiCompat => "The OpenAI-compatible provider",
        Provider::Cursor => "Cursor",
        Provider::Pi => "Pi",
        Provider::Antigravity => "Antigravity",
        Provider::Opencode => "OpenCode",
        Provider::Muse => "Muse",
    }
}
