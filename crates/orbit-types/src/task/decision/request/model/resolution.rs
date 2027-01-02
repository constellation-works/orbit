//! Request state, answer citations and the recorded resolution.

use serde::{Deserialize, Serialize};

use super::apply::DecisionApplyRecord;
use super::constant::PRECEDENT_ACTOR;
#[cfg(doc)]
use super::{
    DECISION_APPLIED_EVENT, DECISION_MODEL_CONFIRMED_EVENT, DecisionRequest, MODEL_ANSWER_ACTOR,
};
use crate::task::TaskStatus;
#[cfg(doc)]
use crate::task::decision::request::DecisionGate;
use crate::task::decision::request::act;
use crate::workflow::ELECTION_KEPT_PROVENANCE;

#[derive(Serialize, Deserialize)]
pub(in crate::task::decision::request) struct DecisionSupersessionReason {
    pub(in crate::task::decision::request) request_id: String,
    pub(in crate::task::decision::request) reason: String,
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
    pub act_apply: Option<act::DecisionActApply>,
    /// Set only when `answered_by` is [`act::ACT_ALLOW_ACTOR`]:
    /// the `[[acts.allow]]` entry and the words it matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed: Option<act::ActAllowCitation>,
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
