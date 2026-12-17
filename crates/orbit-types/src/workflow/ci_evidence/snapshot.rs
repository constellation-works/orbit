//! Snapshot shapes shared by collection, filing, and positive job resolution.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

use super::{
    CiErrorGap, CiErrorOperation, CiErrorStage, CiEvidenceField, CiEvidenceId, CiFailureRow,
    CiPendingFailure, CiRetryableError,
};

/// Latest CI evidence schema understood by collection and consumers.
pub const CI_EVIDENCE_SCHEMA_VERSION: u64 = 2;

/// A ref scanned in this sweep.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiEvidenceHead {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub current_head_sha: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub pr_number: CiEvidenceField<u64>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub pr_url: CiEvidenceField<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Whether the collector could query GitHub.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiEvidenceCapability {
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub available: CiEvidenceField<bool>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub authenticated: CiEvidenceField<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Repository identity and the provider’s default branch.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiEvidenceRepository {
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub name: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub full_name: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub default_branch: CiEvidenceField<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The GitHub rate limit that deferred collection.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiEvidenceRateLimit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_before_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset: Option<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub retry_after_seconds: CiEvidenceField<u64>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub reset_epoch_seconds: CiEvidenceField<u64>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub resource: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub principal: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A run timestamp whose provider spelling is retained in the persisted snapshot.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(transparent)]
pub struct CiEvidenceTimestamp {
    source: String,
    #[serde(skip)]
    utc: Option<chrono::DateTime<chrono::Utc>>,
}

impl CiEvidenceTimestamp {
    pub fn utc(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.utc
    }
}

impl From<String> for CiEvidenceTimestamp {
    fn from(source: String) -> Self {
        let utc = source.parse().ok();
        Self { source, utc }
    }
}

impl<'de> Deserialize<'de> for CiEvidenceTimestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::from)
    }
}

/// Positive job observations grouped by workflow on the integration branch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaseJobRuns {
    pub branch: String,
    pub tip: String,
    pub workflows: BTreeMap<String, Vec<PassingRun>>,
}

/// One completed run and the unambiguously passing jobs it observed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PassingRun {
    pub run_id: u64,
    pub url: Option<String>,
    pub created_at: Option<CiEvidenceTimestamp>,
    pub head_sha: Option<String>,
    pub passed_jobs: BTreeMap<String, String>,
}

/// A collected evidence gap, including fields from legacy query errors.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiEvidenceError {
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    #[serde(deserialize_with = "legacy_text_field")]
    pub stage: CiEvidenceField<CiErrorStage>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    #[serde(deserialize_with = "legacy_text_field")]
    pub operation: CiEvidenceField<CiErrorOperation>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub run_id: CiEvidenceField<Value>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub retryable: CiEvidenceField<bool>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    #[serde(deserialize_with = "legacy_text_field")]
    pub message: CiEvidenceField<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    #[serde(deserialize_with = "legacy_text_field")]
    pub gap: CiEvidenceField<CiErrorGap>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub job_id: CiEvidenceField<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persistent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub consecutive_sweeps: Option<u64>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub query: CiEvidenceField<Value>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub error: CiEvidenceField<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl CiEvidenceError {
    pub fn mark_persistent(&mut self, sweeps: u64) {
        self.retryable = Some(false).into();
        self.persistent = Some(true);
        self.consecutive_sweeps = Some(sweeps);
    }
}

impl From<CiRetryableError> for CiEvidenceError {
    fn from(error: CiRetryableError) -> Self {
        Self {
            stage: Some(error.stage).into(),
            operation: Some(error.operation).into(),
            run_id: Some(error.run_id.unwrap_or(Value::Null)).into(),
            retryable: Some(error.retryable).into(),
            message: Some(error.message).into(),
            gap: error
                .gap
                .map_or_else(CiEvidenceField::default, |gap| Some(gap).into()),
            ..Self::default()
        }
    }
}

/// Counts and identities from the collection partitions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiEvidenceSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped_runs: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_runs_discovered: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_run_ids: Option<Vec<CiEvidenceField<CiEvidenceId>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_failures: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_failure_run_ids: Option<Vec<CiEvidenceField<CiEvidenceId>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_failures: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_failure_run_ids: Option<Vec<CiEvidenceField<CiEvidenceId>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub investigated_failures: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub investigated_failure_run_ids: Option<Vec<CiEvidenceField<CiEvidenceId>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deferred_failures: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deferred_failure_run_ids: Option<Vec<CiEvidenceField<CiEvidenceId>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_supersession: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_supersession_run_ids: Option<Vec<CiEvidenceField<CiEvidenceId>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inconclusive: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inconclusive_run_ids: Option<Vec<CiEvidenceField<CiEvidenceId>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_cancellations: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inconclusive_job_ids: Option<Vec<CiEvidenceId>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retryable_errors: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persistent_retryable_errors: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persistently_incomplete_run_ids: Option<Vec<CiEvidenceField<CiEvidenceId>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landing_evidence_incomplete_run_ids: Option<Vec<CiEvidenceField<CiEvidenceId>>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Collection coverage, limits, and their effects on the sweep.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiEvidenceTruncation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refs_scanned: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runs_listed: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pull_requests_scanned: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_pull_requests: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_failures_discovered: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_failures_investigation_attempted: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_failures_investigated: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inconclusive: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_max_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_log_reads: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_job_log_reads: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout_log_reads: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_checkout_log_reads: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retired_refs: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_pull_request_refs: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancellation_annotation_reads: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_cancellation_annotation_reads: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unverified_refs: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_retired_ref_probes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub investigation_cursor: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_supersession_window_minutes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<Vec<String>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The persisted `ci_evidence` emitted by one CI collection.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CiEvidenceSnapshot {
    #[serde(default = "legacy_schema_version")]
    pub schema_version: u64,
    pub collected: bool,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    #[serde(deserialize_with = "decode_base_job_runs")]
    pub base_job_runs: CiEvidenceField<BaseJobRuns>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome_hint: Option<String>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub capability: CiEvidenceField<CiEvidenceCapability>,
    #[serde(skip_serializing_if = "CiEvidenceField::is_missing")]
    pub rate_limit: CiEvidenceField<CiEvidenceRateLimit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<CiEvidenceRepository>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heads: Option<Vec<CiEvidenceHead>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_runs: Option<Vec<CiFailureRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped_runs: Option<Vec<CiFailureRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "decode_receipt_rows")]
    pub current_failures: Option<Vec<CiFailureRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "decode_receipt_rows")]
    pub branch_failures: Option<Vec<CiFailureRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_or_superseded: Option<Vec<CiFailureRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_flight: Option<Vec<CiFailureRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deferred: Option<Vec<CiFailureRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_supersession: Option<Vec<CiPendingFailure>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inconclusive: Option<Vec<CiFailureRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "decode_error_list")]
    pub retryable_errors: Option<Vec<CiEvidenceError>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persistent_retryable_errors: Option<Vec<CiEvidenceError>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persistently_incomplete: Option<Vec<CiFailureRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landing_evidence_incomplete: Option<Vec<CiFailureRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<CiEvidenceSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncation: Option<CiEvidenceTruncation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collected_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "decode_error_list")]
    pub query_errors: Option<Vec<CiEvidenceError>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

// compat-until: 2027-01-09 (09e0514476, ORB-35375)
fn legacy_schema_version() -> u64 {
    1
}

// Base-job observations were parsed independently of filing. An unreadable
// observation still gives resolution no proof and leaves filing usable.
fn decode_base_job_runs<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<CiEvidenceField<BaseJobRuns>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(BaseJobRuns::deserialize(&value).ok().into())
}

fn decode_receipt_rows<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<CiFailureRow>>, D::Error> {
    let Some(rows) = Option::<Vec<Value>>::deserialize(deserializer)? else {
        return Ok(None);
    };
    rows.into_iter()
        .map(|value| {
            let mut row = CiFailureRow::deserialize(&value).map_err(serde::de::Error::custom)?;
            // Observation paths hash the compact row in its original key order.
            // Keep those bytes for the receipt, where they are emitted verbatim.
            row.receipt_json = Some(value.to_string().into());
            Ok(row)
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

fn legacy_text_field<'de, D, T>(deserializer: D) -> Result<CiEvidenceField<T>, D::Error>
where
    D: Deserializer<'de>,
    T: for<'a> From<&'a str>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(value.as_str().map(T::from).into())
}

fn decode_error_list<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<CiEvidenceError>>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(value.as_array().map(|errors| {
        errors
            .iter()
            .map(|error| {
                if error.is_object() {
                    CiEvidenceError::deserialize(error).unwrap_or_default()
                } else {
                    CiEvidenceError::default()
                }
            })
            .collect()
    }))
}
