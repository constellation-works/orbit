//! Recording landing progress, completion and stops.

use orbit_common::OrbitError;
use orbit_types::task::{DecisionRequestState, Task, decision_requests_from_history};
use orbit_types::workflow::handoff::{
    HandoffCandidate, HandoffDelivery, LandingWaitGate, OwnerLandingRefusal,
    OwnerLandingRefusalKind,
};
use orbit_types::workflow::{
    CompletionHold, CompletionHoldRule, DeliveryRefusal, current_completion_hold,
};
use serde_json::{Value, json};

use super::run::LandingPass;
use crate::context::{
    HandoffLandingStep, HandoffLandingUpdate, HostEnvironment, ReviewGate, RunLifecycle,
};
use crate::executor::automation::vcs::delivery::completion_hold::{
    ChangedPaths, candidate_commit_changed_paths, record_landing_completion_hold, remaining_hold,
};
use crate::executor::automation::vcs::pr::answer::PullRequestStatus;
use crate::executor::automation::vcs::pr::{PrMergeState, diagnostics};
use crate::executor::automation::vcs::worktree::{Checkout, has_origin, refresh_from_origin};

/// What a waiting stop adds once the sweep has no automatic attempt left.
const AUTOMATIC_RETRIES_SPENT: &str = "the automatic landing attempts for this handoff are used \
     up, so the owner waiting-gate sweep will not retry it; use Try landing again or \
     `orbit task retry-handoff`";

pub(super) fn record<H: ReviewGate + ?Sized>(
    host: &H,
    context: &LandingPass,
    step: HandoffLandingStep,
    observed: Option<HandoffCandidate>,
    evidence: &Value,
) -> Result<(), OrbitError> {
    host.record_handoff_landing(&HandoffLandingUpdate {
        handoff_id: context.handoff_id.clone(),
        step: step.clone(),
        observed,
        evidence: evidence.to_string(),
    })?;
    match step {
        HandoffLandingStep::PublishIntent { .. } => {
            context.record_unknown_write();
            context.intent_open.set(true);
        }
        HandoffLandingStep::ResolveIntent { .. } => context.intent_open.set(false),
        HandoffLandingStep::Complete
        | HandoffLandingStep::Stop { .. }
        | HandoffLandingStep::StopForRequeue => {
            context.settled.set(true);
        }
    }
    Ok(())
}

pub(super) fn complete<H: ReviewGate + ?Sized>(
    host: &H,
    context: &LandingPass,
    observed: HandoffCandidate,
    evidence: &Value,
) -> Result<Value, OrbitError> {
    record(
        host,
        context,
        HandoffLandingStep::Complete,
        Some(observed),
        evidence,
    )?;
    Ok(json!({
        "phase": "landed",
        "handoff_id": context.handoff_id,
        "task_id": context.task_id,
        "evidence": evidence,
    }))
}

/// [`complete`] for a delivery whose completion write rechecks its pinned
/// evidence on the owner. Evidence a task edit made stale is a typed
/// [`DeliveryRefusal::EvidenceStale`]: record the stop, with the candidate left
/// in review, and hold the run instead of failing it.
pub(super) fn complete_or_hold_stale_evidence<H: ReviewGate + ?Sized>(
    host: &H,
    context: &LandingPass,
    observed: HandoffCandidate,
    evidence: &Value,
) -> Result<Value, OrbitError> {
    match complete(host, context, observed, evidence) {
        Err(OrbitError::DeliveryRefused {
            refusal: refusal @ DeliveryRefusal::EvidenceStale,
            message,
            ..
        }) => Err(hold_pr(
            host,
            context,
            &json!({"evidence": "stale_at_completion"}),
            false,
            refusal,
            &format!("{message}; the candidate stays in review"),
        )?),
        other => other,
    }
}

/// Keep diagnostics in the existing opaque evidence string. The enclosing
/// durable attempt supplies its attempt number/run; `observed` stays empty.
pub(super) fn stop_pr<H: ReviewGate + ?Sized>(
    host: &H,
    context: &LandingPass,
    observation: &Value,
    repairable: bool,
    reason: &str,
) -> Result<OrbitError, OrbitError> {
    refuse_pr(
        host,
        context,
        observation,
        HandoffLandingStep::Stop { repairable },
        reason,
    )
}

/// Record the same landing stop with a deliberate held run outcome.
pub(super) fn hold_pr<H: ReviewGate + ?Sized>(
    host: &H,
    context: &LandingPass,
    observation: &Value,
    repairable: bool,
    refusal: DeliveryRefusal,
    reason: &str,
) -> Result<OrbitError, OrbitError> {
    let stopped = record_refusal(
        host,
        context,
        observation,
        HandoffLandingStep::Stop { repairable },
        reason,
        match refusal {
            DeliveryRefusal::BaseChecksPending => Some(LandingWaitGate::BaseChecksPending),
            DeliveryRefusal::CandidateRerunPending => Some(LandingWaitGate::CandidateRerunPending),
            DeliveryRefusal::TaskHeld => Some(LandingWaitGate::TaskHeld),
            DeliveryRefusal::ForgeObservationUnavailable
                if observation.get("log_read_gap").is_some() =>
            {
                Some(LandingWaitGate::JobLogsUnavailable)
            }
            DeliveryRefusal::ForgeObservationUnavailable
                if matches!(
                    context.candidate.delivery,
                    HandoffDelivery::PullRequest { .. }
                ) && (observation.get("transport_retry_exhausted").is_some()
                    || observation.get("quota_exhausted").is_some()
                    || observation.get("task_boundary_busy").is_some()
                    || observation.get("earlier_delivery_unread").is_some()
                    || observation.get("completion_budget_expired").is_some()) =>
            {
                Some(LandingWaitGate::ForgeObservationUnavailable)
            }
            _ => None,
        },
    )?;
    Ok(match stopped {
        OrbitError::Execution(message) => OrbitError::DeliveryRefused {
            cause: None,
            refusal,
            message,
        },
        other => other,
    })
}

/// [`stop_pr`] recorded as `step`, a [`HandoffLandingStep::Stop`] or
/// [`HandoffLandingStep::StopForRequeue`].
pub(super) fn refuse_pr<H: ReviewGate + ?Sized>(
    host: &H,
    context: &LandingPass,
    observation: &Value,
    step: HandoffLandingStep,
    reason: &str,
) -> Result<OrbitError, OrbitError> {
    record_refusal(host, context, observation, step, reason, None)
}

pub(super) fn stop_waiting_checks<H: ReviewGate + ?Sized>(
    host: &H,
    context: &LandingPass,
    observation: &Value,
    reason: &str,
) -> Result<OrbitError, OrbitError> {
    let stopped = record_refusal(
        host,
        context,
        observation,
        HandoffLandingStep::Stop { repairable: false },
        reason,
        Some(LandingWaitGate::RequiredChecksPending),
    )?;
    Ok(match stopped {
        OrbitError::Execution(message) => OrbitError::DeliveryRefused {
            cause: None,
            refusal: DeliveryRefusal::RequirementsUnsatisfied,
            message,
        },
        other => other,
    })
}

fn record_refusal<H: ReviewGate + ?Sized>(
    host: &H,
    context: &LandingPass,
    observation: &Value,
    step: HandoffLandingStep,
    reason: &str,
    waiting_gate: Option<LandingWaitGate>,
) -> Result<OrbitError, OrbitError> {
    let requeue = matches!(step, HandoffLandingStep::StopForRequeue);
    let repairable = requeue || matches!(step, HandoffLandingStep::Stop { repairable: true });
    let reason = if waiting_gate == Some(LandingWaitGate::TaskHeld) {
        format!(
            "{reason}. Restore task access if the read failed. Once the owner reads the task \
             without a hold, the next eligible sweep can retry without backoff even after ordinary \
             retries run out. A base-update reservation can still block the retry."
        )
    } else if waiting_gate.is_some() && context.automatic_retries_spent {
        format!("{reason}; {AUTOMATIC_RETRIES_SPENT}")
    } else {
        reason.to_string()
    };
    let refusal = OwnerLandingRefusal {
        schema_version: 1,
        kind: OwnerLandingRefusalKind::OwnerLandingRefusal,
        reason: diagnostics::reason(&reason),
        repairable,
        waiting_gate,
        accepted: json!({
            "task":diagnostics::text(&context.task_id),
            "handoff":diagnostics::text(&context.handoff_id),
            "repository":diagnostics::text(&context.candidate.repository),
            "base":diagnostics::text(&context.candidate.base.commit),
            "candidate":diagnostics::text(&context.candidate.candidate.commit),
            "source_branch":diagnostics::text(&context.candidate.source_branch),
            "base_branch":diagnostics::text(&context.candidate.base_branch),
            "landing_branch":diagnostics::text(&context.candidate.landing_branch),
        }),
        owner_owed: diagnostics::collection(&context.owed_hosted_checks, |name| {
            diagnostics::text(name)
        }),
        observation: observation.clone(),
        workflow_prerequisites: json!({"state":"not_collected"}),
        emission_proof: json!({"state":"not_collected"}),
        requeue: requeue.then_some(true),
    };
    let evidence = serde_json::to_value(&refusal).map_err(|error| {
        OrbitError::Execution(format!("handoff_land: encode landing refusal: {error}"))
    })?;
    record(host, context, step, None, &evidence)?;
    let message = format!("handoff_land: {}", refusal.reason.value);
    // A candidate requeue already ended the claim and returned the task to
    // the backlog (or blocked it). Hold the run so that designed return is not
    // counted as a landing failure. Every non-requeue stop recorded here still
    // fails the run, including the one automatic repair's.
    if requeue {
        Ok(OrbitError::DeliveryRefused {
            cause: None,
            refusal: DeliveryRefusal::LandingRepairRequeue,
            message,
        })
    } else {
        Ok(OrbitError::Execution(message))
    }
}

/// Record a durable stop and return the error the run fails with, so the
/// evidence an operator reads and the failure they see say the same thing.
pub(super) fn stop<H: ReviewGate + ?Sized>(
    host: &H,
    context: &LandingPass,
    reason: &str,
) -> Result<OrbitError, OrbitError> {
    record_stop(host, context, reason, false)
}

/// [`stop`] for a candidate that conflicts with, or is stale against, the base
/// it lands on. The owner store hands it to one automatic repair.
pub(super) fn stop_for_repair<H: ReviewGate + ?Sized>(
    host: &H,
    context: &LandingPass,
    reason: &str,
) -> Result<OrbitError, OrbitError> {
    record_stop(host, context, reason, true)
}

pub(super) fn record_stop<H: ReviewGate + ?Sized>(
    host: &H,
    context: &LandingPass,
    reason: &str,
    repairable: bool,
) -> Result<OrbitError, OrbitError> {
    record(
        host,
        context,
        HandoffLandingStep::Stop { repairable },
        None,
        &Value::String(reason.to_string()),
    )?;
    Ok(OrbitError::Execution(format!("handoff_land: {reason}")))
}

/// [ORB-23365] The `completion.hold` gate of an owner landing under
/// `workflow.distributed_completion = "done"`: when a rule matches the
/// accepted candidate's diff or its task, record the same
/// `completion_held` hold `pr_complete` records and stop the attempt
/// before anything merges or lands, leaving the task in review for a
/// person. Returns the typed [`DeliveryRefusal::CompletionHeld`]
/// error that holds the run, or `None` when the landing may proceed.
/// Callers that first observe the candidate already contained do not reach
/// this gate; they ask [`delivered_elsewhere_hold`] first, which applies
/// the standing holds and then these rules before completing a delivery
/// the landing did not make, so an already-contained candidate can still
/// be held.
pub(super) fn completion_hold_stop<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    context: &LandingPass,
    changed: &ChangedPaths,
    run_id: &str,
    when: &str,
) -> Result<Option<OrbitError>, OrbitError> {
    if !completion_hold_enabled(context) {
        return Ok(None);
    }
    let rules = host.current_completion_hold_rules()?;
    completion_hold_stop_with_rules(host, context, &rules, changed, run_id, when)
}

/// [`completion_hold_stop`] using `rules` already reloaded from configuration
/// by the caller.
pub(super) fn completion_hold_stop_with_rules<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    context: &LandingPass,
    rules: &[CompletionHoldRule],
    changed: &ChangedPaths,
    run_id: &str,
    when: &str,
) -> Result<Option<OrbitError>, OrbitError> {
    if !completion_hold_enabled(context) || rules.is_empty() {
        return Ok(None);
    }
    let task = host.get_task(&context.task_id)?;
    rule_hold_stop(host, context, &task, rules, changed, run_id, when)
}

/// Whether the `completion.hold` rules can hold this landing at all: the owner
/// completes on its own, and no operator approved the handoff, which answers
/// them on every path. Independent of whether any rule was configured at start.
pub(super) fn completion_hold_enabled(context: &LandingPass) -> bool {
    context.owner_distributed_completion_done && !context.operator_approved
}

/// [`completion_hold_stop_with_rules`] on a `task` already read.
fn rule_hold_stop<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    context: &LandingPass,
    task: &Task,
    rules: &[CompletionHoldRule],
    changed: &ChangedPaths,
    run_id: &str,
    when: &str,
) -> Result<Option<OrbitError>, OrbitError> {
    let Some(hold) = remaining_hold(rules, task, changed, run_id, context.approved_hold.as_ref())?
    else {
        return Ok(None);
    };
    record_landing_completion_hold(host, &context.handoff_id, &context.task_id, &hold)?;
    let reason = format!(
        "the owner's landing stopped {when}, held for review by rule {}",
        hold.rule
    );
    stop_held(host, context, &reason).map(Some)
}

/// The stop of a landing a completion hold or an open decision keeps open.
fn stop_held<H: ReviewGate + ?Sized>(
    host: &H,
    context: &LandingPass,
    reason: &str,
) -> Result<OrbitError, OrbitError> {
    Ok(match stop(host, context, reason)? {
        OrbitError::Execution(message) => OrbitError::DeliveryRefused {
            cause: None,
            refusal: DeliveryRefusal::CompletionHeld,
            message,
        },
        other => other,
    })
}

/// The holds that stand whatever the rules say: an open operator decision and,
/// unless an operator approved the handoff, a recorded completion hold.
/// Someone else's merge or branch move answers neither, and neither does the
/// owner's own, so the attempt stops `when` it would have gone on and leaves
/// the task to settlement or the operator.
pub(super) fn standing_hold_stop<H: RunLifecycle + ReviewGate + ?Sized>(
    host: &H,
    context: &LandingPass,
    when: &str,
) -> Result<Option<OrbitError>, OrbitError> {
    let task = host.get_task(&context.task_id)?;
    task_hold_stop(host, context, &task, when, true)
}

/// [`standing_hold_stop`] on a `task` already read.
fn task_hold_stop<H: RunLifecycle + ReviewGate + ?Sized>(
    host: &H,
    context: &LandingPass,
    task: &Task,
    when: &str,
    include_recorded_hold: bool,
) -> Result<Option<OrbitError>, OrbitError> {
    let history = host.get_task_history(&context.task_id)?;
    let open = decision_requests_from_history(task, &history, None, chrono::Utc::now())
        .iter()
        .any(|request| request.state == DecisionRequestState::Open);
    let held = if open {
        Some("an operator decision is still open".to_string())
    } else if context.operator_approved || !include_recorded_hold {
        None
    } else {
        current_completion_hold(task.status, &history)
            .filter(|hold| context.approved_hold.as_ref() != Some(*hold))
            .map(CompletionHold::summary)
    };
    let Some(held) = held else {
        return Ok(None);
    };
    let reason = format!("the owner's landing stopped {when}: {held}");
    stop_held(host, context, &reason).map(Some)
}

/// A verified PR merged elsewhere answers a hold, while a decision is still open.
pub(super) fn delivered_elsewhere_decision_stop<H: RunLifecycle + ReviewGate + ?Sized>(
    host: &H,
    context: &LandingPass,
) -> Result<Option<OrbitError>, OrbitError> {
    let task = host.get_task(&context.task_id)?;
    task_hold_stop(
        host,
        context,
        &task,
        "before completing a delivery it did not merge",
        false,
    )
}

/// The standing holds and then the `completion.hold` rules on the accepted
/// diff, for a candidate found already delivered. A request this owner sent
/// was judged before it left, so an unresolved one asks nothing.
pub(super) fn delivered_elsewhere_hold<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    context: &LandingPass,
    run_id: &str,
) -> Result<Option<OrbitError>, OrbitError> {
    const WHEN: &str = "before completing a delivery it did not merge";
    if context.unresolved_merge_intent.is_some() {
        return Ok(None);
    }
    let task = host.get_task(&context.task_id)?;
    if let Some(held) = task_hold_stop(host, context, &task, WHEN, true)? {
        return Ok(Some(held));
    }
    if !completion_hold_enabled(context) {
        return Ok(None);
    }
    let rules = host.current_completion_hold_rules()?;
    if rules.is_empty() {
        return Ok(None);
    }
    let settings = host.run_settings();
    let env = &settings.execution.delivery;
    let workspace = &context.workspace_path;
    // A follower's commits may never have reached this checkout. Best effort:
    // a diff that still cannot be read holds under a `paths` rule.
    if has_origin(env, workspace) {
        let _ = refresh_from_origin(env, workspace, &context.candidate.source_branch);
    }
    let changed = candidate_commit_changed_paths(
        &Checkout::local(env, workspace),
        &context.candidate.base.commit,
        &context.candidate.candidate.commit,
    );
    rule_hold_stop(host, context, &task, &rules, &changed, run_id, WHEN)
}

/// Whether the provider reports the pull request's branch as behind its base,
/// which branch protection refuses until the branch is brought up to date.
pub(super) fn behind_base(status: &PullRequestStatus) -> bool {
    status
        .merge_state_status
        .as_deref()
        .is_some_and(|state| state.eq_ignore_ascii_case("BEHIND"))
}

pub(super) fn describe(state: &PrMergeState) -> String {
    match state {
        PrMergeState::Merged => "merged".to_string(),
        PrMergeState::Closed => "closed".to_string(),
        PrMergeState::Contradictory(reason) => format!("contradictory: {reason}"),
        PrMergeState::Blocked(reason) => format!("blocked: {reason}"),
        PrMergeState::Conflict => "conflict".to_string(),
        PrMergeState::Mergeable => "mergeable".to_string(),
        PrMergeState::Pending => "pending".to_string(),
    }
}
