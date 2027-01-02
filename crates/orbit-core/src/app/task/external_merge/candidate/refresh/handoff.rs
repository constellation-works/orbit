//! Read a task's claims for the handoff or released candidate that delivered it.

use orbit_store::TaskV2Store;
use orbit_store::contract::{
    AdmissionIdentity, AdmissionLookup, ClaimInspection, ExecutionClaimPhase,
};
use orbit_types::task::{Task, TaskHistoryEntry};
use orbit_types::workflow::current_completion_hold;
use orbit_types::workflow::handoff::{
    AcceptedHandoff, HandoffAuthorizationSource, HandoffDelivery, LandingAttempt,
    LandingAttemptState, LandingStartState, LandingStopEvidence,
};
use serde_json::Value;
use std::collections::BTreeMap;

use super::model::{
    RevokedHandoff, StandingCompletionHold, StandingTaskHold, UnsettledHandoffState,
};
use crate::app::port::TaskDistributed;
use crate::app::task;
use crate::app::task::TaskDistributedPort;
use crate::app::task::execution_claim_phase_label;
use crate::app::task::unsettled_claim_reason;
use crate::runtime::Stored;

/// Reads the accepted handoff and its landing authority and attempt for an
/// unsettled `claim`, refusing an unresolved merge intent. The caller has
/// already admitted the claim's phase and applies its own authority checks.
fn load_unsettled_handoff_state(
    tasks: &TaskV2Store,
    claim: &ClaimInspection,
    unsettled: &str,
) -> Result<UnsettledHandoffState, String> {
    let unreadable = |_| format!("{unsettled}, and its handoff cannot be read");
    let accepted = tasks
        .find_accepted_handoff(&claim.claim.claim_id)
        .map_err(unreadable)?
        .ok_or_else(|| format!("{unsettled}, and it has no accepted handoff"))?;
    if claim.unresolved_merge_intent.is_some() {
        return Err(format!(
            "{unsettled}, and its merge intent is unresolved; reconcile that merge first"
        ));
    }
    let authority = tasks
        .landing_start_requests()
        .map_err(unreadable)?
        .into_iter()
        .find(|request| request.handoff_id == accepted.handoff_id)
        .map(|request| request.state);
    let attempt = tasks
        .landing_attempts()
        .map_err(unreadable)?
        .into_iter()
        .find(|attempt| attempt.handoff_id == accepted.handoff_id);
    Ok(UnsettledHandoffState {
        accepted,
        authority,
        attempt,
    })
}

/// The task's unsettled claim when it is a held/stopped/revoked or
/// unapproved handoff with no live landing job owning it; `None` when it
/// has no unsettled claim; or why a live claim refuses refresh.
pub(super) fn refresh_handoff_with_claims(
    rt: &Stored,
    task: &Task,
    claims: Option<&[ClaimInspection]>,
) -> Result<Option<RevokedHandoff>, String> {
    let Some(claim) = task::unsettled_task_claim_with_claims(task, claims)? else {
        return Ok(None);
    };
    let unsettled = unsettled_claim_reason(&claim);
    if claim.claim.phase != ExecutionClaimPhase::HandedOff {
        return Err(format!(
            "{unsettled}; that live claim owns the delivery pull request"
        ));
    }
    let UnsettledHandoffState {
        accepted,
        authority,
        attempt,
    } = load_unsettled_handoff_state(rt.stores().tasks(), &claim, &unsettled)?;
    if attempt
        .as_ref()
        .is_some_and(|attempt| attempt.state == LandingAttemptState::Dispatched)
    {
        return Err(format!(
            "{unsettled}: an owner landing job is live on its pull request"
        ));
    }
    match authority {
        Some(LandingStartState::Completed) => {
            return Err(format!(
                "{unsettled}: its handoff's landing already completed"
            ));
        }
        Some(LandingStartState::Pending)
            if !attempt
                .as_ref()
                .is_some_and(|attempt| attempt.state == LandingAttemptState::Stopped) =>
        {
            return Err(format!(
                "{unsettled}: its handoff's owner landing is pending"
            ));
        }
        None | Some(LandingStartState::Revoked) | Some(LandingStartState::Pending) => {}
    }
    let retry_command = stopped_retry_command(rt, &accepted, attempt.as_ref());
    let operator_approved = operator_approved(rt, &accepted);
    let candidate = accepted.handoff.candidate.clone();
    let HandoffDelivery::PullRequest { number } = candidate.delivery else {
        return Err(format!(
            "{unsettled}: its handoff delivered no pull request"
        ));
    };
    Ok(Some(RevokedHandoff {
        claim_id: claim.claim.claim_id,
        handoff_id: accepted.handoff_id.clone(),
        pull_request: number,
        landing_branch: candidate.landing_branch.clone(),
        candidate: (authority == Some(LandingStartState::Pending)).then(|| candidate.clone()),
        accepted,
        operator_approved,
        stopped_reason: None,
        completion_hold: None,
        retry_command,
    }))
}

/// The task's unsettled claim as a stopped or revoked handoff that may
/// settle, `None` when it has no unsettled claim, or why its claim refuses.
pub(in crate::app::task::external_merge) fn revoked_handoff_with_claims(
    rt: &Stored,
    task: &Task,
    claims: Option<&[ClaimInspection]>,
) -> Result<Option<RevokedHandoff>, String> {
    merged_handoff_with_claims(rt, task, claims, false)
}

pub(super) fn merged_handoff_with_claims(
    rt: &Stored,
    task: &Task,
    claims: Option<&[ClaimInspection]>,
    post_merge: bool,
) -> Result<Option<RevokedHandoff>, String> {
    let Some(claim) = task::unsettled_task_claim_with_claims(task, claims)? else {
        return Ok(None);
    };
    let unsettled = unsettled_claim_reason(&claim);
    let phase = execution_claim_phase_label(claim.claim.phase);
    if claim.claim.phase != ExecutionClaimPhase::HandedOff {
        if post_merge {
            return Ok(None);
        }
        return Err(format!(
            "{unsettled}; that run lands or fails the task itself; if the attempt is over, \
             recover it with `orbit task recover-claim {} --phase {phase} --status blocked --reason <reason> \
             --request <key>` (see `orbit task recover-claim --help`)",
            claim.claim.claim_id
        ));
    }
    let UnsettledHandoffState {
        accepted,
        authority,
        attempt,
    } = load_unsettled_handoff_state(rt.stores().tasks(), &claim, &unsettled)?;
    match authority {
        Some(LandingStartState::Revoked) => {}
        None if post_merge => {}
        None => {
            return Err(format!(
                "{unsettled}: its handoff awaits completion approval, which completes it; \
                 to withdraw it instead, use `orbit task revoke-handoff {} --candidate \
                 <commit> --base <commit> --reason <reason> --request <key>`, then \
                 `orbit task recover-claim {} --phase {phase} --status blocked --reason <reason> --request \
                 <key>`",
                accepted.handoff_id, claim.claim.claim_id
            ));
        }
        Some(LandingStartState::Pending)
            if post_merge
                || attempt
                    .as_ref()
                    .is_some_and(|attempt| attempt.state == LandingAttemptState::Stopped) => {}
        Some(LandingStartState::Pending) => {
            return Err(format!(
                "{unsettled}: its handoff holds completion authority, and the owner's \
                 landing job completes it; to withdraw it instead, use `orbit task \
                 revoke-handoff {} --candidate <commit> --base <commit> --reason <reason> \
                 --request <key>`, then `orbit task recover-claim {} --phase {phase} --status blocked \
                 --reason <reason> --request <key>`",
                accepted.handoff_id, claim.claim.claim_id
            ));
        }
        Some(LandingStartState::Completed) => {
            return Err(format!(
                "{unsettled}: its handoff's landing already completed"
            ));
        }
    }
    if attempt
        .as_ref()
        .is_some_and(|attempt| attempt.state == LandingAttemptState::Dispatched)
    {
        return Err(format!(
            "{unsettled}: an owner landing job still carries its revoked handoff"
        ));
    }
    let retry_command = stopped_retry_command(rt, &accepted, attempt.as_ref());
    let operator_approved = operator_approved(rt, &accepted);
    let completion_hold = if authority == Some(LandingStartState::Pending) && !operator_approved {
        standing_completion_hold(rt, task, &claim, &accepted, attempt.as_ref(), &unsettled)?
    } else {
        None
    };
    let candidate = accepted.handoff.candidate.clone();
    let HandoffDelivery::PullRequest { number } = candidate.delivery else {
        return Err(format!(
            "{unsettled}: its revoked handoff delivered no pull request; recover the claim \
             to blocked or backlog with `orbit task recover-claim {} --phase {phase} --status blocked \
             --reason <reason> --request <key>`",
            claim.claim.claim_id
        ));
    };
    Ok(Some(RevokedHandoff {
        claim_id: claim.claim.claim_id,
        handoff_id: accepted.handoff_id.clone(),
        pull_request: number,
        landing_branch: candidate.landing_branch.clone(),
        candidate: (authority == Some(LandingStartState::Pending)).then(|| candidate.clone()),
        accepted,
        operator_approved,
        stopped_reason: (authority == Some(LandingStartState::Pending))
            .then(|| attempt.and_then(|attempt| attempt.evidence))
            .flatten()
            .map(|evidence| match LandingStopEvidence::parse(&evidence) {
                LandingStopEvidence::JsonString { decoded, .. } => decoded,
                other => other.operator_reason().to_string(),
            }),
        completion_hold,
        retry_command,
    }))
}

fn is_current_claim(history: &[TaskHistoryEntry], claim_id: &str) -> bool {
    history
        .iter()
        .rev()
        .find(|entry| entry.event == "pulled_by")
        .and_then(|entry| serde_json::from_str::<Value>(entry.note.as_deref()?).ok())
        .is_some_and(|note| note["claim_id"].as_str() == Some(claim_id))
}

fn standing_completion_hold(
    rt: &Stored,
    task: &Task,
    claim: &ClaimInspection,
    accepted: &AcceptedHandoff,
    attempt: Option<&LandingAttempt>,
    unsettled: &str,
) -> Result<Option<StandingCompletionHold>, String> {
    let history = task::get_task_history(rt, &task.id)
        .map_err(|error| format!("{unsettled}: its history cannot be read: {error}"))?;
    let Some(hold) = current_completion_hold(task.status, &history) else {
        return Ok(None);
    };
    let task_hold = task.hold.as_ref().map(|hold| StandingTaskHold {
        reason: hold.reason.clone(),
        until: hold.until.clone(),
        set_by: hold.set_by.clone(),
        release_command: format!("orbit task update {} --release-hold", task.id),
    });
    let coordination = rt.stores().task_coordination();
    let Ok(auth) = coordination.observe_current_landing_authorization(accepted) else {
        return Ok(Some(StandingCompletionHold {
            summary: hold.summary(),
            approve_and_merge: false,
            task_hold,
        }));
    };
    if matches!(auth.source, HandoffAuthorizationSource::Operator) {
        return Ok(None);
    }
    let approval = coordination.observe_approved_completion_hold(&auth);
    if matches!(&approval, Ok(Some(approved)) if approved == hold) {
        return Ok(None);
    }
    let approve_and_merge = matches!(approval, Ok(None))
        && is_current_claim(&history, &claim.claim.claim_id)
        && !claim.landing_invalidated
        && claim.unresolved_merge_intent.is_none()
        && task.hold.is_none()
        && matches!(
            accepted.handoff.candidate.delivery,
            HandoffDelivery::PullRequest { .. }
        )
        && matches!(
            &auth.source,
            HandoffAuthorizationSource::OwnerPolicy { reference }
                if TaskDistributed(rt.base())
                    .external_merge_completion_authority()
                    .as_ref()
                    == Some(reference)
        )
        && attempt.is_some_and(|attempt| {
            attempt.state == LandingAttemptState::Stopped
                && attempt.job_run_id.as_ref() == Some(&hold.run_id)
        });
    Ok(Some(StandingCompletionHold {
        summary: hold.summary(),
        approve_and_merge,
        task_hold,
    }))
}

/// Whether the handoff's standing completion authority is an operator's own
/// approval. Absent, revoked or unreadable authority is not.
pub(crate) fn operator_approved(rt: &Stored, accepted: &AcceptedHandoff) -> bool {
    rt.stores()
        .task_coordination()
        .current_landing_authorization(accepted)
        .is_ok_and(|authorization| {
            matches!(authorization.source, HandoffAuthorizationSource::Operator)
        })
}

/// The retry command a stopped handoff's refusal names on this owner.
fn stopped_retry_command(
    rt: &Stored,
    accepted: &AcceptedHandoff,
    attempt: Option<&LandingAttempt>,
) -> String {
    let workspace = rt
        .base()
        .workspace_id()
        .unwrap_or_else(|_| "<owner-workspace-id>".into());
    let landing = attempt.and_then(|attempt| task::StoppedLanding::of(accepted, attempt));
    task::retry_handoff_command(&workspace, landing.as_ref())
}

/// PRs kept with this task's released or failed claim candidates. The
/// original admission must still prove which branch each claim targeted;
/// missing, expired or unreadable receipts contribute no authority.
pub(in crate::app::task::external_merge::candidate) fn released_claim_pull_requests_with_claims(
    tasks: &TaskV2Store,
    task_id: &str,
    claims: Option<&[ClaimInspection]>,
) -> BTreeMap<u64, String> {
    let Some(claims) = claims else {
        return BTreeMap::new();
    };
    claims
        .iter()
        .filter(|state| {
            state.claim.task_id == task_id
                && matches!(
                    state.claim.phase,
                    ExecutionClaimPhase::Revoked | ExecutionClaimPhase::Failed
                )
        })
        .filter_map(|state| {
            let number = state
                .preserved_candidate
                .as_ref()?
                .candidate
                .pull_request
                .as_ref()?
                .parse::<u64>()
                .ok()?;
            let claim = state.claim.clone();
            let AdmissionLookup::Found { receipt, .. } = tasks
                .lookup_admission(
                    &AdmissionIdentity::trusted_local(claim.executed_on.clone()),
                    &claim.request_id,
                )
                .ok()?
            else {
                return None;
            };
            let original = receipt.claim.as_ref()?;
            if original.claim_id != claim.claim_id
                || original.task_id != task_id
                || original.request_id != claim.request_id
                || original.executed_on != claim.executed_on
                || receipt.machine_id != claim.executed_on.machine_id
                || receipt.request.request_id != claim.request_id
                || receipt.request.ship.landing_branch.trim().is_empty()
            {
                return None;
            }
            Some((number, receipt.request.ship.landing_branch))
        })
        .collect()
}
