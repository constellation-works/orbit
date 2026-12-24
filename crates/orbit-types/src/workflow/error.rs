use chrono::{DateTime, Utc};
use thiserror::Error;

use super::activity_job::RETIRED_BACKEND_MIGRATION;
use super::final_recovery::MAX_DECISION_TEXT_CHARS;
use super::review::{
    REVIEW_ADMISSION_KEY, REVIEW_CONTRACT_VERSION, REVIEW_REPORT_ARTIFACT,
    REVIEW_REPORT_HISTORY_ARTIFACT, REVIEW_REPORT_HISTORY_LIMIT, REVIEW_REPORT_HISTORY_VERSION,
    REVIEW_REQUEST_KEY, RecordGap, ValidationOutcome,
};
use super::{JobRunState, RunEvent};

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum WorkflowError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    JobValidation(String),
    #[error("{0}")]
    SkillValidation(String),
}

/// A job run state change or step result the run lifecycle refuses.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum JobRunStateError {
    /// `state` is terminal, so no event moves it.
    #[error("invalid job run state transition: {state} + {event:?} (state is terminal)")]
    Terminal { state: JobRunState, event: RunEvent },
    /// `event` does not apply to the non-terminal `state`.
    #[error("invalid job run state transition: {state} + {event:?}")]
    Transition { state: JobRunState, event: RunEvent },
    /// `state` is not one of the write-once step result states.
    #[error(
        "invalid step result state: {state} (must be success, failed, timeout, skipped, \
         cancelled, interrupted, or held)"
    )]
    StepState { state: JobRunState },
}

/// A value of the retired `backend` key other than the inert `cli`.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error(
    "`backend: {value}` is no longer supported: {}",
    RETIRED_BACKEND_MIGRATION
)]
pub struct RetiredBackendError {
    pub value: String,
}

/// A `final_recovery` activity result that is not exactly one decision.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum FinalRecoveryError {
    /// The result does not deserialize as a known decision.
    #[error("{reason}")]
    Malformed { reason: String },
    #[error("`{field}` must not be empty")]
    EmptyField { field: &'static str },
    #[error("`{field}` exceeds {} characters", MAX_DECISION_TEXT_CHARS)]
    FieldTooLong { field: &'static str },
    #[error(
        "`evidence_commit` must be a 7 to 64 character hexadecimal commit id, not \
         '{evidence_commit}'"
    )]
    EvidenceCommit { evidence_commit: String },
}

/// A review report that does not match the review report contract.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ReviewReportError {
    #[error("review report is not JSON: {reason}")]
    NotJson { reason: String },
    /// `detail` names the first offending field when one can be located.
    #[error("{detail}")]
    Contract { detail: String },
}

/// A review report history that cannot be read, or a report revision it
/// refuses to retain.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ReviewHistoryError {
    /// The stored history is not valid JSON of the history shape.
    #[error("{} is unreadable: {reason}", REVIEW_REPORT_HISTORY_ARTIFACT)]
    Unreadable { reason: String },
    #[error(
        "{} has schema_version {found}; this build reads version {}",
        REVIEW_REPORT_HISTORY_ARTIFACT,
        REVIEW_REPORT_HISTORY_VERSION
    )]
    UnsupportedVersion { found: u32 },
    /// One attempt filled the history; recording more would drop its own
    /// obligations.
    #[error(
        "attempt {attempt_id} already recorded {} report revisions; settle it or admit a fresh \
         review",
        REVIEW_REPORT_HISTORY_LIMIT
    )]
    AttemptFull { attempt_id: String },
    /// Required records without a stable id: each command with a free id to
    /// suggest for it.
    #[error(
        "{}: every required validation record needs a stable, non-empty `id` that later \
         revisions carry forward; these have none: {}. Add the ids and attach the report again",
        REVIEW_REPORT_ARTIFACT,
        missing_record_ids(.missing)
    )]
    RecordIdsMissing { missing: Vec<(String, String)> },
    /// More than one record uses `id`, other than one `superseded` attempt
    /// and its `required` replacement.
    #[error(
        "{}: validation record id `{id}` is used by multiple records ({}); give each check a \
         distinct id. Only one `superseded` attempt and its `required` replacement may share an \
         id; correct the report and attach it again",
        REVIEW_REPORT_ARTIFACT,
        backticked(.commands)
    )]
    RecordIdReused { id: String, commands: Vec<String> },
    /// The report fails to account for required record `id` that an
    /// earlier revision of `attempt_id` recorded with `outcome`.
    #[error(
        "{}: required validation record `{id}` (`{command}`) was recorded {} by an earlier \
         revision of attempt {attempt_id} and this report {}. Carry `\"id\": \"{id}\"` forward \
         on a `required` record (or a `superseded` one with its passing replacement) holding the \
         check's current command and outcome{}; then attach the report again",
        REVIEW_REPORT_ARTIFACT,
        .outcome.as_str(),
        .gap.describe(),
        retire_hint(.id, *.outcome)
    )]
    RecordDropped {
        id: String,
        command: String,
        outcome: ValidationOutcome,
        attempt_id: String,
        gap: RecordGap,
    },
}

/// A review admission snapshot in a run input that this build cannot use.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ReviewAdmissionError {
    #[error("invalid `{}` run input: {reason}", REVIEW_ADMISSION_KEY)]
    Malformed { reason: String },
    #[error(
        "unsupported `{}` run input: contract_version {found} is not the supported review \
         contract version {}",
        REVIEW_ADMISSION_KEY,
        REVIEW_CONTRACT_VERSION
    )]
    UnsupportedContractVersion { found: u32 },
    #[error(
        "invalid `{}` run input: expected before-pr or before-landing, got {found}",
        REVIEW_REQUEST_KEY
    )]
    MalformedRequest { found: String },
}

/// Why a tag's instructions could not be given to an activity. Each message
/// leads with a reason token, so a refused dispatch names its cause.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TagInstructionError {
    /// The instruction file is missing, unreadable, not UTF-8 or empty.
    #[error("tag_instruction_unreadable: tag `{tag}` ({role}) file {origin}: {reason}")]
    Unreadable {
        tag: String,
        role: &'static str,
        origin: String,
        reason: String,
    },
    /// The instruction file is larger than the per-file cap.
    #[error(
        "tag_instruction_too_large: tag `{tag}` ({role}) file {origin} is {bytes} bytes; \
         the limit is {limit}"
    )]
    FileTooLarge {
        tag: String,
        role: &'static str,
        origin: String,
        bytes: usize,
        limit: usize,
    },
    /// The instructions one prompt would receive exceed the per-prompt cap.
    #[error(
        "tag_instructions_too_large: the {role} prompt's tag instructions total {bytes} bytes; \
         the limit is {limit}"
    )]
    PromptTooLarge {
        role: &'static str,
        bytes: usize,
        limit: usize,
    },
    /// A captured refusal or an unreadable capture, carried as recorded.
    #[error("{0}")]
    Capture(String),
}

/// A PR-repair ledger entry that cannot be read. The decision that reads it
/// refuses, naming the entry by its event and time.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PrLedgerError {
    /// The entry carries neither a decision nor a note.
    #[error("unreadable `{event}` ledger entry of {}: it has no note", .at.to_rfc3339())]
    MissingNote { event: String, at: DateTime<Utc> },
    /// The entry's note is not the record its event names.
    #[error("unreadable `{event}` ledger entry of {}: malformed note: {reason}", .at.to_rfc3339())]
    MalformedNote {
        event: String,
        at: DateTime<Utc>,
        reason: String,
    },
    /// The entry carries a decision of another kind.
    #[error("unreadable `{event}` ledger entry of {}: mismatched decision", .at.to_rfc3339())]
    MismatchedDecision { event: String, at: DateTime<Utc> },
}

impl PrLedgerError {
    /// When the unreadable entry was recorded.
    pub fn at(&self) -> DateTime<Utc> {
        match self {
            Self::MissingNote { at, .. }
            | Self::MalformedNote { at, .. }
            | Self::MismatchedDecision { at, .. } => *at,
        }
    }
}

/// A template refused when it is parsed. `key` names the setting.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ConventionTemplateError {
    #[error("{key}: unknown placeholder `{{{{{placeholder}}}}}`; known placeholders: {known}")]
    UnknownPlaceholder {
        key: String,
        placeholder: String,
        known: &'static str,
    },
    #[error("{key}: unterminated placeholder (a `{{{{` without a matching `}}}}`)")]
    Unterminated { key: String },
    #[error("{key}: {reason}")]
    Invalid { key: String, reason: String },
}

/// Why a mandate artifact is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResidentMandateError {
    /// The artifact is not a JSON mandate object.
    #[error("the mandate is not valid JSON for resident.mandate/v1: {0}")]
    Malformed(String),
    /// The schema id is not the supported one.
    #[error("the mandate schema must be `resident.mandate/v1`, not `{0}`")]
    Schema(String),
    /// A required field is empty.
    #[error("mandate `{0}` must not be empty")]
    Empty(&'static str),
    /// A one-line field spans lines or is too long.
    #[error("mandate `{0}` must be one line of at most 240 characters")]
    NotOneLine(String),
    /// Exit criteria count outside 1–8.
    #[error("a mandate holds 1-8 exit criteria, not {0}")]
    ExitCriteriaCount(usize),
    /// A workspace is listed twice.
    #[error("mandate workspace `{0}` is listed twice")]
    DuplicateWorkspace(String),
    /// The cadence floor or heartbeat is out of range.
    #[error("{0}")]
    Cadence(String),
    /// The seat field does not match the mandate's workspace scope.
    #[error("{0}")]
    InvalidSeat(String),
}

/// Why a structured resident comment is refused; core judges cycle freshness.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResidentCommentError {
    /// The record failed schema, size, or field validation, carrying the
    /// offending field name when validation identified one.
    #[error("resident_record_invalid: {message}")]
    Invalid {
        field: Option<String>,
        message: String,
    },
}

impl ResidentCommentError {
    /// The offending field name when validation identified a specific field.
    pub fn field(&self) -> Option<&str> {
        match self {
            Self::Invalid { field, .. } => field.as_deref(),
        }
    }

    /// The diagnostic detail without the `resident_record_invalid:` prefix.
    pub fn message(&self) -> &str {
        match self {
            Self::Invalid { message, .. } => message,
        }
    }
}

fn missing_record_ids(missing: &[(String, String)]) -> String {
    missing
        .iter()
        .map(|(command, id)| format!("`{command}` -> `\"id\": \"{id}\"`"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn backticked(commands: &[String]) -> String {
    commands
        .iter()
        .map(|command| format!("`{command}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn retire_hint(id: &str, outcome: ValidationOutcome) -> String {
    if outcome == ValidationOutcome::Failed {
        "; a failed record cannot be retired, so rerun it".to_string()
    } else {
        format!(
            ", or list it in `retired_validation` as \
             {{\"id\": \"{id}\", \"reason\": \"<why it no longer applies>\"}}"
        )
    }
}
