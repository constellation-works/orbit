//! The decision for a claim release: whether the release counts against the
//! task's budget, whether it blocks the task, and where the task goes next.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::task::{HostOs, TaskDecision, TaskOsRequirement, TaskStatus};
use orbit_types::workflow::{
    AgentBlocker, ClaimFailureClass, OS_REQUIREMENT_REQUEUED_EVENT, ReviewGateHistoryEvent,
    ReviewGateHistoryNote, UPGRADE_PENDING_ERROR_CODE, UPGRADE_PENDING_REQUEUED_EVENT,
    UPGRADE_READMISSION_EXHAUSTED_EVENT, UPGRADE_READMISSION_LIMIT, UpgradeReadmission,
    UpgradeReadmissionEpisode, upgrade_attempt_token,
};

use super::decide::{ClaimDecision, leaf_invocations_row, leaf_run_evidence_row, stale_claim};
use crate::claim::TaskCoordination;
use crate::claim::lifecycle::codec::{
    OWNER_BUSY_RELEASE_ALLOWANCE, RELEASE_BUDGET, RELEASE_BUDGET_WINDOW_HOURS,
};
use crate::claim::lifecycle::invalid;
use crate::claim::lifecycle::releases::release_budget_comment;
use crate::contract::*;
use crate::repository::task_bundle;

/// Why a release blocks the task instead of returning it to the backlog.
enum ReleaseBlock {
    /// The failure's class needs an operator, or cannot be retried.
    Class,
    /// The task's release budget is spent; the comment says how.
    BudgetExhausted(String),
    /// The requested OS conflicts with the assigned crew.
    PlacementConflict(String),
    /// [ORB-32026] The task's automatic-readmission episode after upgrade
    /// refusals is spent; the note names its attempts and the next action.
    /// `budget_cutoff` is set when this same release also spends the claim
    /// release budget [ORB-32108], so that window starts after it.
    UpgradeReadmissionExhausted { note: String, budget_cutoff: bool },
}

/// What the owner's readmission breaker decides for an upgrade release.
enum UpgradeRelease {
    /// Return the task to the backlog as outcome `.0` of the episode.
    Requeue(usize),
    /// Block the task; the note names the attempts and the next action.
    Exhausted(String),
}

impl TaskCoordination {
    pub(super) fn decide_release(
        &self,
        auth: &ClaimInvocation,
        value: &ClaimEvidence,
        decision: &mut ClaimDecision,
    ) -> Result<(), OrbitError> {
        if auth.operator
            || !matches!(
                decision.claim.phase,
                ExecutionClaimPhase::Claimed | ExecutionClaimPhase::Running
            )
        {
            return Err(stale_claim());
        }
        let Some(reason) = value.summary.as_deref().filter(|s| !s.trim().is_empty()) else {
            return Err(invalid("claim release requires a reason"));
        };
        let released_at = Utc::now();
        let failure = self.release_failure(&decision.claim, value, released_at)?;
        let os_requeue = failure
            .as_ref()
            .and_then(|failure| OsRequeue::of(failure, &decision.bundle.envelope.tags));
        let tag_conflict = failure.as_ref().and_then(|failure| {
            let os = failure.required_os()?;
            let requirement = TaskOsRequirement::from_tags(&decision.bundle.envelope.tags);
            (!requirement.invalid.is_empty()
                || (!requirement.any_of.is_empty() && !requirement.any_of.contains(&os)))
            .then(|| {
                format!(
                    "required OS {os} conflicts with existing task OS tags {:?}",
                    decision.bundle.envelope.tags
                )
            })
        });
        let placement_conflict = tag_conflict.or_else(|| {
            os_requeue.as_ref().and_then(|requeue| {
                TaskOsRequirement::for_crew(
                    &requeue.tags,
                    decision.bundle.envelope.crew.as_deref(),
                    &auth.executor_host_os,
                )
                .err()
            })
        });
        let upgrade = match failure.as_ref() {
            Some(failure)
                if failure.upgrade_pending
                    && os_requeue.is_none()
                    && value.evidence_hold.is_none()
                    && value.baseline_red.is_none()
                    && auth.provider_hold.is_none() =>
            {
                upgrade_readmission(decision, failure)
            }
            _ => None,
        };
        let block = match (&os_requeue, placement_conflict, &upgrade) {
            (_, Some(reason), _) => Some(ReleaseBlock::PlacementConflict(reason)),
            (Some(_), None, _) => None,
            (None, None, Some(UpgradeRelease::Exhausted(note))) => {
                // [ORB-32108] Three ordinary upgrade releases meet both limits
                // on this settlement. The episode still blocks the task once,
                // with its candidate kept. A class hold is stricter and
                // applies instead. The budget cutoff, when this release is
                // also the one that spends it, is recorded once on the
                // release so those spends do not fill the next window.
                let prior = self.release_block(&decision.claim, failure.as_ref(), released_at)?;
                if matches!(prior, Some(ReleaseBlock::Class)) {
                    Some(ReleaseBlock::Class)
                } else {
                    Some(ReleaseBlock::UpgradeReadmissionExhausted {
                        note: note.clone(),
                        budget_cutoff: matches!(prior, Some(ReleaseBlock::BudgetExhausted(_))),
                    })
                }
            }
            (None, None, _) => {
                self.release_block(&decision.claim, failure.as_ref(), released_at)?
            }
        };
        let upgrade_requeue = match upgrade {
            Some(UpgradeRelease::Requeue(ordinal)) => Some(ordinal),
            _ => None,
        };
        let failed_note =
            self.settle_release(auth, value, failure.as_ref(), &block, released_at, decision)?;
        match block {
            Some(block) => {
                let operator_decision = failure
                    .as_ref()
                    .is_some_and(|failure| failure.class.requires_operator_decision());
                hold_blocked_release(
                    block,
                    operator_decision,
                    reason,
                    value,
                    failed_note,
                    decision,
                );
            }
            None => {
                return_released_task(auth, value, reason, os_requeue, upgrade_requeue, decision);
            }
        }
        Ok(())
    }

    /// A busy owner exempts a release only for a `transient` failure, and
    /// only for the task's first few such releases in the budget window; any
    /// other is an ordinary release.
    fn release_failure(
        &self,
        claim: &ExecutionClaim,
        value: &ClaimEvidence,
        released_at: DateTime<Utc>,
    ) -> Result<Option<ClaimFailure>, OrbitError> {
        Ok(match &value.failure {
            Some(failure) if failure.owner_busy => {
                let exempt = failure.class == ClaimFailureClass::Transient
                    && self.owner_busy_releases(&claim.task_id, released_at)?.len()
                        < OWNER_BUSY_RELEASE_ALLOWANCE;
                Some(ClaimFailure {
                    owner_busy: exempt,
                    ..failure.clone()
                })
            }
            failure => failure.clone(),
        })
    }

    /// [ORB-14257] A typed failure releases only when its class does not need
    /// an operator and the task's release budget allows it. A provider usage
    /// limit is not counted [ORB-14695].
    fn release_block(
        &self,
        claim: &ExecutionClaim,
        failure: Option<&ClaimFailure>,
        released_at: DateTime<Utc>,
    ) -> Result<Option<ReleaseBlock>, OrbitError> {
        Ok(match failure {
            Some(failure)
                if failure.class.blocks() || failure.class.requires_operator_decision() =>
            {
                Some(ReleaseBlock::Class)
            }
            Some(failure) if failure.budgeted() => {
                let earlier = self.budgeted_releases(&claim.task_id, released_at)?;
                (earlier.len() >= RELEASE_BUDGET).then(|| {
                    ReleaseBlock::BudgetExhausted(release_budget_comment(
                        &earlier,
                        failure,
                        &released_at,
                    ))
                })
            }
            _ => None,
        })
    }

    /// Record the release as the claim's settlement, with the leaf's evidence
    /// and the candidate it leaves behind. Returns the note that names a
    /// failure when the release blocks the task.
    fn settle_release(
        &self,
        auth: &ClaimInvocation,
        value: &ClaimEvidence,
        failure: Option<&ClaimFailure>,
        block: &Option<ReleaseBlock>,
        released_at: DateTime<Utc>,
        decision: &mut ClaimDecision,
    ) -> Result<String, OrbitError> {
        let ClaimDecision {
            claim,
            state,
            params,
            release,
            ..
        } = decision;
        state.release = failure.map(|failure| ClaimReleaseRecord {
            class: failure.class,
            reason: failure.reason.clone(),
            released_at: released_at.to_rfc3339(),
            budget_exhausted: matches!(
                block,
                Some(ReleaseBlock::BudgetExhausted(_))
                    | Some(ReleaseBlock::UpgradeReadmissionExhausted {
                        budget_cutoff: true,
                        ..
                    })
            ),
            forge_unavailable: value.forge_hold.is_some(),
            provider_limit: failure.provider_limit,
            owner_busy: failure.owner_busy,
            delivery_hold: failure.delivery_hold,
            requires_os: if block.is_none() {
                failure.required_os()
            } else {
                None
            },
        });
        let settlement = ClaimSettlementRecord::of(
            ClaimSettlementKind::Release,
            value,
            &auth.attribution,
            released_at.to_rfc3339(),
        );
        let failed_note =
            ClaimFailedNote::of(&settlement, &claim.executed_on, state.bound_run.as_ref()).text();
        state.settlement = Some(settlement);
        params.rows.extend(leaf_run_evidence_row(
            claim,
            state,
            value.leaf_run.as_ref(),
        )?);
        params.rows.extend(leaf_invocations_row(
            claim,
            state,
            &auth.attribution.invocations,
        )?);
        state.preserved_candidate = self.preserve_candidate(&claim.task_id, value)?;
        params.append_history.extend(Self::kept_candidate_entry(
            claim,
            state.preserved_candidate.as_ref(),
        ));
        state.landing_invalidated = true;
        *release = true;
        Ok(failed_note)
    }
}

/// A release whose leaf's blocker named an OS its host does not run: the
/// task's `os:` tags become that OS alone and it returns to the backlog.
struct OsRequeue {
    os: HostOs,
    tags: Vec<String>,
    blocker: AgentBlocker,
}

impl OsRequeue {
    /// The requeue `failure` asks for, when the task may run on its OS: an
    /// untagged task, or one whose `os:` tags already admit it. A task tagged
    /// only for other hosts contradicts the blocker and blocks as before.
    fn of(failure: &ClaimFailure, tags: &[String]) -> Option<Self> {
        let blocker = failure.os_requirement.as_ref()?;
        let os = blocker.requires_os?;
        let requirement = TaskOsRequirement::from_tags(tags);
        if !requirement.invalid.is_empty()
            || !(requirement.any_of.is_empty() || requirement.any_of.contains(&os))
        {
            return None;
        }
        let mut tags = tags
            .iter()
            .filter(|tag| TaskOsRequirement::from_tags(std::slice::from_ref(tag)).is_unrestricted())
            .cloned()
            .collect::<Vec<_>>();
        tags.push(os.tag());
        Some(Self {
            os,
            tags,
            blocker: blocker.clone(),
        })
    }
}

/// A release that blocks the task: it fails the claim and holds the task for
/// an operator, or for the budget's exhaustion.
fn hold_blocked_release(
    block: ReleaseBlock,
    operator_decision: bool,
    reason: &str,
    value: &ClaimEvidence,
    failed_note: String,
    decision: &mut ClaimDecision,
) {
    let ClaimDecision {
        evidence,
        state,
        params,
        ..
    } = decision;
    let (exhausted, comment, placement_note) = match block {
        ReleaseBlock::BudgetExhausted(comment) => (true, Some(comment), None),
        ReleaseBlock::UpgradeReadmissionExhausted { note, .. } => {
            *evidence = ClaimEvidence {
                comment: Some(note.clone()),
                ..ClaimEvidence::default()
            };
            state.claim.phase = ExecutionClaimPhase::Failed;
            params.status = Some(TaskStatus::Blocked);
            params.status_note = Some(note);
            state.last_event = UPGRADE_READMISSION_EXHAUSTED_EVENT.into();
            return;
        }
        ReleaseBlock::PlacementConflict(conflict) => {
            let note = format!(
                "Placement conflict: {conflict}. Change the task's crew or required OS before retrying; the candidate is kept."
            );
            (false, Some(note.clone()), Some(note))
        }
        // Older followers may still describe this release as returning to
        // backlog. The owner's hold is authoritative.
        ReleaseBlock::Class if operator_decision => (
            false,
            Some(format!(
                "Task held for an operator decision before another attempt: {reason}"
            )),
            None,
        ),
        ReleaseBlock::Class => (false, value.comment.clone(), None),
    };
    *evidence = ClaimEvidence {
        comment,
        ..ClaimEvidence::default()
    };
    state.claim.phase = ExecutionClaimPhase::Failed;
    params.status = Some(TaskStatus::Blocked);
    params.status_note = Some(if let Some(note) = placement_note {
        note
    } else if exhausted {
        format!(
            "release budget exhausted ({RELEASE_BUDGET} in {RELEASE_BUDGET_WINDOW_HOURS}h): {reason}"
        )
    } else {
        failed_note
    });
    state.last_event = if exhausted {
        "claim_release_budget_exhausted"
    } else {
        "claim_failed"
    }
    .into();
}

/// A release that returns the task to the backlog untouched: its execution
/// summary stays whatever the last real attempt left, and the reason travels
/// as the status note and the comment.
fn return_released_task(
    auth: &ClaimInvocation,
    value: &ClaimEvidence,
    reason: &str,
    os_requeue: Option<OsRequeue>,
    upgrade_requeue: Option<usize>,
    decision: &mut ClaimDecision,
) {
    let ClaimDecision {
        evidence,
        state,
        params,
        ..
    } = decision;
    *evidence = ClaimEvidence {
        comment: value.comment.clone(),
        ..ClaimEvidence::default()
    };
    state.claim.phase = ExecutionClaimPhase::Revoked;
    params.status = Some(TaskStatus::Backlog);
    // A release for a review evidence hold keeps the task in
    // progress under the hold, the latest decision, so
    // receipt of the named evidence queues a fresh review.
    // The note names the held run as a local hold's does.
    if let Some(hold) = &value.evidence_hold {
        params.status = None;
        params.status_note = Some(ReviewGateHistoryNote::awaiting_evidence_text(
            &hold.run_id,
            &hold.candidate.commit,
            Some(reason),
        ));
        state.last_event = ReviewGateHistoryEvent::AwaitingEvidence.as_str().into();
    // [ORB-14258] A release for a red base is recorded as the
    // hold itself, so owner admission withholds the task until
    // the command passes on a new base tip.
    } else if let Some(hold) = &value.baseline_red {
        params.status_note = Some(hold.text(reason));
        params.status_decision = Some(orbit_types::task::TaskDecision::BaselineRedHold(
            hold.clone(),
        ));
        state.last_event = orbit_types::workflow::BASELINE_RED_HOLD_EVENT.into();
    // [ORB-15573] A release its leaf's provider refused is
    // recorded as the hold the owner computed, so owner and
    // pull admission draw the task onto another provider.
    } else if let Some(hold) = &auth.provider_hold {
        params.status_note = Some(hold.text(reason));
        state.last_event = orbit_types::workflow::PROVIDER_FAILURE_HOLD_EVENT.into();
    // A leaf whose required check needs another OS limits the task to
    // that OS; its candidate is kept for the claim that host makes.
    } else if let Some(requeue) = os_requeue {
        params.status_note = Some(format!(
            "a required check needs a {os} host: {reason}; the task is limited to `{tag}` and \
             back in the backlog with its candidate kept",
            os = requeue.os,
            tag = requeue.os.tag(),
        ));
        params.tags = Some(requeue.tags);
        params.status_decision = Some(TaskDecision::AgentBlocked {
            blocker: requeue.blocker,
        });
        state.last_event = OS_REQUIREMENT_REQUEUED_EVENT.into();
    // [ORB-32026] An upgrade's refusal counts in the task's readmission
    // episode, keyed by the claim, beside the owner's own runs.
    } else if let Some(ordinal) = upgrade_requeue {
        params.status_note = Some(format!(
            "an Orbit upgrade refused the claimed leaf's agent: {reason}; the task is back in \
             the backlog with its candidate kept (automatic attempt {ordinal} of \
             {UPGRADE_READMISSION_LIMIT}); {}",
            upgrade_attempt_token(&state.claim.claim_id)
        ));
        state.last_event = UPGRADE_PENDING_REQUEUED_EVENT.into();
    } else {
        params.status_note = Some(reason.to_string());
        state.last_event = "claim_released".into();
    }
}

/// [ORB-32026] Count an upgrade release in the task's readmission episode,
/// read from the task's history inside this commit. A claim already counted
/// changes nothing and releases as before.
fn upgrade_readmission(decision: &ClaimDecision, failure: &ClaimFailure) -> Option<UpgradeRelease> {
    let history = task_bundle::task_history_from_events(decision.bundle.events.clone());
    let episode = UpgradeReadmissionEpisode::of(&history);
    let claim_id = &decision.claim.claim_id;
    match episode.decide(claim_id) {
        UpgradeReadmission::Duplicate => None,
        UpgradeReadmission::Requeue { ordinal } => Some(UpgradeRelease::Requeue(ordinal)),
        UpgradeReadmission::Exhausted => {
            let candidate = failure.candidate.as_ref().map_or_else(
                || "none recorded; a later claim starts from the base".to_string(),
                |candidate| {
                    format!(
                        "kept from claim {claim_id} (head {} on {})",
                        candidate.head_sha.get(..12).unwrap_or(&candidate.head_sha),
                        candidate.branch
                    )
                },
            );
            Some(UpgradeRelease::Exhausted(episode.exhausted_note(
                &decision.claim.task_id,
                claim_id,
                UPGRADE_PENDING_ERROR_CODE,
                &candidate,
            )))
        }
    }
}
