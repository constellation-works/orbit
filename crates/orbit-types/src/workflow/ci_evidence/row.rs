//! Run and job rows within a CI evidence snapshot.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Number, Value};
use std::fmt;
use std::sync::Arc;

use super::{BoundCiDiagnosticUnit, CiEvidenceError, DecodedCiDiagnosticUnit};

/// A field whose absence and explicit null are distinct on the snapshot wire.
#[derive(Debug, Clone, PartialEq)]
pub struct CiEvidenceField<T> {
    present: bool,
    value: Option<T>,
}

impl<T> CiEvidenceField<T> {
    pub fn is_missing(&self) -> bool {
        !self.present
    }

    pub fn as_ref(&self) -> Option<&T> {
        self.value.as_ref()
    }

    pub fn as_deref(&self) -> Option<&T::Target>
    where
        T: std::ops::Deref,
    {
        self.value.as_deref()
    }

    /// Include an explicit null when projecting an audit list of present keys.
    pub fn present(&self) -> Option<&Self> {
        self.present.then_some(self)
    }

    pub fn into_option(self) -> Option<T> {
        self.value
    }
}

impl CiEvidenceField<CiEvidenceId> {
    pub fn as_u64(&self) -> Option<u64> {
        self.as_ref().and_then(CiEvidenceId::as_u64)
    }

    pub fn display(&self) -> String {
        self.as_ref().map(ToString::to_string).unwrap_or_default()
    }

    pub fn to_json(&self) -> Value {
        self.as_ref().map_or(Value::Null, CiEvidenceId::to_json)
    }
}

impl<T> Default for CiEvidenceField<T> {
    fn default() -> Self {
        Self {
            present: false,
            value: None,
        }
    }
}

impl<T> From<Option<T>> for CiEvidenceField<T> {
    fn from(value: Option<T>) -> Self {
        Self {
            present: true,
            value,
        }
    }
}

impl<T: Serialize> Serialize for CiEvidenceField<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.value.serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for CiEvidenceField<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Option::<T>::deserialize(deserializer).map(Self::from)
    }
}

/// GitHub emits numeric IDs. Legacy snapshots may carry the same ID as text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CiEvidenceId {
    Number(Number),
    Text(String),
}

impl CiEvidenceId {
    pub fn from_provider(value: &Value) -> Option<Self> {
        match value {
            Value::Number(number) => Some(Self::Number(number.clone())),
            Value::String(text) => Some(Self::Text(text.clone())),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Number(number) => number.as_u64(),
            Self::Text(_) => None,
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            Self::Number(number) => Value::Number(number.clone()),
            Self::Text(text) => Value::String(text.clone()),
        }
    }
}

impl fmt::Display for CiEvidenceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(number) => number.fmt(formatter),
            Self::Text(text) => formatter.write_str(text.trim()),
        }
    }
}

/// Preserve invalid diagnostic payloads for replay while keeping their
/// validation outcome available to the filing safety checks.
#[derive(Debug, Clone, PartialEq)]
pub struct CiSnapshotDiagnostic {
    decoded: DecodedCiDiagnosticUnit,
    original: Option<Value>,
}

impl CiSnapshotDiagnostic {
    pub fn decoded(&self) -> &DecodedCiDiagnosticUnit {
        &self.decoded
    }
}

impl From<BoundCiDiagnosticUnit> for CiSnapshotDiagnostic {
    fn from(unit: BoundCiDiagnosticUnit) -> Self {
        Self {
            decoded: DecodedCiDiagnosticUnit::Bound(unit),
            original: None,
        }
    }
}

impl Serialize for CiSnapshotDiagnostic {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if let Some(original) = &self.original {
            original.serialize(serializer)
        } else {
            self.decoded.as_bound().serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for CiSnapshotDiagnostic {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let original = Value::deserialize(deserializer)?;
        let decoded = BoundCiDiagnosticUnit::decode_snapshot(Some(&original));
        let original = decoded.as_bound().is_none().then_some(original);
        Ok(Self { decoded, original })
    }
}

/// Run identity and freshness evidence common to snapshot rows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiRunSummary {
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub run_id: CiEvidenceField<CiEvidenceId>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub workflow: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub title: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub status: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub conclusion: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub event: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub url: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub created_at: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub updated_at: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub head_branch: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ref_kind: Option<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub pr_number: CiEvidenceField<u64>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub pr_url: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub event_reported_head_sha: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub current_ref_head_sha: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_checkout_shas: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub investigated: Option<bool>,
}

/// A CI run or job finding in a collected or replayed snapshot.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiFailureRow {
    /// Original compact bytes for the content-addressed branch receipt.
    /// Set only when reading current or branch failures from a snapshot.
    #[serde(skip)]
    pub receipt_json: Option<Arc<str>>,
    #[serde(flatten)]
    pub run: CiRunSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_past_window: Option<CiPendingWindow>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub job_id: CiEvidenceField<CiEvidenceId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_jobs: Option<Vec<CiFailedJob>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reproduced_on: Option<CiReproducedRun>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_job_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_source_complete: Option<bool>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub diagnostic_unit: CiEvidenceField<CiSnapshotDiagnostic>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_excerpt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_total_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_returned_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_source_jobs: Option<Vec<CiLogJob>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout_evidence: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout_evidence_scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout_evidence_complete: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout_evidence_scanned_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout_evidence_source_truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout_evidence_display_truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout_identity: Option<CiCheckoutIdentity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancellation_annotation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inconclusive_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub pr_state: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<CiSupersedingRun>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consecutive_sweeps: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_gaps: Option<Vec<CiEvidenceError>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reported_head_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failing_step: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compiler_cause_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_compiler_set: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failing_test: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_test: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_names: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failing_tests: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_tests: Option<Vec<String>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl CiFailureRow {
    pub fn is_inconclusive_cancellation(&self) -> bool {
        self.evidence_state.as_deref() == Some("inconclusive")
            || match self.failed_jobs.as_deref() {
                Some(jobs) if !jobs.is_empty() => {
                    jobs.iter().all(CiFailedJob::is_inconclusive_cancellation)
                }
                _ => {
                    self.run.conclusion.as_deref() == Some("cancelled")
                        && self.run.investigated == Some(true)
                }
            }
    }
}

/// The supplying job and its failed steps.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiFailedJob {
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub job_id: CiEvidenceField<CiEvidenceId>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub name: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub status: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub conclusion: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub url: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_steps: Option<Vec<CiFailedStep>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runner_labels: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concurrency_cancellation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancellation_annotations_error: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl CiFailedJob {
    pub fn is_inconclusive_cancellation(&self) -> bool {
        self.conclusion.as_deref() == Some("cancelled")
            && (self.failed_steps.as_ref().is_none_or(Vec::is_empty)
                || self.concurrency_cancellation.is_some())
    }
}

/// A failed step in a supplying job.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiFailedStep {
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub number: CiEvidenceField<u64>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub name: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub status: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub conclusion: CiEvidenceField<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The job whose own log supplied fallback evidence.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiLogJob {
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub job_id: CiEvidenceField<CiEvidenceId>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub name: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub status: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub conclusion: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub url: CiEvidenceField<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The observed checkout and the source of that observation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiCheckoutIdentity {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_shas: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance: Option<CiCheckoutProvenance>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Job and scan metadata binding an observed checkout to runner logs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiCheckoutProvenance {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub job_id: CiEvidenceField<CiEvidenceId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_via: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jobs: Option<Vec<CiLogJob>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub complete: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scanned_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_truncated: Option<bool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The newer run that displaced a stale finding.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiSupersedingRun {
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub run_id: CiEvidenceField<CiEvidenceId>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub url: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub created_at: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub status: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub conclusion: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub event: CiEvidenceField<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The in-flight descendant that could supersede a failure.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiPendingRun {
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub run_id: CiEvidenceField<CiEvidenceId>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub url: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub created_at: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub status: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub event: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reported_head_sha: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A hold that expired while the descendant was still in flight.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiPendingWindow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_on: Option<CiPendingRun>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub pending_since: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_minutes: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// An earlier completed run with the same failing job and diagnostic.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiReproducedRun {
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub run_id: CiEvidenceField<CiEvidenceId>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub url: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub created_at: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub conclusion: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_reported_head_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared_cause: Option<CiSharedCause>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_on: Option<CiPendingRun>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The diagnostic shared by the current and previous failed jobs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiSharedCause {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub normalized_error_signature: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A run or job held while a newer descendant is in flight.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiPendingFailure {
    #[serde(flatten)]
    pub run: CiRunSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_on: Option<CiPendingRun>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub pending_since: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_minutes: Option<u64>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub job_id: CiEvidenceField<CiEvidenceId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_jobs: Option<Vec<CiFailedJob>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_ids: Option<Vec<CiEvidenceField<CiEvidenceId>>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
