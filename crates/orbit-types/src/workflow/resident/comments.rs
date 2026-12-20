//! Versioned resident memory and manager direction, carried as task comments.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use super::ResidentRight;
use crate::task::is_valid_orb_task_id;
use crate::workflow::ResidentCommentError;

/// Maximum encoded size of any resident comment.
pub const RESIDENT_COMMENT_MAX_BYTES: usize = 64 * 1024;

/// Maximum cycle-delta notes on newly written checkpoints.
pub const RESIDENT_CHECKPOINT_NOTES_MAX_CHARS: usize = 600;

/// Action kind recording a cycle's deferral of an eligible partial-criteria
/// hold (`unmet_criteria_held`) that its `accept_shortfall` right could settle.
pub const SHORTFALL_DEFERRAL_ACTION_KIND: &str = "shortfall-deferral";

/// The outcome core writes for a heartbeat skip; agents may not submit it.
const HEARTBEAT_SKIP_OUTCOME: &str = "unchanged";

const ESCALATION_CLASSES: &[&str] = &[
    "product_scope",
    "architecture",
    "security",
    "material_cost",
    "irreversible",
    "authority",
    "cross_mandate_conflict",
    "human_reserved",
];

type RecordResult = Result<(), ResidentCommentError>;

/// The three reserved task-comment shapes. Unknown fields are refused even
/// inside nested objects, so a direction cannot smuggle an authority edit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind")]
pub enum ResidentComment {
    #[serde(rename = "resident.checkpoint")]
    Checkpoint(Box<ResidentCheckpoint>),
    #[serde(rename = "resident.request")]
    Request(ResidentRequest),
    #[serde(rename = "resident.answer")]
    Answer(ResidentAnswer),
}

impl ResidentComment {
    /// Parse stored memory, retaining the historical checkpoint notes bound.
    pub fn parse(message: &str) -> Result<Self, ResidentCommentError> {
        let record = Self::decode_resident_comment(message)?;
        record.validate()?;
        Ok(record)
    }

    /// Parse new input, enforcing delta-only checkpoint notes before admission.
    pub fn parse_for_write(message: &str) -> Result<Self, ResidentCommentError> {
        let record = Self::decode_resident_comment(message)?;
        if let Self::Checkpoint(checkpoint) = &record {
            if checkpoint.notes.chars().count() > RESIDENT_CHECKPOINT_NOTES_MAX_CHARS {
                return Err(invalid_field(
                    "notes",
                    format!(
                        "`notes` exceeds {RESIDENT_CHECKPOINT_NOTES_MAX_CHARS} characters; notes are the cycle's delta: what changed this cycle and what is next"
                    ),
                ));
            }
            // Core alone writes the heartbeat skip, through `parse`; an agent
            // observation carrying it would be hidden from later briefs.
            // Stored checkpoints keep the consensus decisions they recorded;
            // resident consensus is gone, so a new one records none.
            if !checkpoint.consensus_decisions.is_empty() {
                return Err(invalid_field(
                    "consensus_decisions",
                    "resident consensus has been removed, so a checkpoint records no consensus \
                     decisions",
                ));
            }
            if checkpoint.outcome == HEARTBEAT_SKIP_OUTCOME {
                return Err(invalid_field(
                    "outcome",
                    format!(
                        "`outcome` `{HEARTBEAT_SKIP_OUTCOME}` is reserved for the system heartbeat skip; use `idle` when the cycle found nothing to do"
                    ),
                ));
            }
        }
        record.validate()?;
        Ok(record)
    }

    fn decode_resident_comment(message: &str) -> Result<Self, ResidentCommentError> {
        if message.len() > RESIDENT_COMMENT_MAX_BYTES {
            return Err(invalid_field("record", "record exceeds 64 KiB"));
        }
        serde_json::from_str(message).map_err(|e| invalid(e.to_string()))
    }

    /// Recognize the reserved kinds without interpreting ordinary task prose.
    pub fn is_resident_comment(message: &str) -> bool {
        serde_json::from_str::<serde_json::Value>(message)
            .ok()
            .is_some_and(|value| {
                matches!(
                    value.get("kind").and_then(|kind| kind.as_str()),
                    Some("resident.checkpoint" | "resident.request" | "resident.answer")
                )
            })
    }

    pub fn mandate(&self) -> &str {
        match self {
            Self::Checkpoint(record) => &record.mandate,
            Self::Request(record) => &record.mandate,
            Self::Answer(record) => &record.mandate,
        }
    }

    pub fn cycle(&self) -> Option<&str> {
        match self {
            Self::Checkpoint(record) => Some(&record.cycle),
            Self::Request(record) => Some(&record.cycle),
            Self::Answer(_) => None,
        }
    }

    pub fn validate(&self) -> RecordResult {
        let schema = match self {
            Self::Checkpoint(record) => record.schema,
            Self::Request(record) => record.schema,
            Self::Answer(record) => record.schema,
        };
        if schema != 1 {
            return Err(invalid_field("schema", "`schema` must be 1"));
        }
        task_id(self.mandate(), "mandate")?;
        if let Some(cycle) = self.cycle() {
            nonempty(cycle, "cycle")?;
        }
        match self {
            Self::Checkpoint(record) => record.validate_checkpoint(),
            Self::Request(record) => {
                nonempty(&record.id, "id")?;
                nonempty(&record.decision_request, "decision_request")?;
                task_id(&record.task, "task")?;
                member(&record.class, ESCALATION_CLASSES, "class")?;
                nonempty(&record.question, "question")?;
                nonempty(&record.recommended, "recommended")?;
                for block in &record.blocks {
                    task_id(block, "blocks")?;
                }
                Ok(())
            }
            Self::Answer(record) => {
                nonempty(&record.quote, "quote")?;
                if record.quote.chars().count() > 4000 {
                    return Err(invalid_field("quote", "`quote` exceeds 4000 characters"));
                }
                nonempty(&record.source.human, "source.human")?;
                nonempty(&record.source.via, "source.via")?;
                if let Some(relay) = &record.relayed_by {
                    nonempty(&relay.crew, "relayed_by.crew")?;
                    nonempty(&relay.model, "relayed_by.model")?;
                }
                for (value, field) in [
                    (&record.request_id, "request_id"),
                    (&record.reverses, "reverses"),
                ] {
                    if let Some(value) = value {
                        nonempty(value, field)?;
                    }
                }
                Ok(())
            }
        }
    }
}

/// The bounded memory a cycle leaves for its successor.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResidentCheckpoint {
    pub schema: u8,
    pub mandate: String,
    pub cycle: String,
    pub run_id: String,
    pub crew: String,
    pub recovery_of: Option<String>,
    pub wake: ResidentCheckpointWake,
    pub authority: ResidentCheckpointAuthority,
    pub actions: Vec<ResidentCheckpointAction>,
    pub decisions: Vec<ResidentCheckpointDecision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub consensus_decisions: Vec<ResidentCheckpointConsensusDecision>,
    pub requests: Vec<ResidentCheckpointRequest>,
    /// Retired cost events: accepted so earlier checkpoints and cycles that
    /// still send `costs` parse, never read or written back.
    #[serde(default, skip_serializing)]
    pub costs: Vec<serde_json::Value>,
    pub notes: String,
    pub next_wake: ResidentNextWake,
    pub continuity: String,
    /// Why a `prefer` mandate's cycle rebuilt: `no_saved_conversation`,
    /// `crew_changed`, `provider_cannot_resume` or `resume_failed`. Core sets
    /// it when it admits the checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuity_reason: Option<String>,
    pub outcome: String,
    pub probe: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_ref: Option<String>,
}

impl ResidentCheckpoint {
    fn validate_checkpoint(&self) -> RecordResult {
        nonempty(&self.run_id, "run_id")?;
        nonempty(&self.crew, "crew")?;
        if self.actions.len() > 50 || self.decisions.len() > 20 {
            let field = if self.actions.len() > 50 {
                "actions"
            } else {
                "decisions"
            };
            return Err(invalid_field(
                field,
                "record allows at most 50 actions and 20 decisions",
            ));
        }
        if self.notes.chars().count() > 2000 {
            return Err(invalid_field("notes", "`notes` exceeds 2000 characters"));
        }
        if self.wake.reasons.is_empty() {
            return Err(invalid_field(
                "wake.reasons",
                "`wake.reasons` must not be empty",
            ));
        }
        for reason in &self.wake.reasons {
            nonempty(reason, "wake.reasons")?;
        }
        let digest = self.wake.digest.strip_prefix("sha256:").unwrap_or_default();
        if !crate::identity::is_sha256_hex(digest) {
            return Err(invalid_field(
                "wake.digest",
                "`wake.digest` must be a sha256 digest",
            ));
        }
        nonempty(&self.next_wake.reason, "next_wake.reason")?;
        member(
            &self.continuity,
            &["resumed", "rebuilt", "off"],
            "continuity",
        )?;
        member(
            &self.outcome,
            &[
                "progress",
                "idle",
                "unchanged",
                "waiting",
                "incomplete",
                "handoff",
                "ended",
            ],
            "outcome",
        )?;
        if self.outcome == "incomplete" {
            nonempty(self.error.as_deref().unwrap_or_default(), "error")?;
        }
        if let Some(recovery_of) = &self.recovery_of {
            nonempty(recovery_of, "recovery_of")?;
            if recovery_of == &self.cycle {
                return Err(invalid_field(
                    "recovery_of",
                    "`recovery_of` must name a different cycle",
                ));
            }
        }
        let prefix = format!("resident:{}:{}:", self.mandate, self.cycle);
        let recovery_prefix = self
            .recovery_of
            .as_ref()
            .map(|cycle| format!("resident:{}:{cycle}:", self.mandate));
        let mut keys = BTreeSet::new();
        let mut deferred_tasks = BTreeSet::new();
        for action in &self.actions {
            let index = action
                .key
                .strip_prefix(&prefix)
                .or_else(|| {
                    recovery_prefix
                        .as_deref()
                        .and_then(|prefix| action.key.strip_prefix(prefix))
                })
                .and_then(|suffix| suffix.parse::<u64>().ok());
            if !index.is_some_and(|index| index > 0) || !keys.insert(&action.key) {
                return Err(invalid_field(
                    "actions",
                    "action keys must be unique resident:<mandate>:<cycle>:<positive integer> keys for this cycle or recovery_of",
                ));
            }
            nonempty(&action.kind, "actions.kind")?;
            nonempty(&action.subject, "actions.subject")?;
            member(
                &action.result,
                &["ok", "refused", "failed", "already_done"],
                "actions.result",
            )?;
            if action.kind == SHORTFALL_DEFERRAL_ACTION_KIND {
                task_id(&action.subject, "actions.subject")?;
                let reason = action.reference.as_deref().unwrap_or_default();
                nonempty(reason, "actions.ref")?;
                if reason.chars().count() > RESIDENT_CHECKPOINT_NOTES_MAX_CHARS {
                    return Err(invalid_field(
                        "actions.ref",
                        format!(
                            "`actions.ref` for `{SHORTFALL_DEFERRAL_ACTION_KIND}` exceeds {RESIDENT_CHECKPOINT_NOTES_MAX_CHARS} characters"
                        ),
                    ));
                }
                if !deferred_tasks.insert(&action.subject) {
                    return Err(invalid_field(
                        "actions.subject",
                        format!(
                            "`{SHORTFALL_DEFERRAL_ACTION_KIND}` must name task `{}` at most once",
                            action.subject
                        ),
                    ));
                }
            }
        }
        let mut ids = BTreeSet::new();
        for decision in &self.decisions {
            nonempty(&decision.id, "decisions.id")?;
            if !ids.insert(&decision.id) {
                return Err(invalid_field("decisions", "decision ids must be unique"));
            }
            nonempty(&decision.summary, "decisions.summary")?;
            if !["routine", "reversible"].contains(&decision.class.as_str()) {
                member(&decision.class, ESCALATION_CLASSES, "decisions.class")?;
            }
            member(
                &decision.p_wrong,
                &["low", "medium", "high"],
                "decisions.p_wrong",
            )?;
        }
        for request in &self.requests {
            nonempty(&request.id, "requests.id")?;
            nonempty(&request.decision_request, "requests.decision_request")?;
            task_id(&request.task, "requests.task")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResidentCheckpointWake {
    pub reasons: Vec<String>,
    pub digest: String,
}

/// Observed authority is a report, never a grant.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResidentCheckpointAuthority {
    pub rights: Vec<ResidentRight>,
    pub observe_only: bool,
    pub narrowed_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResidentCheckpointAction {
    pub key: String,
    pub kind: String,
    pub subject: String,
    pub result: String,
    #[serde(rename = "ref")]
    pub reference: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResidentCheckpointDecision {
    pub id: String,
    pub summary: String,
    pub class: String,
    pub reversible: bool,
    pub p_wrong: String,
    pub rework_units: u64,
    pub precedent: Option<String>,
}

/// A no-approval decision recorded by core from the cycle's decision requests.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResidentCheckpointConsensusDecision {
    pub id: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub answer: String,
    pub class: crate::task::DecisionRiskTier,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResidentCheckpointRequest {
    pub id: String,
    pub decision_request: String,
    pub task: String,
    pub blocking: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResidentNextWake {
    pub reason: String,
    pub not_before: DateTime<Utc>,
}

/// Index of an escalation; the decision request remains answer authority.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResidentRequest {
    pub schema: u8,
    pub mandate: String,
    pub cycle: String,
    pub id: String,
    pub decision_request: String,
    pub task: String,
    pub class: String,
    pub question: String,
    pub recommended: String,
    pub blocking: bool,
    pub blocks: Vec<String>,
}

/// A direction or answer, with the human's words preserved verbatim.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResidentAnswer {
    pub schema: u8,
    pub mandate: String,
    pub request_id: Option<String>,
    pub reverses: Option<String>,
    pub quote: String,
    pub source: ResidentAnswerSource,
    /// Null for a human writing directly; required for a relay.
    pub relayed_by: Option<ResidentAnswerRelay>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResidentAnswerSource {
    pub human: String,
    pub via: String,
    pub session: Option<String>,
    pub said_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResidentAnswerRelay {
    pub crew: String,
    pub model: String,
}

fn invalid(reason: impl Into<String>) -> ResidentCommentError {
    ResidentCommentError::Invalid {
        field: None,
        message: reason.into(),
    }
}

fn invalid_field(field: &str, reason: impl Into<String>) -> ResidentCommentError {
    ResidentCommentError::Invalid {
        field: Some(field.to_string()),
        message: reason.into(),
    }
}

fn nonempty(value: &str, field: &str) -> RecordResult {
    if value.trim().is_empty() {
        return Err(invalid_field(field, format!("`{field}` must not be empty")));
    }
    Ok(())
}

fn member(value: &str, allowed: &[&str], field: &str) -> RecordResult {
    if !allowed.contains(&value) {
        return Err(invalid_field(
            field,
            format!("unsupported `{field}`: {value}"),
        ));
    }
    Ok(())
}

fn task_id(value: &str, field: &str) -> RecordResult {
    if !is_valid_orb_task_id(value) {
        return Err(invalid_field(
            field,
            format!("`{field}` must be an assignment task id"),
        ));
    }
    Ok(())
}
