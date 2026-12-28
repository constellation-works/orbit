//! The decision a `final_recovery` activity returns for a task whose run
//! failed after step recovery was exhausted.
//!
//! The agent only proposes; a deterministic applier owns every lifecycle
//! write. The contract is therefore strict: any output that is not exactly one
//! of these decisions, with every field present and non-empty, is treated as
//! [`FinalRecoveryDecision::Escalate`], never as a best-effort guess.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::FinalRecoveryError;
use crate::task::{DecisionOptionInput, decision_option_answers};

/// Name of the shipped activity that produces a [`FinalRecoveryDecision`].
pub const FINAL_RECOVERY_ACTIVITY: &str = "final_recovery";

/// The final-recovery activity's `crew_config_key`, and the key its frozen
/// crew draw is recorded under in pipeline state. Shipped job definitions and
/// run state persist it, so it keeps the spelling of the configuration key it
/// was named after; the pool itself is configured as
/// [`FINAL_RECOVERY_CREWS_CONFIG_KEY`].
pub const FINAL_RECOVERY_CREWS_KEY: &str = "workflow.final_recovery_crews";

/// Configuration key naming the weighted crew pool final recovery draws from.
pub const FINAL_RECOVERY_CREWS_CONFIG_KEY: &str = "workflow.purpose_crews.final_recovery";

/// Longest free-text field a decision may carry. Every decision is recorded
/// as a task comment, so an unbounded rationale is refused rather than stored.
pub const MAX_DECISION_TEXT_CHARS: usize = 8_000;

/// What a person is asked when final recovery gave no usable answer.
pub const LOOK_AT_THE_RUN: &str =
    "Look at the stopped run, then decide whether the task should be tried again.";

/// Longest `fault_evidence` kept; a longer one is cut at a character
/// boundary and marked.
pub const MAX_FAULT_EVIDENCE_CHARS: usize = 500;

/// The key a decision object carries [`FaultAttribution::judged_by`] under.
pub const FAULT_JUDGED_BY_FIELD: &str = "fault_judged_by";

/// Who can perform the act a final-recovery escalation asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinalRecoveryAct {
    /// An Orbit operation covered by a workspace seat's rights.
    Reversible,
    /// An act outside Orbit, reserved to the operator.
    Authority,
}

/// A condition that must clear before a final-recovery requeue is admitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum FinalRecoveryAfter {
    /// The named `blocked_by` dependency reaches done.
    Task(String),
    /// Required checks on the base branch pass.
    BaseGreen,
    /// The named provider's hold ends.
    Provider(String),
}

impl TryFrom<String> for FinalRecoveryAfter {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value == "base_green" {
            return Ok(Self::BaseGreen);
        }
        if let Some((kind, name)) = value.split_once(": ")
            && !name.is_empty()
            && name.len() <= 256
            && !name.chars().any(char::is_whitespace)
        {
            match kind {
                "task" => return Ok(Self::Task(name.to_owned())),
                "provider" => return Ok(Self::Provider(name.to_owned())),
                _ => {}
            }
        }
        Err("expected `base_green`, `task: <id>` or `provider: <name>`")
    }
}

impl std::fmt::Display for FinalRecoveryAfter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Task(id) => write!(f, "task: {id}"),
            Self::BaseGreen => f.write_str("base_green"),
            Self::Provider(name) => write!(f, "provider: {name}"),
        }
    }
}

impl From<FinalRecoveryAfter> for String {
    fn from(after: FinalRecoveryAfter) -> Self {
        after.to_string()
    }
}

/// One final-recovery decision, tagged by `decision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub enum FinalRecoveryDecision {
    /// The worktree is repaired; rerun the pipeline from `step_id`.
    Resume { step_id: String, rationale: String },
    /// The task's outcome is already on the base branch at `evidence_commit`.
    CompleteNoDiff {
        evidence_commit: String,
        rationale: String,
    },
    /// The task should not be done as written.
    Reject { reason: String, evidence: String },
    /// The task is obsolete or superseded.
    Archive { reason: String },
    /// A verified change makes a fresh attempt worthwhile.
    Requeue {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<FinalRecoveryAfter>,
    },
    /// An act unblocks the task. The applier
    /// blocks it and opens a decision request carrying `summary`, the exact
    /// `human_action` and one "Done — requeue" answer (only a `dismiss`
    /// answer when the run ends held on a completion observation).
    Escalate {
        diagnosis: String,
        human_action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        act: Option<FinalRecoveryAct>,
        /// One or two plain sentences for the card; the diagnosis's opening
        /// stands in when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// A human has to choose. The applier blocks the task and opens a
    /// decision request with these options, each a one-click answer.
    Decide {
        /// One or two plain-language sentences naming the decision needed,
        /// readable without opening the code.
        summary: String,
        /// Two or three options.
        options: Vec<DecisionOptionInput>,
        /// 1-based index of the recommended option.
        recommended: usize,
    },
    /// Mechanical: resume the blocking run from its checkpoints through the
    /// supported resume path. Once per run, counted in the requeue bound.
    ResumeRun { run_id: String, reason: String },
    /// Mechanical: re-request the failed required checks of the task's pull
    /// request at `head_sha`, then requeue it. Once per head, counted in the
    /// requeue bound.
    RerunCi { head_sha: String, reason: String },
    /// An Orbit defect, not a task problem: link an existing friction record
    /// (`friction_id`) or file one (`friction_title` and `friction_body`),
    /// and escalate with the exact human action.
    FrictionReported {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        friction_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        friction_title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        friction_body: Option<String>,
        human_action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        act: Option<FinalRecoveryAct>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
}

impl FinalRecoveryDecision {
    /// Every `decision` tag, in contract order.
    pub const KINDS: [&'static str; 10] = [
        "resume",
        "complete_no_diff",
        "reject",
        "archive",
        "requeue",
        "escalate",
        "decide",
        "resume_run",
        "rerun_ci",
        "friction_reported",
    ];

    /// Parse an activity result strictly: one known decision, no unknown
    /// fields, every text field non-empty and bounded, and a full or
    /// abbreviated hexadecimal `evidence_commit`.
    ///
    /// The fault fields beside the decision ([`FaultAttribution`]) are
    /// checked when present but not required here: the applier reads
    /// decisions Orbit recorded before they existed. An agent's answer is
    /// read through [`Self::parse_attributed`], which requires them.
    pub fn parse(output: &Value) -> Result<Self, FinalRecoveryError> {
        let (decision, fault) = split_fault_fields(output);
        if let Some(fault) = fault.get("fault") {
            RecoveryFault::deserialize(fault).map_err(|error| FinalRecoveryError::Malformed {
                reason: format!("`fault`: {error}"),
            })?;
        }
        if let Some(evidence) = fault.get("fault_evidence")
            && !evidence.is_string()
        {
            return Err(FinalRecoveryError::Malformed {
                reason: "`fault_evidence` must be a string".to_string(),
            });
        }
        let decision =
            Self::deserialize(&decision).map_err(|error| FinalRecoveryError::Malformed {
                reason: error.to_string(),
            })?;
        for (field, value) in decision.text_fields() {
            let value = value.trim();
            if value.is_empty() {
                return Err(FinalRecoveryError::EmptyField { field });
            }
            if value.chars().count() > MAX_DECISION_TEXT_CHARS {
                return Err(FinalRecoveryError::FieldTooLong { field });
            }
        }
        if let Self::CompleteNoDiff {
            evidence_commit, ..
        } = &decision
            && !is_commit_id(evidence_commit.trim())
        {
            return Err(FinalRecoveryError::EvidenceCommit {
                evidence_commit: evidence_commit.clone(),
            });
        }
        decision.validate_shape()?;
        Ok(decision)
    }

    /// Parse an agent's answer: [`Self::parse`] plus the required `fault`
    /// and a non-empty `fault_evidence`. A `fault_judged_by` in the answer is
    /// dropped; only the caller knows who judged.
    pub fn parse_attributed(
        output: &Value,
    ) -> Result<(Self, FaultAttribution), FinalRecoveryError> {
        let decision = Self::parse(output)?;
        let fault = output
            .get("fault")
            .ok_or_else(|| FinalRecoveryError::Malformed {
                reason: format!(
                    "missing field `fault`; expected one of {}",
                    RecoveryFault::ALL.map(RecoveryFault::as_str).join(", ")
                ),
            })
            .and_then(|fault| {
                RecoveryFault::deserialize(fault).map_err(|error| FinalRecoveryError::Malformed {
                    reason: format!("`fault`: {error}"),
                })
            })?;
        let evidence = output
            .get("fault_evidence")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if evidence.trim().is_empty() {
            return Err(FinalRecoveryError::EmptyField {
                field: "fault_evidence",
            });
        }
        if matches!(
            &decision,
            Self::Escalate { act: None, .. } | Self::FrictionReported { act: None, .. }
        ) {
            return Err(FinalRecoveryError::Malformed {
                reason: "missing field `act`".to_string(),
            });
        }
        Ok((decision, FaultAttribution::new(fault, evidence)))
    }

    /// The decision and fault an agent's answer stands for. A missing or
    /// malformed answer, including one without its fault, escalates with an
    /// `unknown` fault naming why, so a broken agent never moves a task.
    pub fn from_attributed_output(output: Option<&Value>) -> (Self, FaultAttribution) {
        let error = match output {
            Some(output) => match Self::parse_attributed(output) {
                Ok(attributed) => return attributed,
                Err(error) => error.to_string(),
            },
            None => "the activity returned no result".to_string(),
        };
        (
            Self::malformed_escalation(&error),
            FaultAttribution::unknown(format!(
                "final recovery returned a malformed decision: {error}"
            )),
        )
    }

    /// The decision an activity result stands for. A missing or malformed
    /// result escalates, naming why, so a broken agent never moves a task.
    pub fn from_output(output: Option<&Value>) -> Self {
        let error = match output {
            Some(output) => match Self::parse(output) {
                Ok(decision) => return decision,
                Err(error) => error.to_string(),
            },
            None => "the activity returned no result".to_string(),
        };
        Self::malformed_escalation(&error)
    }

    fn malformed_escalation(error: &str) -> Self {
        Self::Escalate {
            diagnosis: format!("final recovery returned a malformed decision: {error}"),
            human_action: LOOK_AT_THE_RUN.to_string(),
            summary: Some(
                "The run stopped, and Orbit's own look at it gave no usable answer.".to_string(),
            ),
            act: Some(FinalRecoveryAct::Reversible),
        }
    }

    /// The `decision` tag of this value.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Resume { .. } => "resume",
            Self::CompleteNoDiff { .. } => "complete_no_diff",
            Self::Reject { .. } => "reject",
            Self::Archive { .. } => "archive",
            Self::Requeue { .. } => "requeue",
            Self::Escalate { .. } => "escalate",
            Self::Decide { .. } => "decide",
            Self::ResumeRun { .. } => "resume_run",
            Self::RerunCi { .. } => "rerun_ci",
            Self::FrictionReported { .. } => "friction_reported",
        }
    }

    /// This decision as an activity result, with `fault` and
    /// `fault_evidence` beside its own fields: the shape the applier reads.
    pub fn to_attributed_value(
        &self,
        fault: &FaultAttribution,
    ) -> Result<Value, serde_json::Error> {
        let mut value = serde_json::to_value(self)?;
        if let Value::Object(object) = &mut value {
            object.insert("fault".to_string(), Value::from(fault.fault.as_str()));
            object.insert(
                "fault_evidence".to_string(),
                Value::String(fault.fault_evidence.clone()),
            );
            if let Some(judge) = &fault.judged_by {
                object.insert(
                    FAULT_JUDGED_BY_FIELD.to_string(),
                    Value::String(judge.clone()),
                );
            }
        }
        Ok(value)
    }

    /// The checks a derived `Deserialize` cannot make: option sets, optional
    /// text and the two friction forms.
    fn validate_shape(&self) -> Result<(), FinalRecoveryError> {
        let malformed = |reason: String| FinalRecoveryError::Malformed { reason };
        match self {
            Self::Decide {
                options,
                recommended,
                ..
            } => {
                decision_option_answers(options, *recommended)
                    .map_err(|error| malformed(error.to_string()))?;
                for option in options {
                    for text in [&option.summary, &option.consequence] {
                        if text.chars().count() > MAX_DECISION_TEXT_CHARS {
                            return Err(FinalRecoveryError::FieldTooLong { field: "options" });
                        }
                    }
                }
            }
            Self::Escalate {
                summary: Some(summary),
                ..
            }
            | Self::FrictionReported {
                summary: Some(summary),
                ..
            } => {
                if summary.trim().is_empty() {
                    return Err(FinalRecoveryError::EmptyField { field: "summary" });
                }
                if summary.chars().count() > MAX_DECISION_TEXT_CHARS {
                    return Err(FinalRecoveryError::FieldTooLong { field: "summary" });
                }
            }
            _ => {}
        }
        if let Self::FrictionReported {
            friction_id,
            friction_title,
            friction_body,
            ..
        } = self
        {
            let present = |value: &Option<String>| {
                value
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty())
            };
            // The friction fields are optional, so the common text bound
            // in [`Self::parse`] cannot list them; bound each one supplied.
            for (field, value) in [
                ("friction_id", friction_id),
                ("friction_title", friction_title),
                ("friction_body", friction_body),
            ] {
                if value
                    .as_deref()
                    .is_some_and(|value| value.trim().chars().count() > MAX_DECISION_TEXT_CHARS)
                {
                    return Err(FinalRecoveryError::FieldTooLong { field });
                }
            }
            match (
                present(friction_id),
                present(friction_title),
                present(friction_body),
            ) {
                (true, false, false) | (false, true, true) => {}
                _ => {
                    return Err(malformed(
                        "friction_reported needs either `friction_id`, or both \
                         `friction_title` and `friction_body`"
                            .to_string(),
                    ));
                }
            }
        }
        Ok(())
    }

    fn text_fields(&self) -> Vec<(&'static str, &str)> {
        match self {
            Self::Resume { step_id, rationale } => {
                vec![("step_id", step_id), ("rationale", rationale)]
            }
            Self::CompleteNoDiff {
                evidence_commit,
                rationale,
            } => vec![
                ("evidence_commit", evidence_commit),
                ("rationale", rationale),
            ],
            Self::Reject { reason, evidence } => {
                vec![("reason", reason), ("evidence", evidence)]
            }
            Self::Archive { reason } | Self::Requeue { reason, .. } => vec![("reason", reason)],
            Self::Escalate {
                diagnosis,
                human_action,
                ..
            } => vec![("diagnosis", diagnosis), ("human_action", human_action)],
            Self::Decide { summary, .. } => vec![("summary", summary)],
            Self::ResumeRun { run_id, reason } => vec![("run_id", run_id), ("reason", reason)],
            Self::RerunCi { head_sha, reason } => {
                vec![("head_sha", head_sha), ("reason", reason)]
            }
            Self::FrictionReported { human_action, .. } => vec![("human_action", human_action)],
        }
    }
}

/// Whose fault a final recovery found the run's failure to be. Model ranking
/// charges only [`RecoveryFault::Implementer`]; a decision recorded before
/// faults existed reads as [`RecoveryFault::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryFault {
    /// The implementing agent's work was wrong, incomplete or unvalidated.
    Implementer,
    /// The task was wrong, contradictory, underspecified or obsolete.
    Specification,
    /// The review refused or demanded something it should not have.
    Review,
    /// The host, sandbox, network, provider or CI runner failed.
    Infrastructure,
    /// An Orbit defect: the pipeline, a gate or the applier misbehaved.
    Orbit,
    /// A change from outside the task and its run: a base-branch commit, a
    /// dependency release or a changed upstream contract. An upstream service
    /// outage is [`Self::Infrastructure`].
    External,
    /// The evidence does not settle whose fault it was.
    #[default]
    Unknown,
}

impl RecoveryFault {
    /// Every fault, in contract order.
    pub const ALL: [Self; 7] = [
        Self::Implementer,
        Self::Specification,
        Self::Review,
        Self::Infrastructure,
        Self::Orbit,
        Self::External,
        Self::Unknown,
    ];

    /// The serialized spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Implementer => "implementer",
            Self::Specification => "specification",
            Self::Review => "review",
            Self::Infrastructure => "infrastructure",
            Self::Orbit => "orbit",
            Self::External => "external",
            Self::Unknown => "unknown",
        }
    }
}

impl std::fmt::Display for RecoveryFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A final-recovery decision's fault and the one line of evidence, citing a
/// run, check or file, it rests on. Stored beside the decision; an older
/// record without it reads as `unknown` with no evidence.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FaultAttribution {
    #[serde(default)]
    pub fault: RecoveryFault,
    #[serde(default)]
    pub fault_evidence: String,
    /// The model (or, when the dispatch named none, the provider) of the
    /// recovery agent that judged the fault, as Orbit observed it: never read
    /// from the agent's answer. A fault audit uses it to pick a judge from a
    /// different family. Absent for a fault Orbit set itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judged_by: Option<String>,
}

impl FaultAttribution {
    /// `fault` with `evidence` folded onto one bounded line.
    pub fn new(fault: RecoveryFault, evidence: impl AsRef<str>) -> Self {
        let line = evidence
            .as_ref()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let fault_evidence = if line.chars().count() > MAX_FAULT_EVIDENCE_CHARS {
            let kept: String = line.chars().take(MAX_FAULT_EVIDENCE_CHARS - 1).collect();
            format!("{kept}…")
        } else {
            line
        };
        Self {
            fault,
            fault_evidence,
            judged_by: None,
        }
    }

    /// An `unknown` fault, with why it could not be determined.
    pub fn unknown(evidence: impl AsRef<str>) -> Self {
        Self::new(RecoveryFault::Unknown, evidence)
    }

    /// The fault recorded beside a decision object: `unknown` with no
    /// evidence when the object predates faults or carries an unreadable one.
    pub fn of_output(output: Option<&Value>) -> Self {
        let Some(output) = output else {
            return Self::default();
        };
        let fault = output
            .get("fault")
            .and_then(|fault| RecoveryFault::deserialize(fault).ok())
            .unwrap_or_default();
        let evidence = output
            .get("fault_evidence")
            .and_then(Value::as_str)
            .unwrap_or_default();
        Self::new(fault, evidence).judged_by(
            output
                .get(FAULT_JUDGED_BY_FIELD)
                .and_then(Value::as_str)
                .map(str::to_string),
        )
    }

    /// This attribution, judged by `judge` when Orbit observed one.
    pub fn judged_by(mut self, judge: Option<String>) -> Self {
        self.judged_by = judge
            .map(|judge| judge.trim().to_string())
            .filter(|judge| !judge.is_empty());
        self
    }
}

fn is_commit_id(value: &str) -> bool {
    (7..=64).contains(&value.len()) && value.chars().all(|c| c.is_ascii_hexdigit())
}

/// `output` without its fault fields, and those fields alone.
fn split_fault_fields(output: &Value) -> (Value, serde_json::Map<String, Value>) {
    let mut decision = output.clone();
    let mut fault = serde_json::Map::new();
    if let Value::Object(object) = &mut decision {
        for key in ["fault", "fault_evidence", FAULT_JUDGED_BY_FIELD] {
            if let Some(value) = object.remove(key) {
                fault.insert(key.to_string(), value);
            }
        }
    }
    (decision, fault)
}
