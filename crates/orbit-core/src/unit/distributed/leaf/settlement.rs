//! The failure and release settlements claimed leaves sent this owner
//! [ORB-14439].
//!
//! A claimed leaf runs on a follower, so the owner's run history never holds
//! it; the settlement its claim recorded is the owner's only account of why
//! it ended. This is the read-only list of those settlements, for a failure
//! scan on the owner. Only settled claims appear: an in-flight attempt stays
//! on the operator's claim inspection. The agent scorecards also read typed
//! handoffs from it, for the crew and model each pulled attempt ran as.

use orbit_common::OrbitError;
use orbit_store::contract::{
    ClaimInspection, ClaimSettlementEvidence, ClaimSettlementKind, ExecutionClaimPhase,
    LeafInvocations, LeafRootCause, LeafRunEvidence,
};
use orbit_types::task::{FINAL_RECOVERY_COMPLETED_EVENT, TaskHistoryEntry};
use orbit_types::workflow::{
    AgentBlocker, BASELINE_RED_HOLD_EVENT, ClaimFailureClass, DeliveryRefusal,
    GIT_OBJECT_LINK_ESCAPE_ERROR_CODE, OrbitBuild, PROVIDER_LIMIT_ERROR_CODE,
    PROVIDER_UNAVAILABLE_ERROR_CODE, ReviewGateHistoryEvent, TASK_BLOCKED_BY_AGENT_ERROR_CODE,
};
use serde::Serialize;
use std::collections::HashMap;

use crate::app::task;
use crate::runtime::Stored;
use crate::runtime::upgrade_handover::UPGRADE_QUIESCE_ERROR_CODE;

/// Events a failure or release settlement leaves as the claim's last event
/// when it settles. Claims settled before [`ClaimInspection::settlement`]
/// existed are found by these.
const SETTLEMENT_EVENTS: &[&str] = &[
    "claim_failed",
    "claim_released",
    "claim_release_budget_exhausted",
    ReviewGateHistoryEvent::AwaitingEvidence.as_str(),
    BASELINE_RED_HOLD_EVENT,
    orbit_types::workflow::UPGRADE_PENDING_REQUEUED_EVENT,
    orbit_types::workflow::UPGRADE_READMISSION_EXHAUSTED_EVENT,
];

/// One claimed leaf's failure or release settlement as this owner recorded it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LeafSettlement {
    pub task_id: String,
    pub claim_id: String,
    /// The machine the leaf ran on.
    pub machine_id: String,
    pub machine_name: Option<String>,
    /// The follower drain that admitted the claim.
    pub drain_run_id: String,
    /// The leaf run, on the follower's store.
    pub leaf_run_id: Option<String>,
    /// The claim's phase now.
    pub phase: ExecutionClaimPhase,
    pub last_event: String,
    pub settled_at: String,
    /// `fail`, `release` or `handoff`; `None` for a claim settled before the
    /// owner recorded settlements.
    pub kind: Option<ClaimSettlementKind>,
    /// The settlement's evidence class, or `unrecorded` when a claim settled
    /// before the owner recorded settlements and its release kept no class.
    pub evidence: &'static str,
    pub failure_class: Option<ClaimFailureClass>,
    /// A before-landing review refusal awaiting a recorded decision. Its
    /// class remains `candidate` and its claim still blocks the task.
    pub review_decision_pending: bool,
    pub crew: Option<String>,
    /// The model the leaf's crew resolved to, when its follower reported it.
    pub crew_model: Option<String>,
    /// The leaf's reasoning effort, when its follower reported it: the wire
    /// name, or `null` for the provider default. Absent when unreported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<Option<String>>,
    pub failed_step_id: Option<String>,
    /// Bounded, and as the leaf reported it: unredacted.
    pub reason: Option<String>,
    /// The leaf's own run record: job, build and failing step.
    pub run_evidence: LeafRunEvidenceView,
    /// How a failure scan accounts for this settlement [ORB-21840]. Derived
    /// from the typed fields above and owner-recorded task history, never from
    /// `reason`; it changes nothing about the claim or its task.
    pub accounting: SettlementAccounting,
    /// Completed invocations the follower reported for the claim's bound leaf
    /// run, projected for owner cost analytics without bloating failure-scan
    /// output.
    #[serde(skip)]
    pub(crate) leaf_invocations: Option<LeafInvocations>,
}

impl LeafSettlement {
    fn of(mut inspection: ClaimInspection, owner_completed_no_diff: bool) -> Option<Self> {
        let claim = &inspection.claim;
        let mut settlement = Self {
            task_id: claim.task_id.clone(),
            claim_id: claim.claim_id.clone(),
            machine_id: claim.executed_on.machine_id.clone(),
            machine_name: claim.executed_on.machine_name.clone(),
            drain_run_id: claim.run_context.run_id.clone(),
            leaf_run_id: inspection.bound_run.as_ref().map(|run| run.run_id.clone()),
            phase: claim.phase,
            last_event: inspection.last_event.clone(),
            settled_at: inspection.updated_at.clone(),
            kind: None,
            evidence: "unrecorded",
            failure_class: None,
            review_decision_pending: false,
            crew: None,
            crew_model: None,
            reasoning_effort: None,
            failed_step_id: None,
            reason: None,
            run_evidence: LeafRunEvidenceView::of(inspection.leaf_run_evidence.take()),
            accounting: SettlementAccounting::of(SettlementOutcome::Unrecorded, "unrecorded"),
            leaf_invocations: inspection.leaf_invocations.take(),
        };
        // The crew a follower's late report carries fills a settlement that
        // names none, so the attempt keys to the crew that ran it [ORB-24206].
        let late_crew = inspection
            .late_leaf_effort
            .as_ref()
            .and_then(|report| report.crew.clone());
        if let Some(record) = inspection.settlement {
            settlement.settled_at = record.settled_at;
            settlement.kind = Some(record.kind);
            settlement.evidence = record.evidence.as_str();
            settlement.failure_class = record.failure_class;
            settlement.review_decision_pending = record.review_decision_pending;
            settlement.crew = record.crew.or(late_crew);
            settlement.crew_model = record.crew_model;
            settlement.reasoning_effort = record.reasoning_effort;
            settlement.failed_step_id = record.failed_step_id;
            settlement.reason = Some(record.reason);
            settlement.accounting =
                SettlementAccounting::derive(&settlement, owner_completed_no_diff);
            return Some(settlement);
        }
        if !SETTLEMENT_EVENTS.contains(&inspection.last_event.as_str()) {
            return None;
        }
        // Its follower's late reports are all the attribution such a claim
        // has [ORB-24150].
        settlement.crew = late_crew;
        settlement.reasoning_effort = inspection
            .late_leaf_effort
            .take()
            .map(|report| report.reasoning_effort);
        settlement.crew_model = inspection
            .late_leaf_model
            .take()
            .map(|report| report.crew_model);
        // A claim settled before the record existed keeps only its typed
        // release and its last event.
        if let Some(release) = inspection.release {
            settlement.settled_at = release.released_at;
            settlement.failure_class = Some(release.class);
            settlement.reason = Some(release.reason);
            settlement.evidence = if release.forge_unavailable {
                "forge_unavailable"
            } else {
                match release.class {
                    ClaimFailureClass::Provider => "provider_unavailable",
                    ClaimFailureClass::BaselineRed => "baseline_red",
                    _ => "failure",
                }
            };
        }
        if ReviewGateHistoryEvent::from_event(&settlement.last_event)
            == Some(ReviewGateHistoryEvent::AwaitingEvidence)
        {
            settlement.evidence = "evidence_hold";
        } else if settlement.last_event == BASELINE_RED_HOLD_EVENT {
            settlement.evidence = "baseline_red";
        }
        settlement.accounting = SettlementAccounting::derive(&settlement, owner_completed_no_diff);
        Some(settlement)
    }
}

/// What a settlement counts as in failure accounting [ORB-21840]: a failure,
/// or one of the designed waits and cancellations the owner's own run
/// history does not record as failed. Anything not proven to be one of those
/// counts as a failure, with the reason saying why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SettlementOutcome {
    /// Counts in the failure rate.
    Failure,
    /// A before-landing review refusal awaiting a recorded decision: the
    /// claim still fails and blocks the task, and the pull request stays
    /// open and unmerged, but nothing broke.
    ReviewDecisionHold,
    /// An implementer stopped for a policy decision, with recorded evidence.
    PolicyDecisionHold,
    /// A review released for evidence its host could not produce.
    EvidenceHold,
    /// An operator cancelled the launched leaf.
    OperatorCancel,
    /// An Orbit upgrade paused the leaf at a step boundary. Its claim is
    /// released for a later drain to re-admit: nothing broke.
    UpgradePaused,
    /// A typed delivery refusal held the leaf for operator inspection instead
    /// of failing it: nothing broke.
    DeliveryHold,
    /// A provider usage limit released the claim for a later admission.
    ProviderLimitHold,
    /// An unavailable provider released the claim for a later admission and
    /// excluded that crew for the drain window.
    ProviderUnavailableHold,
    /// The executor's Git object store has an external hard link.
    GitObjectLinkHold,
    /// A required check failed on the base as well. The claim is released
    /// and the task waits on the base: a separately counted hold.
    BaselineRed,
    /// A claimed leaf's `complete_no_diff` final-recovery settlement whose
    /// covering commit the owner verified and applied to `review`: nothing
    /// broke.
    CompleteNoDiff,
    /// Settled before the owner recorded settlements, with no typed class
    /// to read. Counted as a failure; the evidence is unknown.
    Unrecorded,
}

/// A settlement's [`SettlementOutcome`], whether it counts as a failure, and
/// the typed evidence that decided it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SettlementAccounting {
    pub outcome: SettlementOutcome,
    pub counts_as_failure: bool,
    /// A stable token naming the evidence: for example
    /// `before_landing_review_awaits_decision`, or
    /// `review_decision_pending_without_candidate_failure` when the pending
    /// flag sits on a settlement that cannot be that hold.
    pub reason: &'static str,
}

impl SettlementAccounting {
    const fn of(outcome: SettlementOutcome, reason: &'static str) -> Self {
        let counts_as_failure = matches!(
            outcome,
            SettlementOutcome::Failure | SettlementOutcome::Unrecorded
        );
        Self {
            outcome,
            counts_as_failure,
            reason,
        }
    }

    /// The accounting of a projected settlement, from its typed fields and
    /// owner-recorded task history.
    fn derive(settlement: &LeafSettlement, owner_completed_no_diff: bool) -> Self {
        use SettlementOutcome as Outcome;
        let class = settlement.failure_class;
        if class == Some(ClaimFailureClass::OperatorCancel) {
            return Self::of(Outcome::OperatorCancel, "operator_cancel");
        }
        if settlement.review_decision_pending {
            // The flag the follower set from the review gate's typed
            // before-landing standing. Only a failed candidate settlement can
            // be that hold; anything else is malformed and stays a failure.
            return if settlement.kind == Some(ClaimSettlementKind::Fail)
                && class == Some(ClaimFailureClass::Candidate)
            {
                Self::of(
                    Outcome::ReviewDecisionHold,
                    "before_landing_review_awaits_decision",
                )
            } else {
                Self::of(
                    Outcome::Failure,
                    "review_decision_pending_without_candidate_failure",
                )
            };
        }
        match settlement.evidence {
            _ if settlement.kind == Some(ClaimSettlementKind::Release)
                && class == Some(ClaimFailureClass::Transient)
                && settlement
                    .run_evidence
                    .root_cause
                    .as_ref()
                    .and_then(|cause| cause.code.as_deref())
                    == Some(GIT_OBJECT_LINK_ESCAPE_ERROR_CODE) =>
            {
                Self::of(
                    Outcome::GitObjectLinkHold,
                    GIT_OBJECT_LINK_ESCAPE_ERROR_CODE,
                )
            }
            "evidence_hold" if settlement.kind != Some(ClaimSettlementKind::Fail) => {
                Self::of(Outcome::EvidenceHold, "evidence_hold")
            }
            // An authenticated red-base release is a designed wait: the
            // claim is released with the typed hold and keeps its
            // baseline-red class. Any other red-base evidence (a failure,
            // a missing or mismatched kind or class, or an unproven claim)
            // stays a failure.
            "baseline_red"
                if settlement.kind == Some(ClaimSettlementKind::Release)
                    && class == Some(ClaimFailureClass::BaselineRed) =>
            {
                Self::of(Outcome::BaselineRed, "baseline_red")
            }
            "unrecorded" => Self::of(Outcome::Unrecorded, "unrecorded"),
            // An authenticated provider release is a designed wait: the owner
            // returned the task to backlog and excluded the crew or held
            // admission. A recorded `provider_limit` root code keeps its more
            // specific outcome; other provider releases with typed
            // `provider_unavailable` evidence are unavailable-provider holds.
            // Incompatible kinds, classes or absent typed evidence stay
            // counted failures.
            "provider_unavailable"
                if settlement.kind == Some(ClaimSettlementKind::Release)
                    && class == Some(ClaimFailureClass::Provider) =>
            {
                if settlement
                    .run_evidence
                    .root_cause
                    .as_ref()
                    .and_then(|cause| cause.code.as_deref())
                    == Some(PROVIDER_LIMIT_ERROR_CODE)
                {
                    Self::of(Outcome::ProviderLimitHold, PROVIDER_LIMIT_ERROR_CODE)
                } else {
                    Self::of(
                        Outcome::ProviderUnavailableHold,
                        PROVIDER_UNAVAILABLE_ERROR_CODE,
                    )
                }
            }
            // The leaf's own recorded step code, on the class an interrupted
            // leaf settles under. A follower that sent no run record, or any
            // other interruption, stays a failure.
            _ if class == Some(ClaimFailureClass::Transient)
                && settlement
                    .run_evidence
                    .root_cause
                    .as_ref()
                    .and_then(|cause| cause.code.as_deref())
                    == Some(UPGRADE_QUIESCE_ERROR_CODE) =>
            {
                Self::of(Outcome::UpgradePaused, UPGRADE_QUIESCE_ERROR_CODE)
            }
            // A retained stale-branch setup refusal settles under `environment`
            // so the owner holds the task for operator inspection without
            // spending release budget; the leaf's recorded step code sets that
            // designed hold apart from an environment failure.
            _ if class == Some(ClaimFailureClass::Environment)
                && settlement
                    .run_evidence
                    .root_cause
                    .as_ref()
                    .and_then(|cause| cause.code.as_deref())
                    .and_then(DeliveryRefusal::from_error_code)
                    .is_some_and(DeliveryRefusal::is_claimed_candidate_hold) =>
            {
                Self::of(
                    Outcome::DeliveryHold,
                    settlement
                        .run_evidence
                        .root_cause
                        .as_ref()
                        .and_then(|cause| cause.code.as_deref())
                        .and_then(DeliveryRefusal::from_error_code)
                        .map_or("delivery_hold", DeliveryRefusal::error_code),
                )
            }
            // An owner-verified `complete_no_diff` final-recovery completion
            // moved the task to `review` on a verified covering commit.
            // Unapplied, refused, escalated or non-candidate final-recovery
            // settlements stay counted failures.
            "final_recovery"
                if settlement.kind == Some(ClaimSettlementKind::Fail)
                    && class == Some(ClaimFailureClass::Candidate)
                    && owner_completed_no_diff =>
            {
                Self::of(Outcome::CompleteNoDiff, FINAL_RECOVERY_COMPLETED_EVENT)
            }
            _ if settlement.kind == Some(ClaimSettlementKind::Fail)
                && class == Some(ClaimFailureClass::Candidate)
                && settlement
                    .run_evidence
                    .root_cause
                    .as_ref()
                    .is_some_and(|root| {
                        root.code.as_deref() == Some(TASK_BLOCKED_BY_AGENT_ERROR_CODE)
                            && root
                                .message
                                .as_deref()
                                .and_then(AgentBlocker::from_step_failure_message)
                                .is_some_and(|blocker| blocker.kind == "unresolved_policy_decision")
                    }) =>
            {
                Self::of(Outcome::PolicyDecisionHold, "unresolved_policy_decision")
            }
            _ if settlement.kind.is_none() => Self::of(Outcome::Failure, "legacy_release_class"),
            _ if class == Some(ClaimFailureClass::Candidate) => {
                Self::of(Outcome::Failure, "candidate_failure")
            }
            _ => Self::of(Outcome::Failure, "settlement_failure"),
        }
    }
}

/// What the owner holds of a settled leaf's own run record [ORB-20906]: its
/// job, build and failing step, from the evidence row the claim kept beside
/// its settlement. A claim with no such row has none of them, and each state
/// says so: `unrecorded` is never a guess from the owner's or any current
/// build, and never read out of the settlement's text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LeafRunEvidenceView {
    /// `settlement` when the follower sent it with the settlement,
    /// `hydrated` when an operator observed it afterwards, or `None` when the
    /// claim holds no leaf-run evidence: it settled before the evidence
    /// existed, or its follower sent none, and no operator hydrated it.
    pub provenance: Option<&'static str>,
    /// When the owner recorded the evidence.
    pub recorded_at: Option<String>,
    pub job_id: Option<String>,
    /// The build the leaf's run record held.
    pub build: Option<OrbitBuild>,
    /// `recorded`, or `unrecorded` when the evidence holds no build or the
    /// claim holds no evidence at all.
    pub build_state: &'static str,
    /// The failing step the leaf's run record held.
    pub root_cause: Option<LeafRootCause>,
    /// `recorded`, or `unrecorded` like [`LeafRunEvidenceView::build_state`].
    pub root_cause_state: &'static str,
}

impl LeafRunEvidenceView {
    fn of(evidence: Option<LeafRunEvidence>) -> Self {
        let Some(evidence) = evidence else {
            return Self {
                provenance: None,
                recorded_at: None,
                job_id: None,
                build: None,
                build_state: "unrecorded",
                root_cause: None,
                root_cause_state: "unrecorded",
            };
        };
        let state = |recorded: bool| if recorded { "recorded" } else { "unrecorded" };
        let build_state = state(evidence.report.build.is_some());
        let root_cause_state = state(evidence.report.root_cause.is_some());
        Self {
            provenance: Some(evidence.provenance.as_str()),
            recorded_at: Some(evidence.recorded_at),
            job_id: Some(evidence.report.job_id),
            build: evidence.report.build,
            build_state,
            root_cause: evidence.report.root_cause,
            root_cause_state,
        }
    }
}

/// A settled claim's model and effort as only its follower's late reports
/// give them: the claim settled before the owner kept settlement records.
pub(crate) struct LateClaimAttribution {
    pub(crate) machine_id: String,
    pub(crate) task_id: String,
    pub(crate) claim_id: String,
    pub(crate) leaf_run_id: Option<String>,
    /// The crew the late report named, which keys the attempt with its model
    /// [ORB-24206].
    pub(crate) crew: Option<String>,
    pub(crate) crew_model: Option<String>,
    /// The effort's wire name, `None` inside for the provider default.
    pub(crate) reasoning_effort: Option<Option<String>>,
    /// Completed invocations the follower reported for the bound leaf run.
    pub(crate) leaf_invocations: Option<LeafInvocations>,
}

/// Every failure or release settlement a claimed leaf sent this owner,
/// newest first, settled at or after `since` when given. `reconcile`
/// first recovers an interrupted coordination commit; without it the
/// read is strictly read-only and refuses while one is pending.
pub fn leaf_settlements(
    rt: &Stored,
    since: Option<chrono::DateTime<chrono::Utc>>,
    reconcile: bool,
) -> Result<Vec<LeafSettlement>, OrbitError> {
    let mut settlements = settled_leaves(rt, reconcile)?
        .into_iter()
        .filter(|settlement| settlement.kind != Some(ClaimSettlementKind::Handoff))
        .filter(|settlement| {
            since.is_none_or(|since| {
                chrono::DateTime::parse_from_rfc3339(&settlement.settled_at)
                    .is_ok_and(|settled| settled >= since)
            })
        })
        .collect::<Vec<_>>();
    // Claim id breaks settled-at ties so the order is deterministic
    // across calls; hydration continuation pages through this order.
    settlements.sort_by(|a, b| {
        b.settled_at
            .cmp(&a.settled_at)
            .then_with(|| a.claim_id.cmp(&b.claim_id))
    });
    Ok(settlements)
}

/// Every settlement a claimed leaf sent this owner, typed handoffs
/// included, in no order. Strictly read-only unless `reconcile`.
pub(crate) fn settled_leaves(
    rt: &Stored,
    reconcile: bool,
) -> Result<Vec<LeafSettlement>, OrbitError> {
    let claims = if reconcile {
        task::resolve_execution_claims(rt)?
    } else {
        task::inspect_execution_claims(rt)?
    };
    Ok(project_settlements(rt, claims))
}

/// What the agent scorecards read of the claims: every settled leaf, as
/// [`settled_leaves`] lists it, and the late attribution of each
/// settled claim that holds no settlement record and that list leaves
/// out (its last event is no failure or release settlement), by claim.
/// Strictly read-only.
pub(crate) fn scorecard_claims(
    rt: &Stored,
) -> Result<(Vec<LeafSettlement>, Vec<LateClaimAttribution>), OrbitError> {
    let claims = task::inspect_execution_claims(rt)?;
    let late = claims
        .iter()
        .filter(|claim| {
            claim.settlement.is_none()
                && !claim.claim.phase.is_unsettled()
                && !SETTLEMENT_EVENTS.contains(&claim.last_event.as_str())
                && (claim.late_leaf_effort.is_some()
                    || claim.late_leaf_model.is_some()
                    || claim.leaf_invocations.is_some())
        })
        .map(|claim| LateClaimAttribution {
            machine_id: claim.claim.executed_on.machine_id.clone(),
            task_id: claim.claim.task_id.clone(),
            claim_id: claim.claim.claim_id.clone(),
            leaf_run_id: claim.bound_run.as_ref().map(|run| run.run_id.clone()),
            crew: claim
                .late_leaf_effort
                .as_ref()
                .and_then(|report| report.crew.clone()),
            crew_model: claim
                .late_leaf_model
                .as_ref()
                .map(|report| report.crew_model.clone()),
            reasoning_effort: claim
                .late_leaf_effort
                .as_ref()
                .map(|report| report.reasoning_effort.clone()),
            leaf_invocations: claim.leaf_invocations.clone(),
        })
        .collect();
    Ok((project_settlements(rt, claims), late))
}

fn project_settlements(rt: &Stored, claims: Vec<ClaimInspection>) -> Vec<LeafSettlement> {
    let mut history_cache: HashMap<String, Option<Vec<TaskHistoryEntry>>> = HashMap::new();
    claims
        .into_iter()
        .filter_map(|inspection| {
            let owner_completed_no_diff =
                owner_verified_complete_no_diff(rt, &inspection, &mut history_cache);
            LeafSettlement::of(inspection, owner_completed_no_diff)
        })
        .collect()
}

/// Whether the owner's durable task history recorded a system-authored
/// `final_recovery_completed` transition for this claim's bound leaf run id.
///
/// Only a `Fail` settlement with `evidence == "final_recovery"`,
/// `failure_class == Candidate`, and `!review_decision_pending` consults task
/// history. Unreadable task history fails closed (`false`) so an unverifiable
/// settlement remains a counted failure.
fn owner_verified_complete_no_diff(
    rt: &Stored,
    inspection: &ClaimInspection,
    history_cache: &mut HashMap<String, Option<Vec<TaskHistoryEntry>>>,
) -> bool {
    let Some(record) = inspection.settlement.as_ref() else {
        return false;
    };
    if record.kind != ClaimSettlementKind::Fail
        || record.evidence != ClaimSettlementEvidence::FinalRecovery
        || record.failure_class != Some(ClaimFailureClass::Candidate)
        || record.review_decision_pending
    {
        return false;
    }
    let Some(leaf_run_id) = inspection
        .bound_run
        .as_ref()
        .map(|run| run.run_id.trim())
        .filter(|id| !id.is_empty())
    else {
        return false;
    };
    let task_id = &inspection.claim.task_id;
    let history = history_cache.entry(task_id.clone()).or_insert_with(|| {
        match task::get_task_history(rt, task_id) {
            Ok(history) => Some(history),
            Err(error) => {
                tracing::warn!(
                    task_id = task_id.as_str(),
                    claim_id = inspection.claim.claim_id.as_str(),
                    %error,
                    "settlement accounting: owner task history unreadable; leaving final_recovery settlement counted as failure",
                );
                None
            }
        }
    });
    history.as_deref().is_some_and(|entries| {
        entries.iter().any(|entry| {
            entry.event == FINAL_RECOVERY_COMPLETED_EVENT
                && entry.by == task::SYSTEM_ACTOR_LABEL
                && entry.transition_run_id() == Some(leaf_run_id)
        })
    })
}
