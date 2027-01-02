use orbit_types::task::TaskStatus;
use serde::{Deserialize, Serialize};

use super::ClaimSteeringRecord;
use crate::contract::{
    AdmissionShipContract, ClaimEvidence, ClaimRun, ExecutionClaimPhase, ExecutionLocation,
    ExecutorCensusEntry, LeafObservation, TaskCoordinationRow,
};

/// A claimed leaf ended because its crew's provider could not be used on the
/// executing host (an authentication failure, for instance), not because the
/// work failed. Its claim is released to the backlog and the crew is excluded
/// on the executor: for the rest of its drain window after an authentication
/// failure, for a bounded backoff after a capacity failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderUnavailable {
    /// The crew the leaf ran as.
    pub crew: Option<String>,
    /// The provider's own diagnostic, bounded.
    pub reason: String,
}

/// [ORB-13907] A claimed leaf's final-recovery decision, carried to the owner
/// by the leaf's failure settlement instead of being written by the follower.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimFinalRecovery {
    /// The leaf run whose final recovery decided.
    pub run_id: String,
    /// The decision as the leaf's agent proposed it. The owner verifies a
    /// `complete_no_diff` commit against its own base branch.
    pub decision: orbit_types::workflow::FinalRecoveryDecision,
    /// Whose fault the leaf's recovery found the failure to be; a settlement
    /// from a follower that predates faults carries `unknown`.
    #[serde(default)]
    pub fault: orbit_types::workflow::FaultAttribution,
}

/// Worker-owned documents and coordination metadata. Lifecycle transitions
/// remain governed by the claim state machine, including typed review handoff.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimWorkerUpdate {
    pub evidence: ClaimEvidence,
    pub plan: Option<String>,
    pub context_files: Option<Vec<String>>,
    pub external_refs: Vec<orbit_types::task::ExternalRef>,
    pub status: Option<TaskStatus>,
    pub expected_status: Option<TaskStatus>,
    pub status_note: Option<String>,
    /// Structured candidate-resume outcome recorded by the claimed leaf's
    /// `candidate_resume` step. Verified against the claim's bound run on the
    /// owner and recorded on `candidate_resume` task history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_resume: Option<Box<orbit_types::task::CandidateResumeDecision>>,
    /// Host-only PR evidence turn or remaining gap. The owner verifies the
    /// decision kind and the running claim's bound run before recording it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_history: Option<Box<orbit_types::task::TaskDecision>>,
}

/// Recovery disposition for a stopped landing attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandingStopDisposition {
    Hold,
    Repair,
    Requeue,
}

impl Serialize for LandingStopDisposition {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        LandingStopWire {
            repairable: *self == Self::Repair,
            requeue: *self == Self::Requeue,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for LandingStopDisposition {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = LandingStopWire::deserialize(deserializer)?;
        Ok(if wire.requeue {
            Self::Requeue
        } else if wire.repairable {
            Self::Repair
        } else {
            Self::Hold
        })
    }
}

#[derive(Serialize, Deserialize)]
struct LandingStopWire {
    #[serde(default)]
    repairable: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    requeue: bool,
}

/// Internal lifecycle operations. Typed handoffs validate owner observations and durable
/// evidence inside the ownership/phase boundary. Approval records completion authority;
/// no operation here executes an external merge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClaimMutation {
    Bind {
        run: ClaimRun,
        ship: AdmissionShipContract,
    },
    Evidence(ClaimEvidence),
    Update(ClaimWorkerUpdate),
    /// Friction allocation and publication share the claim's commit transaction.
    Friction(crate::contract::FrictionAddParams),
    AcceptHandoff(orbit_types::workflow::handoff::TaskHandoff),
    ApproveHandoff {
        handoff_id: String,
        candidate: orbit_types::workflow::handoff::HandoffCandidate,
    },
    /// Constructed only after dashboard operator admission, never by a worker payload.
    #[serde(skip_deserializing)]
    ApproveHeldPullRequest {
        handoff_id: String,
        candidate: orbit_types::workflow::handoff::HandoffCandidate,
        shown: Box<orbit_types::workflow::handoff::HeldPullRequest>,
    },
    RevokeHandoff {
        handoff_id: String,
        reason: String,
    },
    Fail(ClaimEvidence),
    /// Mid-run steering's watermark for the claim's bound leaf run
    /// (`docs/design/mid-run-steering/2_design.md` §3): the leaf records on
    /// the owner what each task-context prompt it built carried, so the
    /// owner's record, never the leaf's replica, is what its promotion gate
    /// reads. Only the bound leaf may send it, while its claim runs.
    Steering(ClaimSteeringRecord),
    /// The executor gives an unfinished claim back: the task returns to the
    /// backlog and the claim is revoked. The summary is the reason and is
    /// required; the comment, when present, is posted on the task.
    Release(ClaimEvidence),
    Recover {
        status: TaskStatus,
        reason: String,
        /// The phase the operator observed. It is part of the mutation's
        /// receipt identity, so an identical request replays its recorded
        /// recovery after the claim has moved to `Revoked`, while reuse of
        /// the same request key against a different observed phase is a
        /// mismatched reuse. The transactional application enforces it as
        /// a precondition of a fresh recovery.
        expected_phase: ExecutionClaimPhase,
        /// The claim's `updated_at` the caller inspected before deciding the
        /// claim abandoned. A fresh recovery is refused as stale when the
        /// claim recorded any event since, so evidence of life that lands
        /// between the inspection and this transaction keeps the claim, even
        /// when its phase is unchanged. It is a precondition like the phase
        /// but never part of the receipt identity: an identical request
        /// replays its recorded recovery after the claim has since moved.
        #[serde(skip)]
        observed_updated_at: Option<String>,
        /// The claim's separate leaf-observation row inspected before deciding
        /// the claim abandoned. `None` omits the check (direct operator
        /// recovery and local task closure). `Some(observed)` pins the
        /// snapshot: a fresh recovery is refused as stale when the stored
        /// observation changed since inspection or is currently fresh for the
        /// bound run, even when the claim's own `updated_at` did not change.
        /// Never part of the receipt identity, so an identical request replays
        /// its recorded recovery.
        #[serde(skip)]
        observed_leaf_observation: Option<Option<LeafObservation>>,
    },
    /// Durable guard for the later external merge consumer. Only operators can record
    /// or reconcile intent; revocation cannot race past an unresolved intent.
    MergeIntent {
        intent_id: String,
        resolved: bool,
        evidence: String,
    },
    /// Reserve the single live landing attempt for a handoff, or record the
    /// owner job that carries the reserved attempt. Handoff identity is the
    /// deduplication key; a stopped attempt reopens as the next attempt. A
    /// dispatched attached attempt requires exact terminal owner-job evidence
    /// from the owner store, retained as a stop in the attempt history.
    DispatchLanding {
        handoff_id: String,
        job_run_id: Option<String>,
    },
    /// Atomically compare a stopped, terminal-job dispatched, or uncertain
    /// attempt and reserve its retry; caller-supplied state is never stop proof.
    RetryLanding(orbit_types::workflow::handoff::LandingRetryRequest),
    /// Owner-only durable base-update reservation; acceptance remains immutable.
    ReserveBaseUpdate(orbit_types::workflow::PrBaseUpdateReservation),
    /// Attach only the run carrying this receipt's exact reserved attempt.
    AttachLandingRetry {
        handoff_id: String,
        request_key: String,
        job_run_id: String,
    },
    /// Record in task history that the live landing attempt waits for its
    /// base to recover. Changes no attempt, authority, phase or status.
    RecordLandingWait {
        handoff_id: String,
        reason: String,
    },
    /// Append one of the narrowly allowed CI observations to a live landing
    /// attempt. The store validates the event name before writing history.
    RecordLandingHistory {
        handoff_id: String,
        event: String,
        note: String,
        /// The typed decision the entry carries. Only a
        /// `ci_check_rerun_reserved` entry carries one: its plan.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision: Option<orbit_types::task::TaskDecision>,
    },
    /// [ORB-24233] Record a `completion_held` hold on the task of a live
    /// landing attempt: the history entry carrying the hold decision and one
    /// system comment. Changes no status and no claim authority.
    RecordLandingCompletionHold {
        handoff_id: String,
        history: orbit_types::task::TaskHistoryEntry,
        comment: String,
    },
    /// Complete an authorized landing against verified external merge evidence.
    /// Refused while a merge intent is unresolved or the authority is stale.
    CompleteLanding {
        handoff_id: String,
        evidence: String,
    },
    /// Settle a handed-off claim whose landing stopped, or whose completion
    /// authority an operator revoked, and whose candidate pull request then
    /// merged outside Orbit. The task moves `review -> done` with `note` in
    /// the commit that ends the claim: `landed` under authority that still
    /// stands, else `revoked`. It grants no completion authorization, records
    /// no merge intent and leaves a revoked landing request revoked. Refused
    /// for any other pull request or branch, a dispatched landing attempt, an
    /// unresolved merge intent, or a task whose unmet-criteria report still
    /// holds in this commit.
    SettleExternalMerge {
        handoff_id: String,
        pull_request: u64,
        base_branch: String,
        merge_commit: String,
        note: String,
        /// Independently verified by the owner for a stopped authorized handoff.
        /// Absent on the historical operator-revoked settlement path.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verified_candidate_head: Option<String>,
        /// Post-handoff evidence the owner observed on the verified merge,
        /// weighed against the task's report as it stands in this commit.
        /// Refused when completion authority is revoked.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        observed: Vec<orbit_types::workflow::ObservedEvidence>,
    },
    /// Stop the live attempt with durable evidence, leaving the task in review.
    /// A `repairable` stop — the candidate conflicts with, or is stale
    /// against, its base — instead moves an original claim to
    /// `repair_pending`, and blocks the task when the claim is already its
    /// repair [ORB-14261]. A `requeue` stop — the candidate fails its own
    /// required check after that repair is spent — ends the claim and
    /// returns the task to the backlog with the candidate and the stop
    /// evidence kept for its next run, and blocks the task once its landing
    /// repair budget is spent [ORB-16890].
    StopLanding {
        handoff_id: String,
        reason: String,
        #[serde(flatten)]
        disposition: LandingStopDisposition,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimMutationResult {
    /// Owner-measured revision of the winning failure commit. Older receipts
    /// lack this fence and must not initiate automatic final recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_revision: Option<crate::contract::FinalRecoveryTaskRevision>,
    pub claim_id: String,
    pub phase: ExecutionClaimPhase,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub friction: Option<orbit_types::record::FrictionRecord>,
}

/// A claim mutation's result and whether this call committed it. Exactly one
/// call commits a mutation; every replay of its receipt, including one that
/// raced the commit, reports `committed: false`. Never persisted: the receipt
/// keeps only the result, so a replay returns the original result unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimMutationOutcome {
    pub result: ClaimMutationResult,
    pub committed: bool,
}

/// SQL effects checked and published at the journal's existing commit point.
#[derive(Debug, Clone, Default)]
pub(crate) struct ClaimCommitEffects {
    pub replacements: Vec<(TaskCoordinationRow, TaskCoordinationRow)>,
    pub release_reservation: Option<String>,
    pub friction: Option<(crate::contract::FrictionAddParams, String)>,
    pub execution_origin: Option<ExecutionLocation>,
    pub worker_update: Option<ClaimWorkerUpdate>,
    /// Culprit tasks an accepted handoff attributes the task's regression
    /// to, added to its relations as `regression_from` in this commit.
    pub regression_from: Vec<String>,
    /// The claim id and bound run a worker's evidence write was authenticated
    /// against, which the owner stamps on coverage it commits [ORB-15962].
    pub claimed_submission: Option<(String, ClaimRun)>,
    /// The requesting executor's census row an admission upserts with its
    /// receipt [ORB-17304].
    pub census: Option<ExecutorCensusEntry>,
    /// System comments of CI observations landing in this commit.
    pub observation_comments: Vec<String>,
}
