//! The owner state a landing activity runs against, and the steps it records.

use orbit_common::OrbitError;
use orbit_engine::{HandoffLandingContext, HandoffLandingStep, HandoffLandingUpdate};
use orbit_store::contract::{ClaimMutation, HandoffObservation, LandingStopDisposition};
use orbit_types::workflow::handoff::HandoffDelivery;
use orbit_types::workflow::handoff::{AcceptedHandoff, HandoffAuthorizationSource};
use serde_json::{Value, json};

use super::attempt;
use super::attempt::missing_attempt;
use crate::app::task;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::unit::distributed::{
    admission_claims, observe_landing_handoff, owner_completion_authority,
};

/// The owner state one landing attempt runs against.
///
/// Everything here is owner-held: the accepted candidate identity and the
/// merge intent this owner has not resolved. The activity treats none of it
/// as evidence that anything merged.
pub(crate) fn handoff_landing_context(
    rt: &Stored,
    handoff_id: &str,
) -> Result<HandoffLandingContext, OrbitError> {
    rt.ensure_coordination_task_write_permitted()?;
    let (claim, accepted) = task::landing_claim(rt, handoff_id)?;
    // [ORB-15677] The hosted checks the accepted review owed the owner,
    // read from the certificate the handoff pinned and acceptance judged.
    let owed_hosted_checks = admission_claims(rt)?
        .accepted_review_certificate(&accepted.handoff.claim_id)?
        .map(|certificate| {
            certificate
                .owner_owed_evidence
                .into_iter()
                .filter_map(|owed| owed.hosted_check)
                .collect()
        })
        .unwrap_or_default();
    // [ORB-16890] A task that already returned to the backlog for a
    // landing repair has spent its automatic repair too.
    let requeued = orbit_types::workflow::handoff::landing_repairs_spent(
        task::get_task_history(rt, &accepted.handoff.task_id)?
            .iter()
            .map(|entry| entry.event.as_str()),
    ) > 0;
    let task = task::get_task(rt, &accepted.handoff.task_id)?;
    let security_state_review_required =
        orbit_types::task::requires_security_state_review(&task.tags);
    let current_pr = match accepted.handoff.candidate.delivery {
        HandoffDelivery::PullRequest { number } => Some(number),
        _ => None,
    };
    let earlier_recorded_pull_requests = task::recorded_pull_requests(rt, &task)
        .into_iter()
        .filter(|number| Some(*number) != current_pr)
        .collect();
    let claims = admission_claims(rt)?;
    let authorization = claims.current_landing_authorization(&accepted)?;
    Ok(HandoffLandingContext {
        approved_hold: claims.approved_completion_hold(&authorization)?,
        operator_approved: matches!(authorization.source, HandoffAuthorizationSource::Operator),
        security_state_review_required,
        handoff_id: accepted.handoff_id,
        task_id: accepted.handoff.task_id,
        claim_id: accepted.handoff.claim_id,
        producing_run_id: accepted.handoff.run_id,
        candidate: accepted.handoff.candidate,
        unresolved_merge_intent: claim.unresolved_merge_intent,
        workspace_path: rt.base().paths().repo_root.clone(),
        owed_hosted_checks,
        // [ORB-15956] A repair claim has spent the one automatic repair.
        automatic_repair_spent: claim.claim.repair.is_some() || requeued,
        automatic_retries_spent: attempt::landing_attempt(rt, handoff_id)?
            .is_some_and(|attempt| attempt.automatic_retries_spent()),
        owner_distributed_completion_done: owner_completion_authority(rt.base()).is_some(),
        earlier_recorded_pull_requests,
    })
}

/// Record one landing step from the activity that observed it.
///
/// The observation is accepted only when it matches the accepted candidate
/// exactly; a changed repository, branch, head or base refuses here instead
/// of reaching an external merge. The required validation commands are the
/// owner's own, captured at acceptance — never anything the step supplied.
pub(crate) fn record_handoff_landing(
    rt: &Run,
    update: &HandoffLandingUpdate,
) -> Result<(), OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let (claim, accepted) = task::landing_claim(rt.stored(), &update.handoff_id)?;
    let mut context = attempt::landing_invocation(rt.base(), &claim);
    let attempt = attempt::landing_attempt(rt.stored(), &update.handoff_id)?
        .ok_or_else(|| missing_attempt(&update.handoff_id))?
        .attempt;
    let completing = matches!(update.step, HandoffLandingStep::Complete);
    let previous_task = completing
        .then(|| task::get_task(rt.stored(), &accepted.handoff.task_id))
        .transpose()?;
    // Retain the exact delivery identity in the durable completion note,
    // including paths with no external merge, so failed friction writes
    // can retry later without consulting mutable refs or the provider.
    let mut evidence = update.evidence.clone();
    if completing && let Ok(mut value @ Value::Object(_)) = serde_json::from_str::<Value>(&evidence)
    {
        let candidate = &accepted.handoff.candidate;
        let (commit, pr) = match &candidate.delivery {
            HandoffDelivery::PullRequest { number } => (
                value
                    .pointer("/delivery/merge_commit")
                    .and_then(Value::as_str),
                Some(*number),
            ),
            HandoffDelivery::LocalCandidate => (Some(candidate.candidate.commit.as_str()), None),
            HandoffDelivery::AlreadyLanded {
                covering_commit, ..
            } => (Some(covering_commit.as_str()), None),
            HandoffDelivery::NoDiff { .. } => (Some(candidate.base.commit.as_str()), None),
        };
        if let Some(commit) = commit {
            let resolution = json!({"commit": commit, "pr_number": pr});
            value["friction_resolution"] = resolution;
            evidence = value.to_string();
        }
    }
    // Every landing mutation id is scoped to the attempt that performs it.
    // The store refuses a replayed unresolved merge intent outright — a
    // persisted send intent is uncertainty, never permission to send again —
    // so an id held stable across attempts would let one failed merge
    // wedge the handoff forever: the next attempt reconciles the intent,
    // then can never publish a fresh one. Scoping keeps that refusal exactly
    // where it belongs, inside the attempt that published.
    let (mutation_id, mutation) = match &update.step {
        HandoffLandingStep::PublishIntent { intent_id } => (
            format!("landing-intent:{intent_id}:{attempt}"),
            ClaimMutation::MergeIntent {
                intent_id: intent_id.clone(),
                resolved: false,
                evidence: update.evidence.clone(),
            },
        ),
        HandoffLandingStep::ResolveIntent { intent_id, merged } => (
            format!("landing-resolve:{intent_id}:{merged}:{attempt}"),
            ClaimMutation::MergeIntent {
                intent_id: intent_id.clone(),
                resolved: true,
                evidence: update.evidence.clone(),
            },
        ),
        HandoffLandingStep::Complete => (
            format!("landing-complete:{}:{attempt}", update.handoff_id),
            ClaimMutation::CompleteLanding {
                handoff_id: update.handoff_id.clone(),
                evidence,
            },
        ),
        HandoffLandingStep::Stop { repairable } => (
            format!("landing-stop:{}:{attempt}", update.handoff_id),
            ClaimMutation::StopLanding {
                handoff_id: update.handoff_id.clone(),
                reason: update.evidence.clone(),
                disposition: if *repairable {
                    LandingStopDisposition::Repair
                } else {
                    LandingStopDisposition::Hold
                },
            },
        ),
        HandoffLandingStep::StopForRequeue => (
            format!("landing-stop:{}:{attempt}", update.handoff_id),
            ClaimMutation::StopLanding {
                handoff_id: update.handoff_id.clone(),
                reason: update.evidence.clone(),
                disposition: LandingStopDisposition::Requeue,
            },
        ),
    };
    // Settled claims can only replay a recorded mutation: the store checks
    // its receipt before refusing fresh mutations as stale. Let that check
    // run without re-observing a NoDiff admission receipt, which may already
    // be compacted. Unsettled claims still need the full authority recheck.
    if claim.claim.phase.is_unsettled()
        && matches!(
            update.step,
            HandoffLandingStep::PublishIntent { .. } | HandoffLandingStep::Complete
        )
    {
        context = context.with_handoff_observation(landing_observation(rt, update, &accepted)?);
    }
    if claim.claim.phase.is_unsettled()
        && matches!(
            update.step,
            HandoffLandingStep::ResolveIntent { merged: true, .. }
        )
    {
        task::verify_owner_handoff_merge(rt, &accepted, &update.evidence)?;
    }
    let verified = if claim.claim.phase.is_unsettled()
        && let Some(task) = previous_task.as_ref()
    {
        task::close_owner_merged_handoff(rt, task, &accepted, &update.evidence)?
    } else {
        None
    };
    if let (Some(close), Some(task)) = (verified, previous_task.as_ref()) {
        let context = context.with_verified_merge_close(close);
        task::mutate_execution_claim_guarded(
            rt.host(),
            Some(&context),
            &mutation_id,
            &mutation,
            || task::check_verified_close(rt, task),
        )?;
    } else {
        task::mutate_execution_claim(rt.host(), Some(&context), &mutation_id, &mutation)?;
    }
    if let Some(previous_task) = previous_task {
        let task = task::get_task(rt.stored(), &previous_task.id)?;
        task::record_resolves_side_effects(rt, previous_task.status, &task);
    }
    Ok(())
}

/// Record that the live attempt of `handoff_id` waits for its base, as
/// a claim-scoped history event. The same reason replays its receipt.
pub(crate) fn record_handoff_landing_wait(
    rt: &Host,
    handoff_id: &str,
    reason: &str,
) -> Result<(), OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let (claim, _) = task::landing_claim(rt.stored(), handoff_id)?;
    let context = attempt::landing_invocation(rt.base(), &claim);
    let attempt = attempt::landing_attempt(rt.stored(), handoff_id)?
        .ok_or_else(|| missing_attempt(handoff_id))?
        .attempt;
    let digest = orbit_common::security::release::sha256_hex(reason.as_bytes());
    task::mutate_execution_claim(
        rt,
        Some(&context),
        &format!("landing-wait:{handoff_id}:{attempt}:{digest}"),
        &ClaimMutation::RecordLandingWait {
            handoff_id: handoff_id.to_string(),
            reason: reason.to_string(),
        },
    )?;
    Ok(())
}

/// Append a narrowly permitted CI observation through the current landing
/// claim. The store validates both the event and the live attempt.
pub(crate) fn record_handoff_landing_history(
    rt: &Host,
    handoff_id: &str,
    event: &str,
    note: &str,
) -> Result<(), OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let (claim, _) = task::landing_claim(rt.stored(), handoff_id)?;
    let context = attempt::landing_invocation(rt.base(), &claim);
    let attempt = attempt::landing_attempt(rt.stored(), handoff_id)?
        .ok_or_else(|| missing_attempt(handoff_id))?
        .attempt;
    let digest = orbit_common::security::release::sha256_hex(note.as_bytes());
    task::mutate_execution_claim(
        rt,
        Some(&context),
        &format!("landing-history:{handoff_id}:{attempt}:{event}:{digest}"),
        &ClaimMutation::RecordLandingHistory {
            handoff_id: handoff_id.to_string(),
            event: event.to_string(),
            note: note.to_string(),
            decision: None,
        },
    )?;
    Ok(())
}

/// [ORB-24233] Record the completion hold of a live landing attempt through
/// its claim: the `completion_held` history entry and the system comment.
/// The store admits it only while the claim is handed off to that attempt,
/// so the owner's landing never sends an unscoped task write.
pub(crate) fn record_handoff_landing_completion_hold(
    rt: &Host,
    handoff_id: &str,
    history: &orbit_types::task::TaskHistoryEntry,
    comment: &str,
) -> Result<(), OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let (claim, _) = task::landing_claim(rt.stored(), handoff_id)?;
    let context = attempt::landing_invocation(rt.base(), &claim);
    let attempt = attempt::landing_attempt(rt.stored(), handoff_id)?
        .ok_or_else(|| missing_attempt(handoff_id))?
        .attempt;
    let digest = orbit_common::security::release::sha256_hex(comment.as_bytes());
    task::mutate_execution_claim(
        rt,
        Some(&context),
        &format!("landing-completion-hold:{handoff_id}:{attempt}:{digest}"),
        &ClaimMutation::RecordLandingCompletionHold {
            handoff_id: handoff_id.to_string(),
            history: history.clone(),
            comment: comment.to_string(),
        },
    )?;
    Ok(())
}

fn landing_observation(
    rt: &Run,
    update: &HandoffLandingUpdate,
    accepted: &AcceptedHandoff,
) -> Result<HandoffObservation, OrbitError> {
    let observed = update.observed.as_ref().ok_or_else(|| {
        OrbitError::InvalidInput(
            "landing authority decisions require an owner candidate observation".to_string(),
        )
    })?;
    if *observed != accepted.handoff.candidate {
        return Err(OrbitError::InvalidInput(format!(
            "observed candidate for handoff '{}' is not the accepted one; landing stops \
             until a fresh validated handoff replaces it",
            update.handoff_id
        )));
    }
    if matches!(
        accepted.handoff.candidate.delivery,
        orbit_types::workflow::handoff::HandoffDelivery::NoDiff { .. }
    ) {
        // Completion re-runs the same base and verifier-report checks as
        // acceptance, including current owner-required validation policy.
        return observe_landing_handoff(rt, &accepted.handoff);
    }
    Ok(HandoffObservation {
        footprint_widening: accepted.handoff.footprint_widening.clone(),
        candidate: accepted.handoff.candidate.clone(),
        required_commands: accepted.required_commands.clone(),
        owner_completion_authority: owner_completion_authority(rt.base()),
        // Acceptance observed the review's base and repository; the store
        // rechecks the review evidence the handoff pinned without them.
        review: None,
        // Acceptance ran the known-red bases; landing rechecks the logs.
        known_red: Vec::new(),
        light_delivery: task::owner_light_delivery(
            rt,
            &accepted.handoff.task_id,
            &accepted.handoff.candidate,
        )?,
    })
}
