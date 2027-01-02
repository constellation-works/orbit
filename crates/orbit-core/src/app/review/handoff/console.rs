//! The owner operator console: claim provenance reads and the operator
//! entry points that settle a handoff.

use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_store::contract::{
    ClaimInspection, ClaimInvocation, ClaimMutation, ExecutionClaimPhase, HandoffObservation,
};
use orbit_types::task::TaskStatus;
use orbit_types::workflow::handoff::AcceptedHandoff;
use std::collections::HashMap;

use super::candidate::ExpectedCandidate;
use super::console_json::{
    claim_json, handoff_json, mutation_json, phase_from_label, settled_claim_summary_json,
};
use super::inspection::{ClaimFacts, ClaimInspectionProfile, OwnerClaimRead, inspect_owner_claims};
use crate::app::port::JobDrain;
use crate::app::review::DISTRIBUTED_MUTATION_ENTRY_POINTS_ENABLED;
use crate::app::review::operator_input;
use crate::app::run::JobDrainPort;
use crate::app::task;
use crate::app::task::claim_recovery_targets;
use crate::app::task::ensure_claim_recovery_target;
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

// ---------------------------------------------------------------------------
// Owner operator console [ORB-12516]
// ---------------------------------------------------------------------------
//
// One read projection and three operator entry points, so an authorized owner
// surface (today: the dashboard) can inspect claim provenance and settle a
// handoff without reaching into `orbit-store` itself. The adapter crates above
// Core cannot depend on the store — `ClaimInvocation` and `HandoffObservation`
// are deliberately not constructible from outside trusted runtime code — so the
// observation each approval commits is rebuilt *here*, from the owner's own
// accepted record, and the caller's candidate is only ever an expectation that
// must match it.
//
// Nothing here is a second lifecycle engine: every mutation ends in the same
// `approve_task_handoff` / `revoke_task_handoff` / `ClaimMutation::Recover`
// transaction the landing consumer uses, and every refusal is the store's.

/// Response shape version of [`distributed_claim_console_filtered`].
pub(crate) const HANDOFF_CONSOLE_SCHEMA: u32 = 1;

/// What a recovery's caller observed of the claim it recovers: the phase it
/// saw and, when it judged the claim from a snapshot, that snapshot's
/// last-event time and leaf observation. A bare phase label observes the
/// phase only.
pub struct ObservedClaim<'a> {
    phase: &'a str,
    updated_at: Option<&'a str>,
    leaf_observation: Option<Option<&'a orbit_store::contract::LeafObservation>>,
}

impl<'a> ObservedClaim<'a> {
    /// Pin the recovery to `inspected` (both its claim event timestamp and its
    /// separate leaf-observation row) as well as to `phase`.
    pub fn inspected(phase: &'a str, inspected: &'a ClaimInspection) -> Self {
        Self {
            phase,
            updated_at: Some(&inspected.updated_at),
            leaf_observation: Some(inspected.leaf_observation.as_ref()),
        }
    }
}

impl<'a> From<&'a str> for ObservedClaim<'a> {
    fn from(phase: &'a str) -> Self {
        Self {
            phase,
            updated_at: None,
            leaf_observation: None,
        }
    }
}

impl<'a> From<&'a String> for ObservedClaim<'a> {
    fn from(phase: &'a String) -> Self {
        phase.as_str().into()
    }
}

/// Claim lifecycle states selected by the owner's read-only console.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DistributedClaimState {
    /// Claims that still hold execution authority or a protected footprint.
    Active,
    /// Claims whose execution lifecycle has settled.
    Settled,
    /// Both active and settled claims.
    All,
}

/// Why an owner console read or action was refused before the store saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffConsoleRefusal {
    /// This checkout is a replica; the owner machine serves claim state.
    ReplicaCheckout,
    /// No claim currently carries this handoff or claim id.
    NotCurrent,
    /// The caller's expected identity is not the one the owner holds.
    Stale,
    /// A merge intent was recorded externally and has not been reconciled.
    UncertainMerge,
}

impl HandoffConsoleRefusal {
    /// The console refusal for an owner claim refusal of `kind`, or `None`
    /// for a kind no console read or action answers for.
    ///
    /// Every fencing failure reads as stale, and an unreconciled external send
    /// is named separately, because the two need different operator responses:
    /// refresh, versus reconcile the merge first.
    pub fn for_claim_refusal(kind: ClaimRefusalKind) -> Option<Self> {
        let refusal = match kind {
            ClaimRefusalKind::StaleClaim
            | ClaimRefusalKind::HandoffCandidateMismatch
            | ClaimRefusalKind::HandoffIdentityMismatch
            | ClaimRefusalKind::ValidationRequirementsChanged
            | ClaimRefusalKind::LandingAuthorityRevoked
            | ClaimRefusalKind::HandoffAlreadyLanded => Self::Stale,
            ClaimRefusalKind::NotCurrent => Self::NotCurrent,
            ClaimRefusalKind::UnresolvedMergeIntent
            | ClaimRefusalKind::MergeIntentReplayUnreconciled => Self::UncertainMerge,
            ClaimRefusalKind::FootprintOverlap | ClaimRefusalKind::ActiveClaim => return None,
        };
        Some(refusal)
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::ReplicaCheckout => "replica_checkout",
            Self::NotCurrent => "handoff_not_current",
            Self::Stale => "stale_claim",
            Self::UncertainMerge => "uncertain_merge_intent",
        }
    }
}

/// Classify a refusal one of this runtime's console reads or actions
/// returned, for the console to surface verbatim to an operator.
///
/// Decided from the error's variant and this runtime's role, never from
/// its text: a capability refusal here is the replica-checkout refusal
/// exactly when this runtime is a replica, and an owner claim refusal maps
/// by its kind.
pub fn handoff_console_refusal(rt: &Base, error: &OrbitError) -> Option<HandoffConsoleRefusal> {
    if matches!(error, OrbitError::CapabilityRefused(_)) && rt.replica_owner_machine().is_some() {
        return Some(HandoffConsoleRefusal::ReplicaCheckout);
    }
    error
        .claim_refusal()
        .and_then(HandoffConsoleRefusal::for_claim_refusal)
}

#[cfg(feature = "test-support")]
/// Read-only owner view of every live claim, its execution provenance, its
/// accepted handoff and that handoff's authority and landing state.
///
/// Creates nothing. A replica checkout is answered rather than errored — it
/// simply reports that the owner machine holds this state — so a dashboard
/// switching workspaces renders an honest empty view instead of a fault.
/// Every diagnostic here is a diagnostic: an expired reservation, an absent
/// owner-local run and a claim's age are *not* evidence that the attempt
/// died, and the projection never labels them as revocation.
pub fn distributed_claim_console(rt: &Run) -> Result<serde_json::Value, OrbitError> {
    distributed_claim_console_filtered_at(
        rt,
        None,
        DistributedClaimState::All,
        true,
        chrono::Utc::now(),
    )
}

/// Read the owner claim console with bounded task and lifecycle selection.
/// Settled claims are compact summaries unless `detail` is true.
pub fn distributed_claim_console_filtered(
    rt: &Run,
    task_id: Option<&str>,
    state: DistributedClaimState,
    detail: bool,
) -> Result<serde_json::Value, OrbitError> {
    distributed_claim_console_filtered_at(rt, task_id, state, detail, chrono::Utc::now())
}

fn distributed_claim_console_filtered_at(
    rt: &Run,
    task_id: Option<&str>,
    state: DistributedClaimState,
    detail: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<serde_json::Value, OrbitError> {
    let profile = ClaimInspectionProfile::DashboardConsole {
        task_id,
        state,
        detail,
    };
    let claims = match inspect_owner_claims(rt.stored(), profile)? {
        OwnerClaimRead::Owner(claims) => claims,
        OwnerClaimRead::Replica(error) => {
            return Ok(serde_json::json!({
                "schema_version": HANDOFF_CONSOLE_SCHEMA,
                "owner_workspace": false,
                "refusal": HandoffConsoleRefusal::ReplicaCheckout.code(),
                "refusal_detail": error.to_string(),
                "distributed_execution_enabled":
                    DISTRIBUTED_MUTATION_ENTRY_POINTS_ENABLED,
                "claims": Vec::<serde_json::Value>::new(),
            }));
        }
    };
    let local_machine = rt
        .stored()
        .automation_machine_identity()
        .map(str::to_string);

    // Read accepted handoffs once and join in memory. The old projection did
    // one indexed store read per claim and linearly searched landing records
    // twice for each accepted handoff.
    let needs_detail = claims
        .iter()
        .any(|claim| claim.claim.phase.is_unsettled() || detail);
    let accepted = if needs_detail {
        rt.stored().stores().tasks().accepted_handoffs()?
    } else {
        Vec::new()
    };
    let accepted_by_claim = accepted
        .iter()
        .map(|accepted| (accepted.handoff.claim_id.as_str(), accepted))
        .collect::<HashMap<_, _>>();
    let has_selected_handoffs = claims.iter().any(|claim| {
        (claim.claim.phase.is_unsettled() || detail)
            && accepted_by_claim.contains_key(claim.claim.claim_id.as_str())
    });
    let requests = if has_selected_handoffs {
        rt.stored().stores().tasks().landing_start_requests()?
    } else {
        Vec::new()
    };
    let requests_by_handoff = requests
        .iter()
        .map(|request| (request.handoff_id.as_str(), request))
        .collect::<HashMap<_, _>>();
    let attempts = if has_selected_handoffs {
        rt.stored().stores().tasks().landing_attempts()?
    } else {
        Vec::new()
    };
    let attempts_by_handoff = attempts
        .iter()
        .map(|attempt| (attempt.handoff_id.as_str(), attempt))
        .collect::<HashMap<_, _>>();

    let awaiting_cache = claims
        .iter()
        .any(|claim| claim.claim.phase == ExecutionClaimPhase::HandedOff)
        .then(|| task::AwaitingApprovalCache::load(rt));

    let mut rows = Vec::with_capacity(claims.len());
    for claim in &claims {
        let facts = ClaimFacts::of(claim, now);
        if !facts.unsettled() && !detail {
            rows.push(settled_claim_summary_json(&facts));
            continue;
        }
        let handoff = accepted_by_claim
            .get(claim.claim.claim_id.as_str())
            .map(|accepted| {
                let request = requests_by_handoff
                    .get(accepted.handoff_id.as_str())
                    .copied();
                let attempt = attempts_by_handoff
                    .get(accepted.handoff_id.as_str())
                    .copied();
                handoff_json(
                    accepted,
                    request,
                    attempt,
                    claim.unresolved_merge_intent.as_deref(),
                    task::operator_approved(rt.stored(), accepted),
                )
            });
        let mut row = claim_json(claim, &facts, handoff, local_machine.as_deref());
        let current = claim_is_current_on_task(rt.stored(), claim);
        row["current"] = serde_json::json!(current);
        row["recover_targets"] = claim_recover_targets_json(rt, claim, current)?;
        // Set `awaiting_approval` only when the cache agrees with current local
        // records so an absent, unreadable, or stale observation is never
        // reported as proof that a recorded completion hold ended.
        if facts.phase == ExecutionClaimPhase::HandedOff
            && let Some(cache) = &awaiting_cache
            && let (Ok(task), Ok(history)) = (
                task::get_task(rt.stored(), &claim.claim.task_id),
                task::get_task_history(rt.stored(), &claim.claim.task_id),
            )
        {
            if let Some(awaiting) = cache.get_json(rt, &task, &history) {
                row["awaiting_approval"] = awaiting;
            }
            if current
                && !claim.landing_invalidated
                && claim.unresolved_merge_intent.is_none()
                && task.hold.is_none()
                && let Some(hold) =
                    orbit_types::workflow::current_completion_hold(task.status, &history)
                && let Some(accepted) = accepted_by_claim.get(claim.claim.claim_id.as_str())
                && let Some(attempt) = attempts_by_handoff.get(accepted.handoff_id.as_str())
                && let orbit_types::workflow::handoff::HandoffDelivery::PullRequest { number } =
                    accepted.handoff.candidate.delivery
                && let Ok(owner) = JobDrain(rt).owner_task_coordination()
                && let Ok(auth) = owner.current_landing_authorization(accepted)
                && let orbit_types::workflow::handoff::HandoffAuthorizationSource::OwnerPolicy {
                    reference,
                } = &auth.source
                && JobDrain(rt).handoff_completion_authority().as_ref() == Some(reference)
                && let Ok(approval) = owner.approved_completion_hold(&auth)
            {
                if approval.as_ref() == Some(hold) {
                    row["hold_approved"] = serde_json::json!(true);
                } else if approval.is_some() {
                    row["remaining_hold"] = serde_json::json!(hold);
                } else if attempt.state
                    == orbit_types::workflow::handoff::LandingAttemptState::Stopped
                    && attempt.job_run_id.as_ref() == Some(&hold.run_id)
                {
                    row["held_pull_request"] =
                        serde_json::json!({"number":number,"attempt":attempt.attempt,"hold":hold});
                }
            }
        }
        rows.push(row);
    }

    Ok(serde_json::json!({
        "schema_version": HANDOFF_CONSOLE_SCHEMA,
        "owner_workspace": true,
        "refusal": serde_json::Value::Null,
        "refusal_detail": serde_json::Value::Null,
        "distributed_execution_enabled":
            DISTRIBUTED_MUTATION_ENTRY_POINTS_ENABLED,
        // `review` asks an operator to approve every handoff; `done` lands it.
        "distributed_completion": rt.stored().base().workflow_distributed_completion(),
        "owner_delivery": task_id
            .filter(|_| detail && !rows.iter().any(|row| row["current"] == true))
            .and_then(|id| task::owner_approval::card(rt, id)),
        "claims": rows,
    }))
}

#[cfg(feature = "test-support")]
/// Approve one named handoff as the owner operator.
///
/// `expected` pins what the operator was looking at. It is compared against
/// the owner's stored record and then discarded: the candidate and the
/// required-command list that reach the store come from the accepted
/// handoff, so a manipulated payload cannot widen what is approved. The
/// store rechecks the authorization, the candidate and the digest-pinned
/// validation evidence inside the same transaction.
pub fn approve_handoff_as_operator(
    rt: &Run,
    handoff_id: &str,
    expected: &ExpectedCandidate,
    approver: &str,
    request_id: &str,
) -> Result<serde_json::Value, OrbitError> {
    approve_dashboard_handoff(rt, handoff_id, expected, approver, request_id, None)
}

pub(in crate::app::review) fn approve_dashboard_handoff(
    rt: &Run,
    handoff_id: &str,
    expected: &ExpectedCandidate,
    approver: &str,
    request_id: &str,
    held_pull_request: Option<Box<orbit_types::workflow::handoff::HeldPullRequest>>,
) -> Result<serde_json::Value, OrbitError> {
    let (claim, accepted) = console_handoff(rt.stored(), handoff_id)?;
    expected.check(&accepted.handoff.candidate)?;
    let context = ClaimInvocation::trusted_operator(
        claim.claim.task_id.clone(),
        claim.claim.claim_id.clone(),
        approver.to_string(),
    );
    let candidate = accepted.handoff.candidate.clone();
    let handoff_id = accepted.handoff_id.clone();
    let approval = match held_pull_request {
        Some(shown) => ClaimMutation::ApproveHeldPullRequest {
            handoff_id,
            candidate,
            shown,
        },
        None => ClaimMutation::ApproveHandoff {
            handoff_id,
            candidate,
        },
    };
    if let ClaimMutation::ApproveHeldPullRequest { shown, .. } = &approval {
        rt.stored().ensure_coordination_task_write_permitted()?;
        if let Some(receipt) = JobDrain(rt)
            .owner_task_coordination()?
            .held_approval_receipt(&context, request_id, &approval)?
        {
            super::accept::dispatch_approval(rt, &approval);
            return Ok(mutation_json(&accepted.handoff_id, &receipt));
        }
        let candidate = &accepted.handoff.candidate;
        let stale = || OrbitError::claim_refused(ClaimRefusalKind::StaleClaim);
        if !claim_is_current_on_task(rt.stored(), &claim)
            || candidate.delivery
                != (orbit_types::workflow::handoff::HandoffDelivery::PullRequest {
                    number: shown.number,
                })
        {
            return Err(stale());
        }
        // A press cannot settle a merge that already happened. Observe outside
        // admission; the normal landing job pins the live version again.
        let pull = rt
            .host()
            .task_pr_forge()
            .handoff_landing_pull_request(&rt.base().paths().repo_root, shown.number)?
            .ok_or_else(stale)?;
        if pull.draft
            || pull.blockers.pull.number != shown.number
            || pull.blockers.head_sha != candidate.candidate.commit
            || pull.blockers.pull.head_branch != candidate.source_branch
            || pull.base_branch != candidate.landing_branch
        {
            return Err(stale());
        }
    }
    let observation = HandoffObservation {
        footprint_widening: accepted.handoff.footprint_widening.clone(),
        candidate: accepted.handoff.candidate.clone(),
        required_commands: accepted.required_commands.clone(),
        owner_completion_authority: JobDrain(rt).handoff_completion_authority(),
        // Acceptance observed the review's base and repository; the store
        // rechecks the review evidence the handoff pinned without them.
        review: None,
        // Acceptance ran the known-red bases; approval rechecks the logs.
        known_red: Vec::new(),
        light_delivery: task::owner_light_delivery(
            rt,
            &accepted.handoff.task_id,
            &accepted.handoff.candidate,
        )?,
    };
    let result =
        super::accept::approve_task_handoff(rt, &context, request_id, &approval, observation)?;
    Ok(mutation_json(&accepted.handoff_id, &result))
}

/// Withdraw completion authority for one named handoff. The task stays in
/// `review`: revocation cancels the pending landing request, it does not
/// decide what happens to the work.
pub fn revoke_handoff_as_operator(
    rt: &Host,
    handoff_id: &str,
    expected: &ExpectedCandidate,
    actor: &str,
    reason: &str,
    replay_scope: &str,
    request_key: &str,
) -> Result<serde_json::Value, OrbitError> {
    let reason = operator_input::reason(reason, "revoking completion authority")?;
    let request_key = operator_input::replay_key(request_key)?;
    let request_id = operator_input::scoped_replay_key(replay_scope, handoff_id, &request_key);
    let expected = ExpectedCandidate {
        candidate_commit: expected.candidate_commit.trim().to_string(),
        base_commit: expected.base_commit.trim().to_string(),
    };
    let (claim, accepted) = console_handoff(rt.stored(), handoff_id)?;
    expected.check(&accepted.handoff.candidate)?;
    let context = ClaimInvocation::trusted_operator(
        claim.claim.task_id.clone(),
        claim.claim.claim_id.clone(),
        actor.to_string(),
    );
    let result = super::accept::revoke_task_handoff(
        rt,
        &context,
        &request_id,
        accepted.handoff_id.clone(),
        reason,
    )?;
    Ok(mutation_json(&accepted.handoff_id, &result))
}

/// Deliberate recovery of one claim: fence the attempt and choose the task
/// transition — any status the lifecycle allows from the task's current
/// one except `in-progress`, with `done` held to the ordinary completion
/// gates. Never automatic — there is no heartbeat and no inferred
/// death, so this exists precisely because an operator has to decide.
///
/// `expected_phase` is the phase the operator saw. A claim that moved on
/// since the page was rendered is refused rather than recovered, unless
/// this request is an identical replay of the recovery that moved it:
/// the phase precondition is enforced inside the store transaction,
/// after the recorded receipt has had its chance to replay.
///
/// `replay` is `(replay_scope, request_key)`: the surface's replay
/// namespace (`"operator-recover"` or `"dashboard-recover"`) and the
/// caller's key for this one decision.
///
/// A caller that judged the claim from a snapshot it read earlier passes
/// [`ObservedClaim::inspected`] as the phase: the store then refuses a fresh
/// recovery as `stale_claim` when the claim recorded any event after that
/// snapshot, so evidence of life that lands between the inspection and the
/// recovery transaction keeps the claim. An identical replay of a recorded
/// recovery is unaffected.
pub fn recover_claim_as_operator<'a>(
    rt: &Run,
    claim_id: &str,
    expected_phase: impl Into<ObservedClaim<'a>>,
    status: TaskStatus,
    actor: &str,
    reason: &str,
    replay: (&str, &str),
) -> Result<serde_json::Value, OrbitError> {
    let ObservedClaim {
        phase: expected_phase,
        updated_at: observed_updated_at,
        leaf_observation: observed_leaf_observation,
    } = expected_phase.into();
    let (replay_scope, request_key) = replay;
    let reason = operator_input::reason(reason, "claim recovery")?;
    let request_key = operator_input::replay_key(request_key)?;
    let request_id = operator_input::scoped_replay_key(replay_scope, claim_id, &request_key);
    let expected_phase = expected_phase.trim();
    rt.stored().ensure_coordination_task_write_permitted()?;
    let claim = task::resolve_execution_claims(rt.stored())?
        .into_iter()
        .find(|claim| claim.claim.claim_id == claim_id)
        .ok_or_else(|| OrbitError::ClaimRefused {
            kind: ClaimRefusalKind::StaleClaim,
            message: format!("no claim '{claim_id}' is current on this owner (stale_claim)"),
        })?;
    // The target obeys the task lifecycle from the status the claim holds
    // the task in, and `done` passes the ordinary completion gates. The
    // store transaction pins that status, so a task that moved since this
    // check is refused there as a stale claim. A claim this recovery
    // already revoked skips the check, so an identical request replays
    // its receipt even after the task moved on.
    if claim.claim.phase != ExecutionClaimPhase::Revoked {
        let task = task::get_task(rt.stored(), &claim.claim.task_id)?;
        ensure_claim_recovery_target(rt, &task, status)?;
        if status == TaskStatus::Done {
            task::refuse_unlanded(
                &task.id,
                &task::task_landing(rt, &task)?,
                "recover the claim to `review`",
            )?;
        }
    }
    let observed = task::execution_claim_phase_label(claim.claim.phase);
    let Some(expected_phase) = phase_from_label(expected_phase) else {
        return Err(OrbitError::ClaimRefused {
            kind: ClaimRefusalKind::StaleClaim,
            message: format!(
                "claim '{claim_id}' is now '{observed}', not the '{expected_phase}' this \
                 action was prepared against (stale_claim)"
            ),
        });
    };
    let context = ClaimInvocation::trusted_operator(
        claim.claim.task_id.clone(),
        claim.claim.claim_id.clone(),
        actor.to_string(),
    );
    let result = task::mutate_execution_claim(
        rt.host(),
        Some(&context),
        &request_id,
        &ClaimMutation::Recover {
            status,
            reason: reason.to_string(),
            expected_phase,
            observed_updated_at: observed_updated_at.map(ToOwned::to_owned),
            observed_leaf_observation: observed_leaf_observation
                .map(|observation| observation.cloned()),
        },
    )?;
    Ok(serde_json::json!({
        "claim_id": result.claim_id,
        "phase": task::execution_claim_phase_label(result.phase),
        "task_status": result.status.to_string(),
    }))
}

/// Use the same latest `pulled_by` identity as the store's claim authority,
/// rather than a claim's phase or creation time. A failed claim can remain
/// in history after a newer pull; unreadable provenance proves no currency.
fn claim_is_current_on_task(rt: &Stored, claim: &ClaimInspection) -> bool {
    let Ok(history) = task::get_task_history(rt, &claim.claim.task_id) else {
        return false;
    };
    history
        .iter()
        .rev()
        .find(|entry| entry.event == "pulled_by")
        .and_then(|entry| serde_json::from_str::<serde_json::Value>(entry.note.as_deref()?).ok())
        .is_some_and(|note| note["claim_id"].as_str() == Some(claim.claim.claim_id.as_str()))
}

/// The statuses an operator may recover the current `claim` to, for the console's
/// picker; empty when the claim cannot be recovered. Advisory: the
/// guarded recovery rechecks every target.
fn claim_recover_targets_json(
    rt: &Run,
    claim: &ClaimInspection,
    current: bool,
) -> Result<serde_json::Value, OrbitError> {
    let recoverable =
        claim.claim.phase.is_unsettled() || claim.claim.phase == ExecutionClaimPhase::Failed;
    if !current || !recoverable {
        return Ok(serde_json::json!([]));
    }
    // A task this owner cannot read offers no target rather than failing
    // the whole console; the recovery itself reports why.
    let Ok(task) = task::get_task(rt.stored(), &claim.claim.task_id) else {
        return Ok(serde_json::json!([]));
    };
    let targets = claim_recovery_targets(rt, &task);
    Ok(serde_json::json!(
        targets.iter().map(ToString::to_string).collect::<Vec<_>>()
    ))
}

/// Resolve a handoff id to the claim that currently owns it, ahead of an
/// operator mutation. The write check comes first because the lookup's read
/// is deliberately repairing: an interrupted coordination commit is settled
/// before an operator decides anything from what it shows.
fn console_handoff(
    rt: &Stored,
    handoff_id: &str,
) -> Result<(ClaimInspection, AcceptedHandoff), OrbitError> {
    rt.ensure_coordination_task_write_permitted()?;
    task::landing_claim(rt, handoff_id)
}
