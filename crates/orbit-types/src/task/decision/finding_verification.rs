//! Finding verification verdicts recorded on [`FINDING_VERIFIED_EVENT`]
//! task history entries as [`TaskDecision::FindingVerification`].
//!
//! The event's JSON note stays for people and older readers. Consumers read
//! through [`FindingVerification::latest`] or [`FindingVerification::from_entry`],
//! which trust only [`FINDING_VERIFICATION_ACTOR`] entries, prefer the typed
//! decision even if the note disagrees, refuse to fall back to the note beside
//! a mismatched decision, and consult the isolated legacy JSON decoder only
//! for decisionless entries written before the typed variant existed.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::TaskDecision;
use crate::task::{DefectSeverity, TaskComplexity, TaskHistoryEntry};

/// The actor every finding-verification verdict write is attributed to.
pub const FINDING_VERIFICATION_ACTOR: &str = "finding-verification";

/// The trusted history event carrying a [`FindingVerification`] verdict record.
pub const FINDING_VERIFIED_EVENT: &str = "finding_verified";

/// Schema version of [`FindingVerification`] persisted in task history.
pub const FINDING_VERIFICATION_SCHEMA_VERSION: u32 = 1;

/// Outcome of verifying a review-filed defect finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum FindingVerdict {
    /// The defect was confirmed at the verified commit.
    Confirmed,
    /// The finding was judged invalid or absent at the verified commit.
    Rejected,
}

impl FindingVerdict {
    /// Lowercase human label used in verdict comments.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Rejected => "rejected",
        }
    }
}

/// Confidence level reported for a finding verification verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VerdictConfidence {
    /// High confidence in the verdict.
    High,
    /// Medium confidence in the verdict.
    Medium,
    /// Low confidence in the verdict.
    Low,
}

/// Why a review-filed finding was rejected by verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectionReason {
    /// The code does not behave the way the finding claims.
    PremiseWrong,
    /// The defect existed but the pinned revision no longer has it.
    AlreadyFixed,
    /// The defective path cannot be reached from any caller.
    Unreachable,
    /// Another task already tracks the same defect.
    Duplicate,
}

/// Which route decided a verdict. Records the job wrote before the other
/// routes existed carry no source and read as [`Self::Verification`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictSource {
    /// `finding_verification_pipeline`.
    #[default]
    Verification,
    /// The task pilot's `finding_invalid` result.
    TaskPilot,
    /// An implementer's `finding-invalid.json` report at its claim base.
    Implementer,
    /// A delivery's in-line visual verification, carried to the follow-up
    /// filed for a confirmed visual finding after landing. Visual review
    /// was removed: nothing writes this source any more, and it stays so
    /// verdicts recorded before then still load.
    VisualReview,
}

impl VerdictSource {
    fn is_verification(&self) -> bool {
        *self == Self::Verification
    }

    /// Human label for the route that produced this verdict.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Verification => "verification",
            Self::TaskPilot => "task-pilot",
            Self::Implementer => "implementer",
            Self::VisualReview => "visual-review",
        }
    }
}

/// One cited location, `path:line` at the verified revision, and why it
/// matters. A verdict recorded before visual review was removed may cite an
/// image region instead; it still loads, but a new report must cite a source
/// line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingEvidence {
    /// Source citation such as `path:line`.
    pub location: String,
    /// Why the cited location supports the verdict.
    pub note: String,
}

/// Structured rejection details carried by a rejected [`FindingVerification`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingRejection {
    /// Categorized reason the finding was rejected.
    pub reason: RejectionReason,
    /// The commit that fixed it, for `already_fixed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_at: Option<String>,
    /// The task that already tracks it, for `duplicate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<String>,
    /// Narrative justification with citations.
    pub detail: String,
}

/// One verifier's contribution to a recorded verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifierVerdict {
    /// Crew name that performed the verification pass.
    pub crew: String,
    /// Complexity tier drawn for this pass.
    pub tier: TaskComplexity,
    /// Verdict reached by this verifier.
    pub verdict: FindingVerdict,
    /// Confidence reported by this verifier.
    pub confidence: VerdictConfidence,
}

/// The recorded verdict: the final verifier's report at the host-pinned
/// revision, with every crew that verified the task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingVerification {
    /// Schema version of this persisted verdict payload.
    pub schema_version: u32,
    /// The route that decided it; absent for the verification job.
    #[serde(default, skip_serializing_if = "VerdictSource::is_verification")]
    pub source: VerdictSource,
    /// Final verdict reached on the finding.
    pub verdict: FindingVerdict,
    /// Confidence reported for the final verdict.
    pub confidence: VerdictConfidence,
    /// The commit the verifiers inspected and the evidence cites.
    pub verified_sha: String,
    /// The prepared finding material this verdict judges. Legacy records
    /// without a fingerprint remain readable but cannot authorize admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding_fingerprint: Option<String>,
    /// Base branch at which the finding was verified.
    pub base_branch: String,
    /// Verified defect severity, when confirmed with a rating.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<DefectSeverity>,
    /// Supporting citations at `verified_sha`.
    pub evidence: Vec<FindingEvidence>,
    /// Full reasoning behind the verdict.
    pub reasoning: String,
    /// Optional reproduction steps for a confirmed defect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reproduction: Option<String>,
    /// Structured rejection details, present for rejected findings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection: Option<FindingRejection>,
    /// Every verifier in order; the last one decided.
    pub crews: Vec<VerifierVerdict>,
    /// Whether verification escalated across tiers.
    pub escalated: bool,
    /// Run identifier that produced the verdict, when recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Timestamp when the verdict was recorded.
    pub verified_at: DateTime<Utc>,
}

impl FindingVerification {
    /// Decode one trusted [`FINDING_VERIFIED_EVENT`] history entry from its
    /// typed [`TaskDecision::FindingVerification`] payload, consulting the
    /// legacy JSON note only when `entry.decision` is `None`.
    ///
    /// Returns `None` for any other event, for a foreign writer, for a
    /// mismatched `TaskDecision` variant, for an unsupported schema version,
    /// or for an unreadable legacy note.
    #[must_use]
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        if !Self::is_trusted_entry(entry) {
            return None;
        }
        let record = match &entry.decision {
            Some(TaskDecision::FindingVerification(record)) => record.clone(),
            Some(_) => return None,
            None => decode_legacy_finding_verification_note(entry.note.as_deref())?,
        };
        (record.schema_version == FINDING_VERIFICATION_SCHEMA_VERSION).then_some(record)
    }

    /// The latest trusted verdict `history` records, read only from
    /// [`FINDING_VERIFICATION_ACTOR`]'s [`FINDING_VERIFIED_EVENT`] entries.
    ///
    /// Only the newest trusted entry counts: an unreadable legacy note, a
    /// mismatched decision variant, or an unsupported schema version there
    /// never revives an older, superseded verdict. Foreign writers are
    /// ignored.
    #[must_use]
    pub fn latest(history: &[TaskHistoryEntry]) -> Option<Self> {
        let entry = history
            .iter()
            .rev()
            .find(|entry| Self::is_trusted_entry(entry))?;
        Self::from_entry(entry)
    }

    /// Whether `entry` is a trusted [`FINDING_VERIFIED_EVENT`] written by
    /// [`FINDING_VERIFICATION_ACTOR`].
    #[must_use]
    pub fn is_trusted_entry(entry: &TaskHistoryEntry) -> bool {
        entry.event == FINDING_VERIFIED_EVENT && entry.by == FINDING_VERIFICATION_ACTOR
    }
}

/// Decisionless compatibility decoder for `finding_verified` entries written
/// before [`TaskDecision::FindingVerification`] existed.
fn decode_legacy_finding_verification_note(note: Option<&str>) -> Option<FindingVerification> {
    serde_json::from_str(note?).ok()
}
