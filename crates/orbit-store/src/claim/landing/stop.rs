//! Stopping a live landing attempt, repair requeuing, and repair-exhaustion
//! comments.

use chrono::Utc;
use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_types::plugin::is_full_commit_id;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::handoff::*;

use super::{ATTEMPT, LandingCommit};
use crate::claim::TaskCoordination;
use crate::claim::lifecycle::{invalid, row};
use crate::contract::*;

/// An operator's landing stop: its reason and how the candidate may be recovered.
pub(in crate::claim) struct LandingStopRequest<'a> {
    pub(in crate::claim) reason: &'a str,
    pub(in crate::claim) disposition: LandingStopDisposition,
}

/// What a landing stop did to its claim.
pub(in crate::claim) enum LandingStop {
    /// The claim stays handed off and the task in `review`.
    Stopped,
    /// The claim waits for one automatic repair leaf.
    Repair,
    /// The automatic repair is spent: the claim fails and the task blocks with
    /// this comment.
    Blocked(String),
    /// [ORB-16890] The claim ends and the task returns to the backlog; the
    /// claim keeps this candidate for the task's next run.
    Requeue(Box<PreservedClaimCandidate>),
    /// [ORB-16890] The landing repair budget is spent: the claim fails, the
    /// task blocks with this comment, and the claim keeps the candidate.
    RepairBudgetExhausted {
        comment: String,
        kept: Box<PreservedClaimCandidate>,
    },
}

impl TaskCoordination {
    /// Stop the live attempt with durable evidence. The task stays in `review`
    /// with its authorization intact; a repair is a new validated handoff.
    ///
    /// A `repairable` stop — the candidate conflicts with, or is stale
    /// against, its base [ORB-14261], or its pull request fails a hosted
    /// check the candidate caused [ORB-15956] — makes that new handoff
    /// automatic. The
    /// handoff's authority is revoked so nothing lands it, and the outcome
    /// tells the caller what becomes of the claim: an original claim waits in
    /// `repair_pending` with its task back `in-progress` for one repair leaf;
    /// a claim that already is that repair fails and blocks its task with
    /// both attempts' human reasons. The raw stop string, including an
    /// `owner_landing_refusal` diagnostic, stays on the landing attempt.
    ///
    /// A `requeue` stop — the candidate fails its own required check
    /// [ORB-16890] — revokes the handoff's
    /// authority too, and the claim ends: the task returns to the backlog
    /// with the accepted candidate and the stop's human reason kept for its
    /// next run, owner or follower, which repairs that candidate. Past
    /// [`LANDING_REPAIR_BUDGET`] such returns the task blocks instead, with
    /// every counted stop's reason, and the candidate is still kept.
    pub(in crate::claim) fn stop_landing_attempt(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        handoff_id: &str,
        stop: LandingStopRequest<'_>,
        commit: LandingCommit<'_>,
    ) -> Result<LandingStop, OrbitError> {
        let LandingStopRequest {
            reason,
            disposition,
        } = stop;
        let LandingCommit { params, effects } = commit;
        if !auth.operator || state.claim.phase != ExecutionClaimPhase::HandedOff {
            return Err(invalid("current operator landing context required"));
        }
        if reason.trim().is_empty() {
            return Err(invalid("stopping a landing requires evidence"));
        }
        if state.unresolved_merge_intent.is_some() {
            return Err(OrbitError::claim_refused(
                ClaimRefusalKind::UnresolvedMergeIntent,
            ));
        }
        let (old, mut attempt) = self.live_attempt(auth, handoff_id)?;
        let evidence = LandingStopEvidence::parse(reason);
        let displayed = orbit_common::security::redaction::redact_all(evidence.operator_reason());
        attempt.state = LandingAttemptState::Stopped;
        attempt.evidence = Some(reason.to_string());
        attempt.updated_at = Utc::now();
        effects
            .replacements
            .push((old, row(ATTEMPT, handoff_id, &attempt)?));
        params.status_note = Some(displayed.clone());
        params.status_event = Some("landing_stopped".into());
        if disposition == LandingStopDisposition::Requeue {
            return self
                .requeue_landing_repair(auth, state, &displayed, &evidence, params, effects);
        }
        if disposition == LandingStopDisposition::Hold {
            return Ok(LandingStop::Stopped);
        }
        let accepted = self.accepted_handoff(&auth.claim_id)?;
        match &state.claim.repair {
            None => {
                self.revoke_handoff_authority(
                    auth,
                    &format!(
                        "landing stopped on a repairable failure; an automatic repair \
                         replaces this handoff: {displayed}"
                    ),
                    params,
                    effects,
                )?;
                params.status = Some(TaskStatus::InProgress);
                params.status_note = Some(format!(
                    "{displayed}; the candidate waits for one automatic repair leaf, which \
                     re-applies it onto the current base, revalidates it and hands it off again"
                ));
                Ok(LandingStop::Repair)
            }
            Some(first) => {
                self.revoke_handoff_authority(
                    auth,
                    &format!("the automatic repair's landing stopped again: {displayed}"),
                    params,
                    effects,
                )?;
                params.status = Some(TaskStatus::Blocked);
                Ok(LandingStop::Blocked(repair_exhausted_comment(
                    first,
                    &state.claim.claim_id,
                    &accepted,
                    &displayed,
                )))
            }
        }
    }

    /// [ORB-16890] End a claim whose candidate fails its own required check:
    /// keep the accepted candidate with the stop's human reason for the
    /// task's next run and return the task to the backlog, or block it once
    /// the landing repair budget is spent.
    fn requeue_landing_repair(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        displayed: &str,
        evidence: &LandingStopEvidence,
        params: &mut TaskCoordinationCommitParams,
        effects: &mut ClaimCommitEffects,
    ) -> Result<LandingStop, OrbitError> {
        let accepted = self.accepted_handoff(&auth.claim_id)?;
        let candidate = &accepted.handoff.candidate;
        let pull_request = match &candidate.delivery {
            HandoffDelivery::PullRequest { number } => Some(number.to_string()),
            _ => None,
        };
        // A pull request's head branch is on `origin`, so a run on
        // any host can fetch the candidate from it.
        let published = pull_request.is_some();
        let producing_run_id = state
            .bound_run
            .as_ref()
            .map(|run| run.run_id.trim())
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let redacted_cause = orbit_types::task::bounded_landing_repair_cause(displayed);
        let kept = Box::new(PreservedClaimCandidate {
            candidate: ClaimCandidateRef {
                branch: candidate.source_branch.clone(),
                head_sha: candidate.candidate.commit.clone(),
                pull_request: pull_request.clone(),
                pull_request_head: None,
                source_run_id: producing_run_id.clone(),
                // The leaf delivered it: the candidate is complete.
                failed_step_id: None,
                published,
                durable_ref: None,
                carry_failure: None,
                interrupted_review: None,
                landing_stop: Some(redacted_cause.clone()),
                source_claim_id: Some(state.claim.claim_id.clone()),
                source_machine_id: Some(state.claim.executed_on.machine_id.clone()),
                landing_handoff_id: Some(accepted.handoff_id.clone()),
            },
            task_spec_digest: self.full_task(&auth.task_id)?.spec_digest(),
            recorded_at: Utc::now().to_rfc3339(),
        });
        let events = self.boundary.read_bundle_lightweight(&auth.task_id)?.events;
        let spent = landing_repairs_spent(events.iter().map(|event| event.event_type.as_str()));
        let checked_head = match evidence {
            LandingStopEvidence::OwnerRefusal(refusal) => refusal
                .observation
                .pointer("/pr/head/value")
                .and_then(serde_json::Value::as_str)
                .filter(|head| is_full_commit_id(head)),
            _ => None,
        }
        .unwrap_or(&candidate.candidate.commit);
        let repair_evidence = orbit_types::task::LandingRepairEvidence {
            handoff_id: accepted.handoff_id.clone(),
            claim_id: state.claim.claim_id.clone(),
            machine_id: state.claim.executed_on.machine_id.clone(),
            failed_head_sha: checked_head.to_string(),
            preserved_head_sha: (checked_head != candidate.candidate.commit)
                .then(|| candidate.candidate.commit.clone()),
            branch: candidate.source_branch.clone(),
            producing_run_id,
            pull_request,
            cause: redacted_cause,
            attempt: u32::try_from(spent + 1).unwrap_or(u32::MAX),
            budget: u32::try_from(LANDING_REPAIR_BUDGET).unwrap_or(u32::MAX),
        };
        if spent >= LANDING_REPAIR_BUDGET {
            self.revoke_handoff_authority(
                auth,
                &format!(
                    "the candidate failed its own required check at landing again and the \
                     task's landing repair budget is spent: {displayed}"
                ),
                params,
                effects,
            )?;
            params.status = Some(TaskStatus::Blocked);
            params.status_note = Some(format!(
                "{displayed}; the landing repair budget ({LANDING_REPAIR_BUDGET} backlog returns) \
                 is spent, so the task is blocked for an operator"
            ));
            params.status_decision = Some(orbit_types::task::TaskDecision::LandingRepairExhausted(
                repair_evidence,
            ));
            let earlier = requeued_since_exhaustion(&events);
            let comment =
                repair_budget_comment(&earlier, &state.claim.claim_id, &accepted, displayed);
            return Ok(LandingStop::RepairBudgetExhausted { comment, kept });
        }
        self.revoke_handoff_authority(
            auth,
            &format!(
                "landing stopped on a required check the candidate fails; the task's next run \
                 repairs this candidate: {displayed}"
            ),
            params,
            effects,
        )?;
        params.status = Some(TaskStatus::Backlog);
        params.status_note = Some(format!(
            "{displayed}; the claim ends and the task returns to the backlog, where its next run \
             repairs this candidate and publishes it again (landing repair {} of \
             {LANDING_REPAIR_BUDGET})",
            spent + 1
        ));
        params.status_decision = Some(orbit_types::task::TaskDecision::LandingRepairRequeued(
            repair_evidence,
        ));
        Ok(LandingStop::Requeue(kept))
    }
}

/// The notes of the landing repair requeues the budget counted, oldest first.
fn requeued_since_exhaustion(events: &[orbit_types::task::TaskEventRowV2]) -> Vec<String> {
    let mut notes = Vec::new();
    for event in events {
        match event.event_type.as_str() {
            LANDING_REPAIR_REQUEUED_EVENT => notes.push(format!(
                "{}: {}",
                event.at.to_rfc3339(),
                event.note.as_deref().unwrap_or("no note recorded")
            )),
            LANDING_REPAIR_EXHAUSTED_EVENT => notes.clear(),
            _ => {}
        }
    }
    notes
}

/// The blocked task's comment once its landing repair budget is spent: this
/// stop's candidate and reason, and every counted requeue's note.
fn repair_budget_comment(
    earlier: &[String],
    claim_id: &str,
    accepted: &AcceptedHandoff,
    reason: &str,
) -> String {
    let mut comment = format!(
        "Landing repair budget exhausted: the handed-off candidate failed its own required \
         check at landing again after {} backlog returns, so the task is blocked for an \
         operator. The candidate is kept for the run after the task is unblocked.\n\n\
         This attempt (claim {claim_id}, handoff {}): {}\nStopped: {reason}\n\nEarlier stops:",
        earlier.len(),
        accepted.handoff_id,
        describe_candidate(&accepted.handoff.candidate),
    );
    for note in earlier {
        comment.push_str(&format!("\n- {note}"));
    }
    comment
}

/// The blocked task's comment: both attempts' candidates and the human
/// reason each stop recorded, so an operator sees why the automatic repair
/// could not land either. A diagnostic object stays on the attempt.
fn repair_exhausted_comment(
    first: &ClaimRepair,
    repair_claim_id: &str,
    repaired: &AcceptedHandoff,
    reason: &str,
) -> String {
    let first_reason = LandingStopEvidence::parse(&first.stop_evidence);
    let first_reason = first_reason.operator_reason();
    let reason = LandingStopEvidence::parse(reason);
    let reason = reason.operator_reason();
    format!(
        "Automatic repair exhausted: the repaired handoff's landing stopped again, so the \
         task is blocked for an operator.\n\n\
         First attempt (claim {}, handoff {}): {}\nStopped: {first_reason}\n\n\
         Repair attempt (claim {repair_claim_id}, handoff {}): {}\nStopped: {reason}",
        first.repairs_claim_id,
        first.handoff_id,
        describe_candidate(&first.candidate),
        repaired.handoff_id,
        describe_candidate(&repaired.handoff.candidate),
    )
}

fn describe_candidate(candidate: &HandoffCandidate) -> String {
    let delivery = match &candidate.delivery {
        HandoffDelivery::PullRequest { number } => format!("pull request #{number}"),
        HandoffDelivery::LocalCandidate => "owner-local candidate".to_string(),
        HandoffDelivery::NoDiff { .. } => "no-diff delivery".to_string(),
        HandoffDelivery::AlreadyLanded {
            covering_commit, ..
        } => format!("already landed in {covering_commit}"),
    };
    format!(
        "candidate {} on base {} from branch '{}', {delivery}",
        candidate.candidate.commit, candidate.base.commit, candidate.source_branch
    )
}
