//! Code-scanning alert evidence readers.

use serde::{Deserialize, Serialize};

use super::TaskDecision;
use crate::task::TaskHistoryEntry;

/// Task artifact carrying the repair executor's per-alert conclusions.
pub const CODE_SCANNING_DISPOSITIONS_ARTIFACT: &str = "code-scanning-dispositions.json";

/// Version of the Code scanning disposition report.
pub const CODE_SCANNING_DISPOSITIONS_SCHEMA_VERSION: u32 = 1;

/// Typed Code scanning alert evidence carried on a per-alert task's
/// creation history. The task description renders the same fields for
/// people; consolidation matches on this struct, never on that prose.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodeScanningAlertEvidence {
    pub repository: String,
    pub number: u64,
    pub rule_id: String,
    pub rule_name: String,
    pub security_severity: String,
    pub tool_name: String,
    pub tool_version: String,
    pub tool_guid: String,
    pub message: String,
    pub git_ref: String,
    pub commit_sha: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u64>,
    pub created_at: String,
    pub updated_at: String,
    pub html_url: String,
}

/// A creation history entry carries a decision that is not Code scanning
/// alert evidence, so no legacy text may stand in for it.
#[derive(Debug, thiserror::Error)]
#[error("creation history carries a mismatched decision")]
pub struct CodeScanningAlertEvidenceError;

impl CodeScanningAlertEvidence {
    /// Read the evidence one history entry carries. `Ok(None)` means the
    /// entry carries no decision, so a caller may consult its isolated
    /// legacy reader; a mismatched decision is an error and must never
    /// fall through to text.
    pub fn from_entry(
        entry: &TaskHistoryEntry,
    ) -> Result<Option<Self>, CodeScanningAlertEvidenceError> {
        match &entry.decision {
            Some(TaskDecision::CodeScanningAlert(evidence)) => Ok(Some(evidence.clone())),
            Some(_) => Err(CodeScanningAlertEvidenceError),
            None => Ok(None),
        }
    }

    /// Read the evidence a task's creation history carries: the decision
    /// on its `created` entry. Later entries carry other decisions and
    /// are not consulted. `Ok(None)` when that entry (or the history)
    /// carries no decision.
    pub fn from_history(
        history: &[TaskHistoryEntry],
    ) -> Result<Option<Self>, CodeScanningAlertEvidenceError> {
        let Some(created) = history.iter().find(|entry| entry.event == "created") else {
            return Ok(None);
        };
        Self::from_entry(created)
    }
}

/// Typed identity of a grouped Code scanning task: the alerts one repair
/// owns, recorded on its creation history. The description renders the same
/// shared cause and per-alert ledger for people; post-fix-scan deferral and
/// rejected-owner suppression match on this struct, never on that prose.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodeScanningGroupEvidence {
    /// Repository full name; empty when the snapshot did not name one.
    pub repository: String,
    /// The analyzed ref every member shares; empty when unreported.
    pub git_ref: String,
    /// The shared-cause key the group was formed under.
    pub cause_key: String,
    /// One entry per alert the task owns.
    pub alerts: Vec<CodeScanningAlertEvidence>,
}

impl CodeScanningGroupEvidence {
    /// Read the group evidence one history entry carries. `Ok(None)` means
    /// the entry carries no decision, so a caller may consult its isolated
    /// legacy reader; a mismatched decision is an error and must never fall
    /// through to text.
    pub fn from_entry(
        entry: &TaskHistoryEntry,
    ) -> Result<Option<Self>, CodeScanningGroupEvidenceError> {
        match &entry.decision {
            Some(TaskDecision::CodeScanningGroup(evidence)) => Ok(Some(evidence.clone())),
            Some(_) => Err(CodeScanningGroupEvidenceError),
            None => Ok(None),
        }
    }

    /// Read the group evidence on a task's `created` entry. Later entries
    /// are not consulted. `Ok(None)` when that entry (or the history)
    /// carries no decision.
    pub fn from_history(
        history: &[TaskHistoryEntry],
    ) -> Result<Option<Self>, CodeScanningGroupEvidenceError> {
        let Some(created) = history.iter().find(|entry| entry.event == "created") else {
            return Ok(None);
        };
        Self::from_entry(created)
    }
}

/// A creation history entry carries a decision that is not grouped Code
/// scanning evidence, so no legacy text may stand in for it.
#[derive(Debug, thiserror::Error)]
#[error("creation history carries a mismatched decision")]
pub struct CodeScanningGroupEvidenceError;

/// Source-side disposition of a Code scanning alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CodeScanningAlertDisposition {
    Fixed,
    AlreadyCovered,
    NotReproducibleInSource,
}

/// Source evidence for one alert owned by the repair task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodeScanningDispositionEntry {
    /// Positive alert number from the task's recorded identity.
    pub alert_number: u64,
    pub disposition: CodeScanningAlertDisposition,
    /// Source location and observation supporting the disposition.
    pub evidence: String,
    /// Full revision of the covering fix, required for an already-covered alert.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covering_revision: Option<String>,
}

/// Versioned evidence submitted with a Code scanning repair handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodeScanningDispositionReport {
    pub schema_version: u32,
    pub dispositions: Vec<CodeScanningDispositionEntry>,
}
