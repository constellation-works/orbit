//! Persisted request and resolution data and request builders.

use serde::{Deserialize, Serialize};

use super::act::ActCouncil;
use super::binding::DecisionBinding;
use super::gates::{DecisionGate, MODEL_ANSWER_CONFIRM, MODEL_ANSWER_VETO};
use super::options::{DecisionAction, DecisionAnswer, DecisionRiskTier};
use crate::task::{TaskHistoryEntry, TaskStatus};
use crate::workflow::activity_job::ScriptGrantRequest;
use crate::workflow::{
    ConsensusCallRequest, ConsensusCallRoute, ConsensusDecision, ConsensusDispute,
    ConsensusElection, ConsensusList, ConsensusVerdict, ELECTION_KEPT_PROVENANCE,
    ResidentGrantRequest,
};

/// History event that raises a [`DecisionRequest`].
pub const DECISION_REQUESTED_EVENT: &str = "decision_requested";

/// History event with the id of a plugin request the raiser withdrew.
pub const DECISION_WITHDRAWN_EVENT: &str = "decision_withdrawn";

/// History event retiring a request, with its id in the note.
pub const DECISION_SUPERSEDED_EVENT: &str = "decision_superseded";

/// Optional reason written alongside a supersession, linked by the request id.
pub(super) const DECISION_SUPERSESSION_REASON_EVENT: &str = "decision_supersession_reason";

/// History event that records an applied answer to a [`DecisionRequest`].
pub const DECISION_ANSWERED_EVENT: &str = "decision_answered";

/// History event that records what a plugin request's apply tool did once
/// its answer was recorded. The note is a [`DecisionApplied`] record.
pub const DECISION_APPLIED_EVENT: &str = "decision_applied";

/// Grace past the apply tool's timeout before a still-pending apply reads
/// `unknown`, in seconds.
pub const DECISION_APPLY_UNKNOWN_GRACE_SECS: i64 = 60;

/// History event that re-opens a precedent answer. A later human answer
/// clears it. Restoring status without this event does not reopen a request.
pub const DECISION_REOPENED_EVENT: &str = "decision_reopened";

/// Writer label of an answer applied from an operator-approved corpus rule.
/// It is not a human answer and the human apply path refuses it.
pub const PRECEDENT_ACTOR: &str = "precedent";

/// Writer label of an answer the decision model applied. It is an automation
/// actor ([`crate::identity::is_automation_actor`]), so no guard that needs a
/// human resolution accepts it, and the human apply path refuses it.
/// [ORB-22808] Decision assistance was removed: nothing writes model answers
/// any more, and the model-answer records stay so earlier history still reads.
pub const MODEL_ANSWER_ACTOR: &str = "model";

/// History event a human writes when confirming a model answer through its
/// [`DecisionGate::ModelAnswerReview`] request. The note is a
/// [`ModelAnswerConfirmation`]; only a confirmed model answer is precedent.
pub const DECISION_MODEL_CONFIRMED_EVENT: &str = "decision_model_confirmed";

/// Status-note marker on the bookkeeping status moves a precedent answer
/// and its reversal write. Those moves must not permanently supersede the
/// request: the reversal puts the task back and the request reads open again.
pub const PRECEDENT_BOOKKEEPING_NOTE: &str = "precedent-bookkeeping";

/// History event that records a decision token consumed by a refused
/// submission that had already authenticated (design
/// `docs/design/human-decision-channel/2_design.md` §2.3). The note names
/// the request and the token's SHA-256 fingerprint, never the token.
pub const DECISION_TOKEN_CONSUMED_EVENT: &str = "decision_token_consumed";

/// Default lifetime of a decision request, in hours.
pub const DEFAULT_DECISION_REQUEST_TTL_HOURS: i64 = 72;

/// How close to expiry an open request must be for the decision digest
/// to return it as nearing expiry, in hours.
pub const DECISION_DIGEST_EXPIRY_WINDOW_HOURS: i64 = 24;

#[derive(Serialize, Deserialize)]
pub(super) struct DecisionSupersessionReason {
    pub(super) request_id: String,
    pub(super) reason: String,
}

/// Lifecycle state of a [`DecisionRequest`]. `Superseded` and `Expired`
/// are derived on read; only `Open` is written when a request is raised.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionRequestState {
    /// Raised, unanswered, binding still current.
    Open,
    /// An allowed answer was applied; terminal.
    Answered,
    /// The binding stopped matching before an answer arrived; terminal.
    Superseded,
    /// The expiry passed while open; terminal.
    Expired,
}

impl DecisionRequestState {
    /// The state a stable name ([`Self::as_str`]) denotes.
    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Open, Self::Answered, Self::Superseded, Self::Expired]
            .into_iter()
            .find(|state| state.as_str() == name)
    }

    /// Stable state name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Answered => "answered",
            Self::Superseded => "superseded",
            Self::Expired => "expired",
        }
    }
}

/// One human answer a precedent rule cites.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrecedentSource {
    /// Task whose human answer the rule cites.
    pub task: String,
    /// Calendar date of that answer (`YYYY-MM-DD`).
    pub date: String,
    /// Option id that answer chose.
    pub option: String,
}

/// Audit fields that separate a precedent answer from a human one.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrecedentCitation {
    /// Corpus rule that supplied the option.
    pub rule_id: String,
    /// Human answers the rule was curated from.
    pub citations: Vec<PrecedentSource>,
    /// The operator set `auto` on the rule.
    pub operator_approved: bool,
    /// Task status to restore when the operator reverses the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_status: Option<TaskStatus>,
}

/// One precedent a model answer cites, as the precedent provider supplied it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelCitedPrecedent {
    /// Provider that supplied the precedent.
    pub provider: String,
    /// Provider-stable precedent id.
    pub precedent_id: String,
    /// When the cited human decision was made.
    pub decided_at: chrono::DateTime<chrono::Utc>,
    /// Citation source name.
    pub source: String,
    /// Stable reference inside the source.
    #[serde(rename = "ref")]
    pub reference: String,
    /// Content digest of the cited record.
    pub digest: String,
}

/// The category enablement a model answer ran under.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelAnswerEnablement {
    /// Operator who enabled the category.
    pub operator: String,
    /// The readout the enablement cites (`<task>/<artifact>`).
    pub readout: String,
}

/// Audit fields that separate a model answer from a human one. Recorded
/// only when `answered_by` is [`MODEL_ANSWER_ACTOR`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelAnswerCitation {
    /// Assessment that produced the answer.
    pub assessment_id: String,
    /// Logical id of that assessment.
    pub logical_id: String,
    /// Category the request belongs to.
    pub category: String,
    /// Assistance policy version.
    pub policy_version: String,
    /// Assistance policy digest.
    pub policy_digest: String,
    /// Question-set version.
    pub question_set: String,
    /// Assistance contract version.
    pub contract_version: String,
    /// Adapter that served the assessment.
    pub adapter: String,
    /// Model identity requested.
    pub requested_model: String,
    /// Model identity the service returned.
    pub returned_model: String,
    /// Model revision epoch.
    pub model_revision: String,
    /// Probability of the chosen answer.
    pub probability: f64,
    /// The operating threshold the probability met.
    pub threshold: f64,
    /// Probability that the supplied precedents conflict.
    pub conflict_probability: f64,
    /// Precedents the answer cites.
    pub cited_precedents: Vec<ModelCitedPrecedent>,
    /// The enablement the answer ran under.
    pub enablement: ModelAnswerEnablement,
    /// Task status to restore when the answer is vetoed or reversed. The
    /// apply step records it; any value the caller supplies is replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_status: Option<TaskStatus>,
}

// Probabilities are checked to lie in [0, 1] before an answer is applied, so
// no stored citation holds a NaN and equality is total.
impl Eq for ModelAnswerCitation {}

/// Note body of a [`DECISION_MODEL_CONFIRMED_EVENT`]: the human who
/// confirmed the model answer `answered_at` on `request_id`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModelAnswerConfirmation {
    /// The model-answered request.
    pub request_id: String,
    /// `answered_at` of the confirmed model resolution.
    pub answered_at: chrono::DateTime<chrono::Utc>,
    /// The confirming human; the event's writer.
    pub confirmed_by: String,
}

/// Retired: how a historical consensus settlement on a [`DecisionResolution`]
/// was produced. Nothing writes it; kept read-only so stored history decodes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConsensusResolutionSource {
    /// Settled by a single resident seat (leader verdict or no-approval decision).
    Seat {
        /// Resident seat that settled the request.
        seat: String,
    },
    /// Settled by a quorum panel reaching its vote threshold.
    QuorumPanel,
    /// Derived settlement when an election closed short of a quorum and kept the incumbent.
    ElectionIncumbentKept,
}

/// What an applied answer recorded on a [`DecisionRequest`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionResolution {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Box<crate::identity::RecordActor>>,
    /// Request the answer applies to. Redundant inside the request's own
    /// `resolution`, but a `decision_answered` entry carries only this
    /// record, so it names its request here: appended history entries do
    /// not retain their `operation_id` through the task store.
    #[serde(default)]
    pub request_id: String,
    /// Chosen answer id.
    pub answer_id: String,
    /// Human who answered.
    pub answered_by: String,
    /// Channel provenance, when the answer arrived through a channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
    /// Typed origin of a consensus settlement; absent on non-consensus and
    /// pre-change resolutions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consensus_source: Option<ConsensusResolutionSource>,
    /// Free-text note kept with the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// When the answer was applied.
    pub answered_at: chrono::DateTime<chrono::Utc>,
    /// Set only when `answered_by` is [`PRECEDENT_ACTOR`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precedent: Option<PrecedentCitation>,
    /// Set only when `answered_by` is [`MODEL_ANSWER_ACTOR`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelAnswerCitation>,
    /// The human confirmation of a model answer, derived on read from a
    /// later [`DECISION_MODEL_CONFIRMED_EVENT`]; never written with the
    /// answer itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<ModelAnswerConfirmation>,
    /// The apply step a [`DecisionGate::PluginRequest`] answer started,
    /// written `pending` with the answer. Its outcome fields are derived on
    /// read from a later [`DECISION_APPLIED_EVENT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply: Option<DecisionApplyRecord>,
    /// The calls a [`DecisionGate::ActRequest`] approval started: one row
    /// per act of the chosen option, written `pending` with the answer.
    /// Their outcomes are derived on read from a later
    /// [`DECISION_APPLIED_EVENT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act_apply: Option<super::act::DecisionActApply>,
    /// Set only when `answered_by` is [`super::act::ACT_ALLOW_ACTOR`]:
    /// the `[[acts.allow]]` entry and the words it matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed: Option<super::act::ActAllowCitation>,
}

impl DecisionResolution {
    /// Whether an automation writer (the `precedent` rule actor, the
    /// `model` actor or any other automation label) applied this answer.
    pub fn is_automation_answer(&self) -> bool {
        let actor = self.answered_by.trim();
        actor == PRECEDENT_ACTOR || crate::identity::is_automation_actor(actor)
    }

    /// Typed consensus settlement source, preferring [`Self::consensus_source`]
    /// and falling back to legacy [`Self::provenance`] text only on pre-change
    /// records where `consensus_source` is absent.
    pub fn consensus_resolution_source(&self) -> Option<ConsensusResolutionSource> {
        if let Some(source) = &self.consensus_source {
            return Some(source.clone());
        }
        let provenance = self.provenance.as_deref()?;
        if provenance == "quorum panel" {
            Some(ConsensusResolutionSource::QuorumPanel)
        } else if provenance == ELECTION_KEPT_PROVENANCE {
            Some(ConsensusResolutionSource::ElectionIncumbentKept)
        } else {
            provenance
                .strip_prefix("seat ")
                .filter(|seat| !seat.trim().is_empty())
                .map(|seat| ConsensusResolutionSource::Seat {
                    seat: seat.to_string(),
                })
        }
    }
}

/// Effective state of a plugin request's apply step, derived on read. It
/// never feeds [`DecisionRequestState`], which keeps its four values.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionApplyState {
    /// The answer is recorded and no outcome yet.
    Pending,
    /// The apply tool returned success.
    Applied,
    /// The apply tool failed or refused; `code` is the plugin's own.
    Failed,
    /// The call timed out, is still pending past the tool's timeout plus a
    /// grace, or its writer process is gone. Never retried.
    Unknown,
}

impl DecisionApplyState {
    /// Stable state name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Applied => "applied",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }
}

impl From<DecisionApplyOutcome> for DecisionApplyState {
    fn from(outcome: DecisionApplyOutcome) -> Self {
        match outcome {
            DecisionApplyOutcome::Applied => Self::Applied,
            DecisionApplyOutcome::Failed => Self::Failed,
            DecisionApplyOutcome::Unknown => Self::Unknown,
        }
    }
}

/// Outcome a [`DECISION_APPLIED_EVENT`] records.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionApplyOutcome {
    /// The apply tool returned success.
    Applied,
    /// The apply tool returned an error.
    Failed,
    /// The call timed out, so it cannot say whether its effect happened.
    Unknown,
}

/// The `apply` block of a plugin request's `decision_answered` entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionApplyRecord {
    /// The apply tool that runs once.
    pub tool: String,
    /// SHA-256 of the pinned input, before the reserved `decision` key.
    pub input_sha256: String,
    /// The plugin's revision the answer commits to.
    pub revision: String,
    /// `pending` as written; the effective state on read.
    pub state: DecisionApplyState,
    /// The backend timeout the call ran under, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Process that wrote the pending entry and runs the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer_pid: Option<u32>,
    /// The plugin's error code, verbatim, from the outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// One-line outcome summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// When the outcome was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// The human answer a plugin request's apply call runs under. The apply
/// call's audit row and every callback it makes carry it beside the plugin's
/// own provenance; it is never the writer label of those writes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionApplyProvenance {
    /// The answered plugin request.
    pub request_id: String,
    /// The human who answered it.
    pub answered_by: String,
    /// The surface the answer arrived through.
    pub via: String,
}

/// Note body of a [`DECISION_APPLIED_EVENT`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionApplied {
    /// The answered plugin request.
    pub request_id: String,
    /// What the apply tool returned.
    pub outcome: DecisionApplyOutcome,
    /// The plugin's error code, verbatim, when it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// One-line outcome summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// When the call returned.
    pub finished_at: chrono::DateTime<chrono::Utc>,
    /// One row per act of an approved act request, in the order they ran.
    /// Empty on a plugin request's outcome.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acts: Vec<super::act::DecisionActRow>,
}

impl DecisionApplied {
    /// The outcome of an act request's approval with `rows`: `failed` with
    /// the first failed act's code when one failed, `applied` when every act
    /// applied, otherwise `unknown` (a script act's run has not recorded its
    /// outcome yet, or an act cannot say whether it ran).
    pub fn of_act_rows(
        request_id: String,
        finished_at: chrono::DateTime<chrono::Utc>,
        acts: Vec<super::act::DecisionActRow>,
    ) -> Self {
        let mut applied = Self {
            request_id,
            outcome: DecisionApplyOutcome::Unknown,
            code: None,
            summary: None,
            finished_at,
            acts,
        };
        applied.derive_act_outcome();
        applied
    }

    /// Fold a later outcome of the same request into this one: each act row
    /// still `pending` here takes the later row written for the same act,
    /// and the outcome is derived again from the rows. A settled row never
    /// changes, so an act runs, and is recorded, once. A plugin request's
    /// outcome has no act rows and is never changed.
    pub fn settle_pending_acts(&mut self, later: DecisionApplied) {
        let mut settled = false;
        for (row, recorded) in self.acts.iter_mut().zip(later.acts) {
            if row.state == super::act::DecisionActState::Pending
                && row.digest == recorded.digest
                && recorded.state != super::act::DecisionActState::Pending
            {
                *row = recorded;
                settled = true;
            }
        }
        if settled {
            self.finished_at = self.finished_at.max(later.finished_at);
            self.derive_act_outcome();
        }
    }

    fn derive_act_outcome(&mut self) {
        use super::act::DecisionActState;
        let total = self.acts.len();
        let applied = self
            .acts
            .iter()
            .filter(|row| row.state == DecisionActState::Applied)
            .count();
        let failed = self
            .acts
            .iter()
            .position(|row| row.state == DecisionActState::Failed);
        let running = self
            .acts
            .iter()
            .position(|row| row.state == DecisionActState::Pending && row.run_id.is_some());
        let mut summary = format!("{applied} of {total} acts applied");
        if let Some(index) = failed {
            let row = &self.acts[index];
            self.outcome = DecisionApplyOutcome::Failed;
            self.code = row.code.clone();
            summary.push_str(&format!(
                "; act {} (`{}`) failed and the acts after it were not run",
                index + 1,
                row.tool
            ));
        } else if applied == total {
            self.outcome = DecisionApplyOutcome::Applied;
            self.code = None;
        } else {
            self.outcome = DecisionApplyOutcome::Unknown;
            self.code = None;
            if let Some(index) = running {
                let row = &self.acts[index];
                summary.push_str(&format!(
                    "; act {} (`{}`) runs as run {}",
                    index + 1,
                    row.tool,
                    row.run_id.as_deref().unwrap_or_default()
                ));
            }
        }
        self.summary = Some(summary);
    }
}

/// Immutable apply metadata recorded when a plugin raises a decision.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginApply {
    /// Owning plugin namespace.
    pub plugin: String,
    /// Stable object identifier within the plugin.
    pub subject: String,
    /// Canonical name of the plugin's apply tool.
    pub tool: String,
    /// Installed manifest digest at raise.
    pub manifest_digest: String,
    /// Pinned input for the apply tool.
    pub input: serde_json::Value,
    /// Opaque revision supplied by the plugin.
    pub revision: String,
    /// Writer label of the caller that spawned the plugin backend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<String>,
}

/// A request for a human decision on held work, stored as a
/// `decision_requested` task-history entry whose note carries this record
/// as JSON (the design names the entry's `operation_id` as the request
/// id; the task store does not retain that field on appended entries, so
/// the note record is authoritative). No new store: supersession and
/// expiry are derived on read, so they need no write.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Box<crate::identity::RecordActor>>,
    /// Opaque request id (`dr-<random>`); the token binds to it.
    pub id: String,
    /// The held task.
    pub task_id: String,
    /// The gate the request waits on.
    pub gate: DecisionGate,
    /// Allowed answers, in the order surfaces present them.
    pub answers: Vec<DecisionAnswer>,
    /// Most severe answer risk, or unknown for a legacy request.
    #[serde(default)]
    pub risk_tier: DecisionRiskTier,
    /// Category fixed when raised; absent on legacy requests.
    #[serde(default)]
    pub category: Option<String>,
    /// One or two plain-language sentences naming the decision needed,
    /// readable without opening the code. Absent on older requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Id of the answer the raiser recommends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<String>,
    /// The act that unblocks the task, when no option can, in words a person
    /// without a shell can follow: the request then carries one "Done —
    /// requeue" answer, or only a `dismiss` answer when a requeue cannot
    /// apply (a run held on a forge observation, which the action resumes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_action: Option<String>,
    /// The exact finding and route behind `summary` and `human_action`, with
    /// run ids, internal checks and commands, for an operator at a shell.
    /// Surfaces keep it behind the request's details.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_detail: Option<String>,
    /// The authority needed for the act named by final recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act: Option<crate::workflow::FinalRecoveryAct>,
    /// Recent conditions and reasons carried by an exhausted recovery wait.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wait_history: Vec<String>,
    /// Structured topic (or corpus rule id) an agent-raised request carries,
    /// so a later reader matches it by exact value, never by wording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Writer label of the agent that raised an agent-raised request; the
    /// per-filer cap counts open requests by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filer: Option<String>,
    /// MCP session id of the caller that raised the request, when raised over
    /// an MCP session; the per-session cap counts open requests by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filer_session: Option<String>,
    /// Stale-guard binding the request was raised against.
    pub binding: DecisionBinding,
    /// Mechanism that raised it (`block_triage`, `task_pilot`, `digest`,
    /// `agent_request`).
    pub raised_by: String,
    /// When it was raised.
    pub raised_at: chrono::DateTime<chrono::Utc>,
    /// `raised_at + request_ttl_hours`; the token expires with it.
    pub expires_at: chrono::DateTime<chrono::Utc>,
    /// Stored state; effective state is derived by
    /// [`decision_requests_from_history`](super::history::decision_requests_from_history).
    pub state: DecisionRequestState,
    /// Why Orbit superseded the request, when recorded in history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_reason: Option<String>,
    /// Recorded when the request is answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<DecisionResolution>,
    /// The exact addition a [`DecisionGate::ResidentAuthority`] request asks
    /// for, with the relayed quote verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resident_grant: Option<ResidentGrantRequest>,
    /// The script, digest, capability set and diff a
    /// [`DecisionGate::ScriptGrant`] request asks consent for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_grant: Option<ScriptGrantRequest>,
    /// Apply tool and pinned input for a plugin request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_apply: Option<Box<PluginApply>>,
    /// The held resident call, justification, undo text, bindings and route
    /// for a [`DecisionGate::ConsensusCall`] request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consensus_call: Option<Box<ConsensusCallRequest>>,
    /// Tags and peer routing for a resident decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consensus_decision: Option<Box<ConsensusDecision>>,
    /// Seats directly addressed by this request, independent of its gate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addressed_seats: Vec<String>,
    /// The council seated on a [`DecisionGate::ActRequest`], with its
    /// ballots and state. Derived: folded from history, never stored on
    /// the raise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act_council: Option<Box<ActCouncil>>,
    /// Undo marks and the recommendation's source. Worked out at each read;
    /// a stored request neither writes nor supplies them.
    #[serde(skip)]
    pub marks: super::mark::DecisionMarks,
}

impl DecisionRequest {
    /// A new open request with a generated id, expiring after the
    /// default TTL ([`DEFAULT_DECISION_REQUEST_TTL_HOURS`]).
    pub fn new(
        task_id: String,
        gate: DecisionGate,
        mut answers: Vec<DecisionAnswer>,
        binding: DecisionBinding,
        raised_by: String,
        raised_at: chrono::DateTime<chrono::Utc>,
    ) -> Self {
        let id = Self::new_id(&task_id, &binding, raised_at);
        for answer in &mut answers {
            answer.risk_tier = match gate {
                DecisionGate::ReviewApproval => DecisionRiskTier::Irreversible,
                DecisionGate::ProposedApproval | DecisionGate::PilotAdmission => {
                    DecisionRiskTier::Authority
                }
                DecisionGate::BlockTriage => match answer
                    .option
                    .as_ref()
                    .and_then(|option| option.action.as_ref())
                {
                    Some(DecisionAction::Reject | DecisionAction::Land) => {
                        DecisionRiskTier::Irreversible
                    }
                    Some(_) => DecisionRiskTier::Reversible,
                    None if answer.id == "dismiss" => DecisionRiskTier::Routine,
                    None if answer
                        .option
                        .as_ref()
                        .is_some_and(|option| option.rewrite.is_some()) =>
                    {
                        DecisionRiskTier::Reversible
                    }
                    None => DecisionRiskTier::Unknown,
                },
                DecisionGate::AgentRequest | DecisionGate::ConsensusDecision => answer.risk_tier,
                // A call made on approval is the operator's authority,
                // whatever the raiser declared.
                DecisionGate::ActRequest if !answer.acts.is_empty() => DecisionRiskTier::Authority,
                DecisionGate::ActRequest => answer.risk_tier,
                DecisionGate::ModelAnswerReview => match answer.id.as_str() {
                    MODEL_ANSWER_CONFIRM => DecisionRiskTier::Routine,
                    MODEL_ANSWER_VETO => DecisionRiskTier::Reversible,
                    _ => DecisionRiskTier::Unknown,
                },
                // Either answer is the human's call on authority.
                DecisionGate::ResidentAuthority
                | DecisionGate::ScriptGrant
                | DecisionGate::PluginRequest
                | DecisionGate::ConsensusCall => DecisionRiskTier::Authority,
            };
        }
        let risk_tier = if matches!(gate, DecisionGate::PluginRequest | DecisionGate::ActRequest) {
            DecisionRiskTier::Authority
        } else {
            answers
                .iter()
                .map(|answer| answer.risk_tier)
                .max()
                .unwrap_or_default()
        };
        Self {
            actor: None,
            id,
            task_id,
            gate,
            answers,
            risk_tier,
            category: None,
            summary: None,
            recommended: None,
            human_action: None,
            operator_detail: None,
            act: None,
            wait_history: Vec::new(),
            topic: None,
            filer: None,
            filer_session: None,
            binding,
            raised_by,
            raised_at,
            expires_at: raised_at + chrono::Duration::hours(DEFAULT_DECISION_REQUEST_TTL_HOURS),
            state: DecisionRequestState::Open,
            superseded_reason: None,
            resolution: None,
            resident_grant: None,
            script_grant: None,
            plugin_apply: None,
            consensus_call: None,
            consensus_decision: None,
            addressed_seats: Vec::new(),
            act_council: None,
            marks: Default::default(),
        }
    }

    /// Attach the pinned metadata for a plugin request.
    pub fn with_plugin_apply(mut self, apply: PluginApply) -> Self {
        self.plugin_apply = Some(Box::new(apply));
        self
    }

    /// Attach the script, digest, capabilities and diff a script grant
    /// request asks consent for.
    pub fn with_script_grant(mut self, grant: ScriptGrantRequest) -> Self {
        self.script_grant = Some(grant);
        self
    }

    /// Attach the exact addition a resident grant request asks for.
    pub fn with_resident_grant(mut self, grant: ResidentGrantRequest) -> Self {
        self.resident_grant = Some(grant);
        self
    }

    /// Fix the category at raise time for this workspace.
    pub fn with_category(mut self, workspace: &str) -> Self {
        let kind = if self.gate == DecisionGate::AgentRequest {
            let file = self
                .topic
                .as_deref()
                .map(|topic| topic.split('/').next().unwrap_or(topic))
                .unwrap_or("untopiced");
            format!("agent_request/{file}")
        } else {
            self.gate.as_str().to_string()
        };
        self.category = Some(format!("{workspace}/{kind}"));
        self
    }

    /// This request with the short summary and the recommended answer id.
    pub fn with_summary(mut self, summary: String, recommended: Option<String>) -> Self {
        self.summary = Some(summary);
        self.recommended = recommended;
        self
    }

    /// This request carrying the structured `topic` and the `filer` that raised it.
    pub fn with_topic_and_filer(mut self, topic: Option<String>, filer: String) -> Self {
        self.topic = topic;
        self.filer = Some(filer);
        self
    }

    /// Record the MCP session id of the caller that raised this request.
    pub fn with_filer_session(mut self, session: Option<String>) -> Self {
        self.filer_session = session;
        self
    }

    /// This request carrying the exact action only a human outside Orbit can take.
    pub fn with_human_action(mut self, human_action: String) -> Self {
        self.human_action = Some(human_action);
        self
    }

    /// This request carrying the technical text its plain words stand for.
    pub fn with_operator_detail(mut self, operator_detail: String) -> Self {
        self.operator_detail = Some(operator_detail);
        self
    }

    /// Build the history entries for the withdrawal and its reason.
    pub fn supersession_events(
        &self,
        at: chrono::DateTime<chrono::Utc>,
        by: &str,
        reason: String,
    ) -> [TaskHistoryEntry; 2] {
        let reason = serde_json::json!(DecisionSupersessionReason {
            request_id: self.id.clone(),
            reason,
        });
        [
            TaskHistoryEntry::new(at, by, DECISION_SUPERSEDED_EVENT)
                .with_note(Some(self.id.clone()))
                .with_operation_id(Some(self.id.clone())),
            TaskHistoryEntry::new(at, by, DECISION_SUPERSESSION_REASON_EVENT)
                .with_note(Some(reason.to_string())),
        ]
    }

    /// Whether this open request belongs in the operator's queue.
    pub fn awaits_operator(&self) -> bool {
        self.state == DecisionRequestState::Open
            && self.consensus_route().map_or_else(
                || self.addressed_seats.is_empty(),
                |route| route.to_operator,
            )
    }

    /// Peer routing shared by held calls and tagged decisions.
    pub fn consensus_route(&self) -> Option<&ConsensusCallRoute> {
        if let Some(call) = &self.consensus_call {
            return Some(&call.route);
        }
        self.consensus_decision
            .as_ref()
            .map(|decision| &decision.route)
    }

    /// Leader verdicts, including shadow verdicts.
    pub fn consensus_verdicts(&self) -> &[ConsensusVerdict] {
        if let Some(call) = &self.consensus_call {
            return &call.verdicts;
        }
        self.consensus_decision
            .as_ref()
            .map_or(&[], |decision| &decision.verdicts)
    }

    /// Disputes of this request's peer settlements, oldest first.
    pub fn consensus_disputes(&self) -> &[ConsensusDispute] {
        if let Some(call) = &self.consensus_call {
            return &call.disputes;
        }
        self.consensus_decision
            .as_ref()
            .map_or(&[], |decision| &decision.disputes)
    }

    /// When the leader's review window opened: the latest dispute that moved
    /// the request onto the leader list, else when it was raised.
    pub fn reader_window_start(&self) -> chrono::DateTime<chrono::Utc> {
        reader_window_start(self.raised_at, self.consensus_disputes())
    }

    /// The election this request holds, if it is one.
    pub fn consensus_election(&self) -> Option<&ConsensusElection> {
        self.consensus_decision.as_ref()?.election.as_ref()
    }

    /// The answer `answer_id` names, if this request allows it.
    pub fn answer(&self, answer_id: &str) -> Option<&DecisionAnswer> {
        self.answers.iter().find(|answer| answer.id == answer_id)
    }

    /// Deterministic request id for one raise, from the task, binding and
    /// raise time, so a retried raise of the same hold reuses its id.
    pub fn new_id(
        task_id: &str,
        binding: &DecisionBinding,
        raised_at: chrono::DateTime<chrono::Utc>,
    ) -> String {
        let seed = format!(
            "{task_id}|{}|{}",
            binding.key(),
            raised_at.timestamp_nanos_opt().unwrap_or_default()
        );
        format!(
            "dr-{}",
            crate::identity::sha256_hex(seed.as_bytes())
                .chars()
                .take(16)
                .collect::<String>()
        )
    }

    /// The history entry that raises this request, written by `by`.
    pub fn history_entry(&self, by: &str) -> TaskHistoryEntry {
        TaskHistoryEntry::new(self.raised_at, by, DECISION_REQUESTED_EVENT)
            .with_note(serde_json::to_string(self).ok())
            .with_operation_id(Some(self.id.clone()))
    }

    /// Read the request one history entry carries, or `None` when the
    /// entry is not a readable raise of one. The request id lives in the
    /// note record: appended history entries do not retain their
    /// `operation_id` through the task store, so a present one is only
    /// checked, never required.
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        if entry.event != DECISION_REQUESTED_EVENT {
            return None;
        }
        let note = entry.note.as_deref()?;
        let mut request: Self = serde_json::from_str(note).ok()?;
        request.actor.clone_from(&entry.actor);
        if let Some(operation_id) = entry.operation_id.as_deref()
            && operation_id != request.id
        {
            return None;
        }
        Some(request)
    }

    /// The apply step of an answered plugin request, as last derived.
    pub fn apply(&self) -> Option<&DecisionApplyRecord> {
        self.resolution.as_ref()?.apply.as_ref()
    }

    /// Whether an answered act request still has a row awaiting its outcome.
    /// Such a row reads `unknown` once its writer or script run is gone, with
    /// no bundle write, so a stored read of it cannot stand in for a fresh one.
    pub fn has_pending_act(&self) -> bool {
        self.resolution
            .as_ref()
            .and_then(|resolution| resolution.act_apply.as_ref())
            .is_some_and(super::act::DecisionActApply::is_pending)
    }

    /// Whether a pre-approved line settled this act request with no press
    /// and its run failed or ended with no outcome: the operator learns of
    /// it only from attention.
    pub fn allowed_run_failed(&self) -> bool {
        self.resolution.as_ref().is_some_and(|resolution| {
            resolution.answered_by == super::act::ACT_ALLOW_ACTOR
                && resolution.act_apply.as_ref().is_some_and(|apply| {
                    apply.rows.iter().any(|row| {
                        matches!(
                            row.state,
                            super::act::DecisionActState::Failed
                                | super::act::DecisionActState::Unknown
                        )
                    })
                })
        })
    }

    /// Whether `answer_id` is one of this request's allowed answers.
    pub fn allows(&self, answer_id: &str) -> bool {
        self.answers.iter().any(|answer| answer.id == answer_id)
    }
}

/// The start of a leader review window: the latest dispute that moved a
/// request onto the leader list, else `raised_at`.
pub(super) fn reader_window_start(
    raised_at: chrono::DateTime<chrono::Utc>,
    disputes: &[ConsensusDispute],
) -> chrono::DateTime<chrono::Utc> {
    disputes
        .iter()
        .filter(|dispute| {
            dispute
                .route
                .as_ref()
                .is_some_and(|route| route.list == ConsensusList::LeaderApproval)
        })
        .map(|dispute| dispute.at)
        .max()
        .map_or(raised_at, |at| at.max(raised_at))
}
