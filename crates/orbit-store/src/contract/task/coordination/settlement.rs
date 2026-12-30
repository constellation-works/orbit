//! Claim settlement records and lifecycle mutation contracts.

use orbit_types::task::TaskStatus;
use serde::{Deserialize, Serialize};

use super::{
    AdmissionShipContract, ClaimAttribution, ClaimEvidence, ClaimRun, ExecutionClaim,
    ExecutionClaimPhase, ExecutionLocation, LeafRunEvidence, PreservedClaimCandidate,
    TaskCoordinationRow,
};

/// Maximum number of completed invocations retained for one claimed leaf run.
const MAX_LEAF_INVOCATIONS: usize = 256;

/// Maximum byte length of a string field on a reported leaf invocation.
const MAX_LEAF_INVOCATION_FIELD_BYTES: usize = 200;

/// Coordination row kind for immutable follower-reported leaf invocations.
pub(crate) const LEAF_INVOCATIONS_ROW_KIND: &str = "distributed-leaf-invocations-v1";

/// Largest reason a [`ClaimSettlementRecord`] keeps.
const MAX_SETTLEMENT_REASON_BYTES: usize = 1024;

const CLAIM_FAILED_NOTE_PREFIX: &str = "claimed leaf failed: ";

/// One completed invocation of a claimed leaf run, reported by its follower on
/// settlement or late report so owner cost, token and ranking analytics cover
/// follower-executed deliveries alongside owner-local ones.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeafInvocationReport {
    /// When the invocation completed.
    pub ts: chrono::DateTime<chrono::Utc>,
    /// Pipeline activity/step id (e.g. `implement_one`, `agent_implement`, `review`).
    pub activity_id: String,
    /// Canonical provider name, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Provider-reported or resolved model name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Wall time of the invocation in milliseconds.
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_create_tokens: u64,
    #[serde(default)]
    pub cache_create_1h_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    /// Provider-reported total cost in USD, when finite and non-negative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_cost_usd: Option<f64>,
    /// Derived cost in USD computed on the executing host (captures prompt-size
    /// tiers from `long_prompt_requests` when the owner lacks per-request rows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_cost_usd: Option<f64>,
    /// Dispatch identity (crew and reasoning effort) recorded for this invocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<orbit_types::telemetry::AgentExecutionIdentity>,
}

impl LeafInvocationReport {
    fn canonical_cost_bits(cost: Option<f64>) -> Option<u64> {
        cost.filter(|cost| cost.is_finite())
            .map(|cost| if cost == 0.0 { 0.0_f64 } else { cost }.to_bits())
    }

    /// Fixed wire field path when the whole invocation must be dropped.
    #[must_use]
    pub fn invalid_invocation_field(&self) -> Option<&'static str> {
        let activity_id = self.activity_id.trim();
        if activity_id.is_empty() || activity_id.len() > MAX_LEAF_INVOCATION_FIELD_BYTES {
            return Some("activity_id");
        }
        self.execution
            .as_ref()
            .and_then(|execution| execution.crew.as_ref())
            .filter(|crew| crew.len() > MAX_LEAF_INVOCATION_FIELD_BYTES)
            .map(|_| "execution.crew")
    }

    /// Sanitize untrusted wire fields: trim bounded strings, drop invalid
    /// entries, and strip non-finite or negative costs.
    #[must_use]
    pub fn sanitize(self) -> Option<Self> {
        if self.invalid_invocation_field().is_some() {
            return None;
        }
        let bounded = |value: Option<String>| {
            value.map(|raw| raw.trim().to_string()).filter(|trimmed| {
                !trimmed.is_empty() && trimmed.len() <= MAX_LEAF_INVOCATION_FIELD_BYTES
            })
        };
        let clean_cost = |cost: Option<f64>| {
            cost.filter(|cost| cost.is_finite() && *cost >= 0.0)
                .map(|cost| if cost == 0.0 { 0.0 } else { cost })
        };
        Some(Self {
            ts: self.ts,
            activity_id: self.activity_id.trim().to_string(),
            provider: bounded(self.provider),
            model: bounded(self.model),
            duration_ms: self.duration_ms,
            input_tokens: self.input_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_create_tokens: self.cache_create_tokens,
            cache_create_1h_tokens: self.cache_create_1h_tokens,
            output_tokens: self.output_tokens,
            provider_cost_usd: clean_cost(self.provider_cost_usd),
            derived_cost_usd: clean_cost(self.derived_cost_usd),
            execution: self.execution,
        })
    }
}

impl PartialEq for LeafInvocationReport {
    fn eq(&self, other: &Self) -> bool {
        self.ts == other.ts
            && self.activity_id == other.activity_id
            && self.provider == other.provider
            && self.model == other.model
            && self.duration_ms == other.duration_ms
            && self.input_tokens == other.input_tokens
            && self.cache_read_tokens == other.cache_read_tokens
            && self.cache_create_tokens == other.cache_create_tokens
            && self.cache_create_1h_tokens == other.cache_create_1h_tokens
            && self.output_tokens == other.output_tokens
            && Self::canonical_cost_bits(self.provider_cost_usd)
                == Self::canonical_cost_bits(other.provider_cost_usd)
            && Self::canonical_cost_bits(self.derived_cost_usd)
                == Self::canonical_cost_bits(other.derived_cost_usd)
            && self.execution == other.execution
    }
}

impl Eq for LeafInvocationReport {}

/// Immutable sidecar row holding the completed invocations a follower reported
/// for one settled claimed leaf run, keyed by `claim_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeafInvocations {
    /// The executing machine, from the trusted session, never from the payload.
    pub machine_id: String,
    /// The leaf run bound to the claim.
    pub run_id: String,
    /// The owner task this claim executed.
    pub task_id: String,
    /// Completed invocations of that leaf run, in chronological order.
    pub invocations: Vec<LeafInvocationReport>,
    pub recorded_at: String,
}

impl LeafInvocations {
    /// Whether `other` reports the same invocations for the same leaf.
    #[must_use]
    pub fn same_fact(&self, other: &Self) -> bool {
        self.machine_id == other.machine_id
            && self.run_id == other.run_id
            && self.task_id == other.task_id
            && self.invocations == other.invocations
    }
}

/// A typed release the owner applied, kept on the claim's lifecycle state so
/// the task's release budget can count it [ORB-14257].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimReleaseRecord {
    pub class: orbit_types::workflow::ClaimFailureClass,
    pub reason: String,
    pub released_at: String,
    /// Set on the settlement that exhausted the budget and blocked the task;
    /// releases before it no longer count.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub budget_exhausted: bool,
    /// [ORB-14634] The release was for a forge outage
    /// ([`ClaimEvidence::forge_hold`]), which blames neither the drain's host
    /// nor its crew: admission does not keep the task from that drain.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forge_unavailable: bool,
    /// [ORB-14695] The release was for a provider usage limit
    /// (`ClaimFailure::provider_limit`), which does not count against the
    /// task's release budget.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provider_limit: bool,
    /// The release was for the owner's own busy store
    /// (`ClaimFailure::owner_busy`), which blames neither the drain's host
    /// nor its crew nor the task: admission does not keep the task or the
    /// host from that drain, and the release does not count against the
    /// task's release budget.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owner_busy: bool,
    /// The release was a task-scoped delivery hold (such as a retained
    /// stale-branch setup refusal), which holds only that task for operator
    /// inspection and blames neither the drain's host nor its crew.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delivery_hold: bool,
    /// The release limited the task to this OS
    /// (`ClaimFailure::os_requirement`): the drain's host could not run a
    /// required check, which suppresses that task, not the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_os: Option<orbit_types::task::HostOs>,
}

impl ClaimReleaseRecord {
    /// Whether this release counts against the task's release budget.
    #[must_use]
    pub fn budgeted(&self) -> bool {
        self.class.budgeted() && !self.provider_limit && !self.owner_busy
    }
}

/// What a claimed leaf's settlement told the owner, kept on the claim's
/// lifecycle state [ORB-14439]. The leaf ran on another host, so the owner's
/// run history never records it; this is the owner's only durable account of
/// why it ended and of the crew and model it ran as. Claims settled before
/// the record existed carry none, and a typed handoff records one only since
/// the record kept the leaf's crew and model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimSettlementRecord {
    /// The settlement the leaf sent. A release the owner turned into a
    /// failure still reads `release`; the claim's phase says what applied.
    pub kind: ClaimSettlementKind,
    /// The most specific evidence the settlement carried.
    pub evidence: ClaimSettlementEvidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<orbit_types::workflow::ClaimFailureClass>,
    /// A review refusal awaiting a recorded decision, rather than an
    /// implementation failure. The claim's blocking outcome is unchanged.
    /// Missing on settlements from older builds; those default to false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review_decision_pending: bool,
    /// The typed failure's reason, else the settlement summary; bounded.
    pub reason: String,
    /// The crew the leaf ran as: the settlement's own report, else the crew
    /// its typed failure or unusable provider named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew: Option<String>,
    /// The model the leaf's crew resolved to, when its follower reported it.
    /// Absent for a follower that predates the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew_model: Option<String>,
    /// The leaf's worktree branch, when its follower reported it. Absent for
    /// a follower that predates the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The leaf's absolute worktree path on its executing machine, when its
    /// follower reported it. Absent for a follower that predates the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    /// The leaf's effective reasoning effort, when its follower reported it,
    /// in the agent scorecards' encoding: the effort's wire name, `null` for
    /// the provider default, and absent when the follower did not know it or
    /// predates the report. Attribution only, like `crew_model`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "super::claim::reported_effort"
    )]
    pub reasoning_effort: Option<Option<String>>,
    /// The first leaf step that did not complete, when the leaf kept a
    /// candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_step_id: Option<String>,
    pub settled_at: String,
}

impl ClaimSettlementRecord {
    /// The record of `evidence`. Crew and model come from the evidence's own
    /// report first, then from what the follower `reported` beside it, and
    /// the crew last from the typed failure or unusable provider.
    #[must_use]
    pub fn of(
        kind: ClaimSettlementKind,
        evidence: &ClaimEvidence,
        reported: &ClaimAttribution,
        settled_at: String,
    ) -> Self {
        let named = |value: &Option<String>| value.clone().filter(|value| !value.trim().is_empty());
        let failure = evidence.failure.as_ref();
        let reason = failure
            .map(|failure| failure.reason.as_str())
            .or(evidence.summary.as_deref())
            .unwrap_or_default()
            .trim();
        let cut = orbit_common::text::floor_char_boundary(reason, MAX_SETTLEMENT_REASON_BYTES);
        Self {
            kind,
            evidence: ClaimSettlementEvidence::of(evidence),
            failure_class: failure.map(|failure| failure.class),
            review_decision_pending: failure.is_some_and(|failure| failure.review_decision_pending),
            reason: reason[..cut].to_string(),
            crew: named(&evidence.crew)
                .or_else(|| named(&reported.crew))
                .or_else(|| failure.and_then(|failure| failure.crew.clone()))
                .or_else(|| {
                    evidence
                        .provider_unavailable
                        .as_ref()
                        .and_then(|provider| provider.crew.clone())
                }),
            crew_model: named(&evidence.crew_model).or_else(|| named(&reported.crew_model)),
            branch: named(&reported.branch),
            worktree_path: named(&reported.worktree_path),
            reasoning_effort: reported.reasoning_effort.as_ref().and_then(|effort| {
                match effort.as_deref().map(str::trim) {
                    None => Some(None),
                    Some("") => None,
                    Some(name) => Some(Some(name.to_string())),
                }
            }),
            failed_step_id: failure
                .and_then(|failure| failure.candidate.as_ref())
                .and_then(|candidate| candidate.failed_step_id.clone()),
            settled_at,
        }
    }
}

/// The status note of the owner's `claim_failed` history entry: what the
/// leaf's settlement told the owner, in the `key=value` shape of a run
/// failure's note (`workflow run failed: job=…, run_id=…, error=…`), so task
/// history and every reader of it see the cause. The settlement record stays
/// the typed source; claims failed before the note existed record none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimFailedNote {
    /// The machine the leaf ran on, by name when the claim recorded one.
    pub host: String,
    /// The leaf run, on the executing host's store; `None` when the claim
    /// failed before a leaf was bound.
    pub run_id: Option<String>,
    pub evidence: ClaimSettlementEvidence,
    pub failure_class: Option<orbit_types::workflow::ClaimFailureClass>,
    pub failed_step_id: Option<String>,
    /// The settlement's bounded reason, redacted when rendered.
    pub reason: String,
}

impl ClaimFailedNote {
    #[must_use]
    pub fn of(
        record: &ClaimSettlementRecord,
        executed_on: &orbit_types::task::ExecutionLocation,
        run: Option<&ClaimRun>,
    ) -> Self {
        Self {
            host: executed_on
                .machine_name
                .clone()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| executed_on.machine_id.clone()),
            run_id: run.map(|run| run.run_id.clone()),
            evidence: record.evidence,
            failure_class: record.failure_class,
            failed_step_id: record.failed_step_id.clone(),
            reason: record.reason.clone(),
        }
    }

    /// The note text. Field values never contain the `, ` separator, and the
    /// reason, last, is redacted.
    #[must_use]
    pub fn text(&self) -> String {
        let value = |value: Option<&str>| {
            value
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map_or_else(|| "-".to_string(), |value| value.replace([',', ' '], "_"))
        };
        let reason = orbit_common::security::redaction::redact_all(self.reason.trim());
        format!(
            "{CLAIM_FAILED_NOTE_PREFIX}host={}, run_id={}, evidence={}, failure_class={}, \
             failed_step={}, error={}",
            value(Some(&self.host)),
            value(self.run_id.as_deref()),
            self.evidence.as_str(),
            value(self.failure_class.map(|class| class.as_str())),
            value(self.failed_step_id.as_deref()),
            if reason.is_empty() { "-" } else { &reason },
        )
    }

    /// Read a note [`Self::text`] wrote; `None` for any other note.
    #[must_use]
    pub fn parse(note: &str) -> Option<Self> {
        let rest = note.strip_prefix(CLAIM_FAILED_NOTE_PREFIX)?;
        let (header, reason) = rest.split_once(", error=")?;
        let mut fields = std::collections::BTreeMap::new();
        for field in header.split(", ") {
            let (key, value) = field.split_once('=')?;
            fields.insert(key, Some(value).filter(|value| *value != "-"));
        }
        let field = |key: &str| fields.get(key).copied().flatten().map(str::to_string);
        Some(Self {
            host: field("host").unwrap_or_default(),
            run_id: field("run_id"),
            evidence: ClaimSettlementEvidence::parse(fields.get("evidence").copied().flatten()?)?,
            failure_class: match field("failure_class") {
                Some(class) => Some(serde_json::from_value(serde_json::Value::String(class)).ok()?),
                None => None,
            },
            failed_step_id: field("failed_step"),
            reason: if reason == "-" {
                String::new()
            } else {
                reason.to_string()
            },
        })
    }
}

/// Which settlement a claimed leaf sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimSettlementKind {
    /// The leaf failed its claim; the owner blocks the task.
    Fail,
    /// The leaf gave its claim back unfinished.
    Release,
    /// The leaf handed off its typed candidate; the record keeps its crew and
    /// model, and its execution summary as the reason.
    Handoff,
}

/// The evidence class of a claimed leaf's settlement, most specific first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimSettlementEvidence {
    /// [`ClaimEvidence::provider_unavailable`].
    ProviderUnavailable,
    /// [`ClaimEvidence::baseline_red`].
    BaselineRed,
    /// [`ClaimEvidence::forge_hold`].
    ForgeUnavailable,
    /// [`ClaimEvidence::evidence_hold`].
    EvidenceHold,
    /// [`ClaimEvidence::final_recovery`].
    FinalRecovery,
    /// Only a typed [`ClaimEvidence::failure`].
    Failure,
    /// Only a summary: an untyped settlement, such as a leaf that never
    /// launched because the owner refused its bind, or a typed handoff.
    Summary,
}

impl ClaimSettlementEvidence {
    #[must_use]
    pub fn of(evidence: &ClaimEvidence) -> Self {
        if evidence.provider_unavailable.is_some() {
            Self::ProviderUnavailable
        } else if evidence.baseline_red.is_some() {
            Self::BaselineRed
        } else if evidence.forge_hold.is_some() {
            Self::ForgeUnavailable
        } else if evidence.evidence_hold.is_some() {
            Self::EvidenceHold
        } else if evidence.final_recovery.is_some() {
            Self::FinalRecovery
        } else if evidence.failure.is_some() {
            Self::Failure
        } else {
            Self::Summary
        }
    }

    /// The class's wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProviderUnavailable => "provider_unavailable",
            Self::BaselineRed => "baseline_red",
            Self::ForgeUnavailable => "forge_unavailable",
            Self::EvidenceHold => "evidence_hold",
            Self::FinalRecovery => "final_recovery",
            Self::Failure => "failure",
            Self::Summary => "summary",
        }
    }

    /// The class a wire name names.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        [
            Self::ProviderUnavailable,
            Self::BaselineRed,
            Self::ForgeUnavailable,
            Self::EvidenceHold,
            Self::FinalRecovery,
            Self::Failure,
            Self::Summary,
        ]
        .into_iter()
        .find(|class| class.as_str() == name)
    }
}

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
pub struct ClaimInspection {
    pub claim: ExecutionClaim,
    pub bound_run: Option<ClaimRun>,
    pub created_at: String,
    pub updated_at: String,
    pub last_event: String,
    pub age_seconds: Option<i64>,
    pub unresolved_merge_intent: Option<String>,
    pub landing_invalidated: bool,
    /// [ORB-14257] The typed failure release the owner applied to this claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<ClaimReleaseRecord>,
    /// [ORB-14257] The candidate this claim's failure or release preserved,
    /// offered to the task's next claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preserved_candidate: Option<PreservedClaimCandidate>,
    /// [ORB-14439] The settlement the claim's leaf sent: its failure, its
    /// release or its typed handoff. Handoff attribution is projected from
    /// a separate immutable coordination row; lifecycle storage retains the
    /// fail/release vocabulary older readers support.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settlement: Option<ClaimSettlementRecord>,
    /// Mid-run steering's watermark for the claim's bound leaf run, recorded
    /// through [`ClaimMutation::Steering`]. It belongs to that run, and every
    /// settlement keeps it, so a later run continuing the claim's candidate
    /// starts from it rather than delivering the same comments again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steering: Option<orbit_types::workflow::SteeringWatermark>,
    /// [ORB-20906] The leaf run's job, build and failing step, projected from
    /// the claim's separate immutable evidence row. Never part of the
    /// lifecycle state a mutation rewrites.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leaf_run_evidence: Option<LeafRunEvidence>,
    /// The follower's late effort report for this claim, projected from its
    /// immutable row. A settlement record holding no effort is filled from
    /// it; a claim that settled before the owner kept settlement records
    /// has only this [ORB-24150]. Never part of the lifecycle state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub late_leaf_effort: Option<LateLeafEffort>,
    /// The follower's late report of the leaf's implementing model,
    /// projected from its immutable row like [`Self::late_leaf_effort`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub late_leaf_model: Option<LateLeafModel>,
    /// The executing machine's newest report of the live leaf, projected from
    /// its own row. Never part of the lifecycle state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leaf_observation: Option<LeafObservation>,
    /// The completed invocations the executing machine reported for the
    /// claim's bound leaf run, projected from its own immutable row. Never
    /// part of the lifecycle state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leaf_invocations: Option<LeafInvocations>,
}

impl ClaimInspection {
    /// The executing machine's report of the bound run, while it still speaks
    /// for that run at `now`.
    #[must_use]
    pub fn fresh_leaf_observation(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Option<&LeafObservation> {
        let bound = self.bound_run.as_ref()?;
        self.leaf_observation.as_ref().filter(|observation| {
            observation.machine_id == bound.machine_id
                && observation.run_id == bound.run_id
                && observation.fresh(now)
        })
    }
}

/// What the machine executing a claimed leaf last reported about it: that the
/// run's worker is alive, and whether it is stalled on its own memory limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeafObservation {
    /// The reporting machine, from the trusted session, never from the report.
    pub machine_id: String,
    /// The leaf run the claim is bound to.
    pub run_id: String,
    /// When the owner received the report, on the owner's clock.
    pub received_at: chrono::DateTime<chrono::Utc>,
    /// When the run's sustained memory stall began; absent when it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_stalled_since: Option<chrono::DateTime<chrono::Utc>>,
}

impl LeafObservation {
    /// Whether the report still speaks for the run at `now`.
    #[must_use]
    pub fn fresh(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        now - self.received_at
            < chrono::TimeDelta::minutes(crate::contract::RUN_OBSERVATION_TTL_MINUTES)
    }
}

/// What a claimed leaf's task-context prompt carried, as the leaf records it
/// on its owner through [`ClaimMutation::Steering`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClaimSteeringRecord {
    /// The prompt carried no steering block; `newest` is the newest comment
    /// it included.
    Snapshot {
        step_id: String,
        newest: Option<orbit_types::workflow::CommentLogMark>,
        built_at: chrono::DateTime<chrono::Utc>,
    },
    /// The prompt led with a steering block carrying `delivered` in full and
    /// cutting `truncated` down. Every operator comment up to `through` has
    /// now reached one of the run's prompts in full. The owner records a
    /// `steering_delivered` task history event in the same commit.
    Delivery {
        step_id: String,
        through: Option<orbit_types::workflow::CommentLogMark>,
        delivered: Vec<orbit_types::workflow::CommentLogMark>,
        truncated: Vec<orbit_types::workflow::CommentLogMark>,
        built_at: chrono::DateTime<chrono::Utc>,
    },
}

/// A claimed leaf's steering records, read from its owner.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimSteeringReading {
    /// The watermark the leaf's own claim recorded; absent until its run
    /// built a task-context prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<orbit_types::workflow::SteeringWatermark>,
    /// The watermark of the task's most recent other claim that recorded
    /// one: the baseline for a leaf that carries that claim's candidate and
    /// built no prompt of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited: Option<orbit_types::workflow::SteeringWatermark>,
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
    pub census: Option<super::ExecutorCensusEntry>,
    /// System comments of CI observations landing in this commit.
    pub observation_comments: Vec<String>,
}

/// A follower's late report of the reasoning effort a leaf it already settled
/// ran at [ORB-24115]: the effort its settlement did not carry, read afterwards
/// from the follower's own records by the rule it reports at settlement. The
/// owner keeps it in its own immutable row beside the claim, and a claim
/// inspection fills an absent [`ClaimSettlementRecord::reasoning_effort`] from
/// it, so the agent scorecards count it exactly as a reported settlement.
/// Attribution only, like the settlement's own report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LateLeafEffort {
    /// The machine that reported it: the claim's executing machine, from the
    /// trusted session, never from the report.
    pub machine_id: String,
    /// The leaf run the claim was bound to.
    pub run_id: String,
    /// The effort's wire name, or `null` for the provider default. Always
    /// present: a report of an unknown effort is never sent.
    pub reasoning_effort: Option<String>,
    /// The crew the leaf run used, as the report carried it [ORB-24206]. Absent
    /// when the follower predates the field or did not know the crew. The
    /// attempt is keyed to this crew and the model read with it, not to the
    /// task's crew at the attempt's start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew: Option<String>,
    pub recorded_at: String,
}

impl LateLeafEffort {
    /// Whether `other` reports the same effort for the same leaf.
    #[must_use]
    pub fn same_fact(&self, other: &Self) -> bool {
        self.machine_id == other.machine_id
            && self.run_id == other.run_id
            && self.reasoning_effort == other.reasoning_effort
    }
}

/// A crew added to an already-recorded late effort report. Kept in its own
/// immutable row so a newer follower can enrich a crewless report without
/// rewriting the effort row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LateLeafCrew {
    /// The machine that reported it: the claim's executing machine, from the
    /// trusted session, never from the report.
    pub machine_id: String,
    /// The leaf run the claim was bound to.
    pub run_id: String,
    /// The effort report this crew enriches.
    pub reasoning_effort: Option<String>,
    /// The crew the leaf run used.
    pub crew: String,
    pub recorded_at: String,
}

/// A follower's late report of the model a leaf it already settled ran its
/// implementing agent on [ORB-24150], read from the follower's own records
/// by the rule that reads the effort (the leaf's main implementing
/// invocation, else its latest matching launch record), never from a crew
/// name or configuration. Kept in its own immutable row beside the claim;
/// a claim inspection fills an absent [`ClaimSettlementRecord::crew_model`]
/// from it. Attribution only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LateLeafModel {
    /// The machine that reported it: the claim's executing machine, from the
    /// trusted session, never from the report.
    pub machine_id: String,
    /// The leaf run the claim was bound to.
    pub run_id: String,
    pub crew_model: String,
    pub recorded_at: String,
}

impl LateLeafModel {
    /// Whether `other` reports the same model for the same leaf.
    #[must_use]
    pub fn same_fact(&self, other: &Self) -> bool {
        self.machine_id == other.machine_id
            && self.run_id == other.run_id
            && self.crew_model == other.crew_model
    }
}

/// What recording a late model report for a settled claim did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LateLeafModelWrite {
    /// The report was recorded.
    Recorded,
    /// The claim already holds this model; nothing was written.
    Replayed,
    /// The claim already holds a different model, which stands. `held` is
    /// that model.
    Conflict { held: String },
}

/// Attribution fields a follower sends in a late report for a settled claim.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LateLeafReport {
    /// Reasoning effort wire name, or `None` for the provider default.
    pub effort: Option<String>,
    /// Crew the leaf run used, when known.
    pub crew: Option<String>,
    /// Implementing model the leaf run used, when known.
    pub model: Option<String>,
    /// Completed invocations of the leaf run, when reported.
    pub invocations: Vec<LeafInvocationReport>,
}

/// What recording late invocation telemetry for a settled claim did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LateLeafInvocationsWrite {
    /// The invocations were recorded.
    Recorded,
    /// The claim already holds identical invocations; nothing was written.
    Replayed,
    /// The claim already holds different invocations, which stand.
    Conflict,
}

/// What a late report for a settled claim did: its effort and, when it
/// carried them, its model and invocations. A conflict on any writes none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LateLeafReportWrite {
    pub effort: LateLeafEffortWrite,
    pub model: Option<LateLeafModelWrite>,
    pub invocations: Option<LateLeafInvocationsWrite>,
}

/// What recording a late effort report for a settled claim did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LateLeafEffortWrite {
    /// The report was recorded.
    Recorded,
    /// The claim already holds this effort, on its settlement or from an
    /// earlier report; nothing was written.
    Replayed,
    /// The claim already holds a different effort, which stands; nothing was
    /// written. `held` is that effort (`None` for the provider default).
    Conflict { held: Option<String> },
}

/// Sanitize and bound a follower's reported invocation list.
#[must_use]
pub fn sanitize_leaf_invocations(
    reports: impl IntoIterator<Item = LeafInvocationReport>,
) -> Vec<LeafInvocationReport> {
    reports
        .into_iter()
        .filter_map(LeafInvocationReport::sanitize)
        .take(MAX_LEAF_INVOCATIONS)
        .collect()
}
