//! Acceptance criteria that only the deployed build on a named host can
//! evidence.
//!
//! The task pilot types such a criterion. An implementer that cannot meet it
//! before merge hands it off as an [`OwedCriterion`] instead of failing, and
//! the owner admits the claim only for a criterion its pilot typed. The
//! delivery then settles in `review`, and an operator records each owed
//! criterion met or failed once the deployed build is measured.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::identity::is_automation_actor;
use crate::task::{TaskDecision, TaskHistoryEntry};

/// The implementer output field that carries the owed criteria.
pub const OWED_CRITERIA_FIELD: &str = "owed_criteria";

/// Task history event naming the criteria a delivery owes after deploy. Its
/// decision is [`TaskDecision::PostDeployOwed`] (legacy entries without a
/// decision carry [`PostDeployOwed`] in their note).
pub const POST_DEPLOY_OWED_EVENT: &str = "post_deploy_owed";

/// Task history event recording an operator's measurement of one owed
/// criterion. Its decision is [`TaskDecision::PostDeployResult`] (legacy
/// entries without a decision carry [`PostDeployResult`] in their note).
pub const POST_DEPLOY_RECORDED_EVENT: &str = "post_deploy_recorded";

/// First-line prefix of an operator comment that records a result:
/// `post-deploy: met <N>` or `post-deploy: failed <N>`, evidence below it.
pub const POST_DEPLOY_HEADER: &str = "post-deploy:";

/// One acceptance criterion a delivery owes until the deployed build is
/// measured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OwedCriterion {
    /// 1-based index of the task's acceptance criteria.
    pub criterion: usize,
    /// The host whose deployed build the measurement runs against.
    pub host: String,
    /// The exact measurement command.
    pub command: String,
    /// The value the measurement must meet, such as `p95 <= 150 ms`.
    pub target: String,
    /// What the candidate itself showed for the criterion, if anything.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub candidate_evidence: String,
}

impl OwedCriterion {
    /// The owed criteria in an implementer's `output`: empty when it names
    /// none, refused when the field is malformed or names a criterion twice.
    pub fn from_output(output: &Value) -> Result<Vec<Self>, String> {
        let value = match output.get(OWED_CRITERIA_FIELD) {
            None | Some(Value::Null) => return Ok(Vec::new()),
            Some(value) => value,
        };
        let owed: Vec<Self> = serde_json::from_value(value.clone()).map_err(|error| {
            format!(
                "`{OWED_CRITERIA_FIELD}` must be `[{{\"criterion\": N, \"host\": ..., \
                 \"command\": ..., \"target\": ..., \"candidate_evidence\": ...}}]`: {error}"
            )
        })?;
        Self::check_all(&owed)?;
        Ok(owed)
    }

    /// Refuse a list that names a criterion twice or leaves a required field
    /// empty. A typed handoff carries the list without the output parse.
    pub fn check_all(owed: &[Self]) -> Result<(), String> {
        let mut seen = Vec::new();
        for entry in owed {
            if entry.criterion == 0 {
                return Err(format!(
                    "`{OWED_CRITERIA_FIELD}` criterion must be a 1-based acceptance criterion index"
                ));
            }
            for (field, value) in [
                ("host", &entry.host),
                ("command", &entry.command),
                ("target", &entry.target),
            ] {
                if value.trim().is_empty() {
                    return Err(format!(
                        "`{OWED_CRITERIA_FIELD}` criterion {} needs a non-empty {field}",
                        entry.criterion
                    ));
                }
            }
            if seen.contains(&entry.criterion) {
                return Err(format!(
                    "`{OWED_CRITERIA_FIELD}` names criterion {} twice",
                    entry.criterion
                ));
            }
            seen.push(entry.criterion);
        }
        Ok(())
    }
}

/// The payload of a [`POST_DEPLOY_OWED_EVENT`]: the run that delivered and the
/// criteria it owes, stored on [`TaskDecision::PostDeployOwed`] (and mirrored
/// in the note for people and older readers). The newest one is the task's
/// current record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostDeployOwed {
    pub run_id: String,
    pub criteria: Vec<OwedCriterion>,
}

impl PostDeployOwed {
    /// Decode one [`POST_DEPLOY_OWED_EVENT`] history entry from its typed
    /// [`TaskDecision::PostDeployOwed`] payload, consulting the legacy JSON
    /// note only when `entry.decision` is `None`.
    ///
    /// Returns `None` for any other event, for a mismatched `TaskDecision`
    /// variant, for an unreadable legacy note, or when the owed criteria fail
    /// [`OwedCriterion::check_all`].
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        if entry.event != POST_DEPLOY_OWED_EVENT {
            return None;
        }
        Self::decode_owed_entry(entry).ok()
    }

    fn decode_owed_entry(entry: &TaskHistoryEntry) -> Result<Self, String> {
        let owed = match &entry.decision {
            Some(TaskDecision::PostDeployOwed(owed)) => owed.clone(),
            Some(_) => {
                return Err("decision payload is not post_deploy_owed".to_string());
            }
            None => decode_legacy_owed_note(entry.note.as_deref())?,
        };
        OwedCriterion::check_all(&owed.criteria)?;
        Ok(owed)
    }
}

/// An operator's measurement of an owed criterion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostDeployOutcome {
    Met,
    Failed,
}

impl PostDeployOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Met => "met",
            Self::Failed => "failed",
        }
    }
}

/// The payload of a [`POST_DEPLOY_RECORDED_EVENT`], stored on
/// [`TaskDecision::PostDeployResult`] (and mirrored in the note for people and
/// older readers).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostDeployResult {
    pub criterion: usize,
    pub outcome: PostDeployOutcome,
    pub evidence: String,
}

impl PostDeployResult {
    /// Decode one [`POST_DEPLOY_RECORDED_EVENT`] history entry from its typed
    /// [`TaskDecision::PostDeployResult`] payload, consulting the legacy JSON
    /// note only when `entry.decision` is `None`.
    ///
    /// Returns `None` for any other event, for a mismatched `TaskDecision`
    /// variant, or for an unreadable legacy note.
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        if entry.event != POST_DEPLOY_RECORDED_EVENT {
            return None;
        }
        match &entry.decision {
            Some(TaskDecision::PostDeployResult(result)) => Some(result.clone()),
            Some(_) => None,
            None => decode_legacy_result_note(entry.note.as_deref()),
        }
    }
}

/// An operator's recorded result for one owed criterion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedPostDeploy {
    /// The operator's measurement.
    pub result: PostDeployResult,
    /// Persisted operator attribution.
    pub by: String,
    /// When the measurement was recorded.
    pub at: DateTime<Utc>,
}

/// The task's current owed record: the newest [`POST_DEPLOY_OWED_EVENT`],
/// with the latest operator result after it for each criterion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostDeployRecord {
    /// The latest accepted owed declaration.
    pub owed: PostDeployOwed,
    /// Latest operator results, aligned with the owed criteria.
    pub recorded: Vec<Option<RecordedPostDeploy>>,
}

impl PostDeployRecord {
    /// Read the current declaration and subsequent operator measurements.
    ///
    /// No declaration is `Ok(None)`. An unreadable newest declaration is an
    /// error: completion must fail closed, never reuse an older declaration.
    /// The newest declaration must name an automation writer (a system label
    /// or machine id). Operator-authored entries cannot replace obligations;
    /// operator measurements are read separately after the declaration.
    ///
    /// Matching typed [`TaskDecision::PostDeployOwed`] and
    /// [`TaskDecision::PostDeployResult`] payloads always take precedence over
    /// notes; a mismatched decision variant never falls back to a note, and
    /// legacy note decoding runs only when `decision` is `None`.
    pub fn read(history: &[TaskHistoryEntry]) -> Result<Option<Self>, super::WorkflowError> {
        let Some((start, entry)) = history
            .iter()
            .enumerate()
            .rev()
            .find(|(_, entry)| entry.event == POST_DEPLOY_OWED_EVENT)
        else {
            return Ok(None);
        };
        let unreadable = |reason| {
            super::WorkflowError::Invalid(format!(
                "newest post-deploy owed declaration at {} is unreadable: {reason}",
                entry.at
            ))
        };
        if !is_automation_actor(&entry.by) {
            return Err(unreadable(format!(
                "writer `{}` is not an automation actor",
                entry.by
            )));
        }
        let owed = PostDeployOwed::decode_owed_entry(entry).map_err(unreadable)?;
        let mut recorded: Vec<Option<RecordedPostDeploy>> =
            owed.criteria.iter().map(|_| None).collect();
        for entry in &history[start + 1..] {
            if entry.event != POST_DEPLOY_RECORDED_EVENT
                || !crate::task::is_human_attributed_task_actor(&entry.by)
            {
                continue;
            }
            let Some(result) = PostDeployResult::from_entry(entry) else {
                continue;
            };
            if let Some(slot) = owed
                .criteria
                .iter()
                .position(|owed| owed.criterion == result.criterion)
            {
                recorded[slot] = Some(RecordedPostDeploy {
                    result,
                    by: entry.by.clone(),
                    at: entry.at,
                });
            }
        }
        Ok(Some(Self { owed, recorded }))
    }

    /// Criteria no operator has recorded met.
    pub fn outstanding(&self) -> Vec<usize> {
        self.owed
            .criteria
            .iter()
            .zip(&self.recorded)
            .filter(|(_, recorded)| {
                !recorded
                    .as_ref()
                    .is_some_and(|recorded| recorded.result.outcome == PostDeployOutcome::Met)
            })
            .map(|(owed, _)| owed.criterion)
            .collect()
    }
}

/// The outcome and criterion a comment's first line records, `None` when it
/// is not a [`POST_DEPLOY_HEADER`] line, and an error when it is one that
/// does not read `post-deploy: met|failed <N>`.
pub fn post_deploy_header(line: &str) -> Option<Result<(PostDeployOutcome, usize), String>> {
    let rest = line.trim().strip_prefix(POST_DEPLOY_HEADER)?;
    let mut words = rest.split_whitespace();
    let outcome = match words.next() {
        Some("met") => Some(PostDeployOutcome::Met),
        Some("failed") => Some(PostDeployOutcome::Failed),
        _ => None,
    };
    let criterion = words
        .next()
        .and_then(|word| word.parse::<usize>().ok())
        .filter(|criterion| *criterion > 0);
    Some(match (outcome, criterion, words.next()) {
        (Some(outcome), Some(criterion), None) => Ok((outcome, criterion)),
        _ => Err(format!(
            "a post-deploy record's first line reads `{POST_DEPLOY_HEADER} met <N>` or \
             `{POST_DEPLOY_HEADER} failed <N>`, where N is the owed criterion"
        )),
    })
}

/// Compatibility decoder for decisionless legacy [`POST_DEPLOY_OWED_EVENT`] notes.
fn decode_legacy_owed_note(note: Option<&str>) -> Result<PostDeployOwed, String> {
    let note = note.ok_or_else(|| "missing note".to_string())?;
    serde_json::from_str(note).map_err(|error| error.to_string())
}

/// Compatibility decoder for decisionless legacy [`POST_DEPLOY_RECORDED_EVENT`] notes.
fn decode_legacy_result_note(note: Option<&str>) -> Option<PostDeployResult> {
    note.and_then(|note| serde_json::from_str(note).ok())
}
