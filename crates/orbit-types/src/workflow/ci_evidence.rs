//! CI evidence snapshot wire contracts, including [`CiEvidenceSnapshot`],
//! [`CiFailureRow`], retryable error entries
//! (`retryable_errors[]` / deferred `reasons[]`) and the job- and step-bound
//! `diagnostic_unit` carried on current failure rows, and the one rule that
//! classifies a cancelled job or run as inconclusive evidence
//! ([`is_inconclusive_cancellation`]), shared by collection and filing.
//!
//! Collection (`collect_ci_evidence`) writes these entries and the CI-failure
//! sweep's filing step reads them back. Enums serialize to their wire literals:
//! most are snake_case (`repo_view`), and `CiErrorOperation::TaskAdd` is the
//! dotted `orbit.task.add`. Unknown enum literals are kept verbatim through
//! each enum's `Other` variant. This guarantee applies to those strings; filing
//! normalizes the surrounding row before it writes deferred reasons.
//! `gap` is additive and omitted when absent. Key order is part of the persisted
//! bytes and differs by writer, so keep each form as listed:
//!
//! - Typed serializer ([`CiRetryableError::to_json`]): `stage`, `operation`,
//!   `run_id`, `job_id`, `retryable`, `message`, `gap`. `run_id` and `job_id`
//!   are written when `with_run_id` or `with_job_id` set them (`null` for a
//!   `None`) and omitted otherwise, as a bare `new(..).to_json()` in
//!   `escalation.rs` omits them.
//! - Filed `reasons[]`: every reason goes through the typed serializer, so it
//!   takes that order even when the collector wrote another. The filer's
//!   `normalize_retryable_error` (`sweep_filing/ci_failure/evidence.rs`)
//!   rebuilds each snapshot entry first, with both `run_id` and `job_id`
//!   present (`null` when missing or null). In particular, a collected
//!   run-level row omits `job_id`, while its filed reason writes `job_id: null`.
//! - Collected run-level rows (`collect.rs`, `refs.rs`, and `investigate.rs`
//!   outside its per-job loop): `stage`, `operation`, `run_id`, `retryable`,
//!   `message`, then `gap` when set. `run_id` is always present, `null` when
//!   the failure had none. There is no `job_id` key.
//! - Collected job rows (the per-job loop in `investigate.rs`): `stage`,
//!   `operation`, `run_id`, `retryable`, `message`, then `job_id` appended
//!   last, after `message`. `job_id` is always present, copied from the failed
//!   job (`null` when it has none). The append keeps insertion order because
//!   the workspace enables `serde_json`'s `preserve_order` feature.
//! - Bound diagnostic units ([`BoundCiDiagnosticUnit::to_json`]):
//!   - `runner_command`: `kind`, `complete`, `text`, `returned_bytes` (when
//!     present), `step_attribution` (when present), `job_id`, `step`.
//!   - `runner_failure_regions`: `kind`, `complete`, `command_complete`,
//!     `selection_complete`, `text`, `returned_bytes`, `command_bytes`,
//!     `retained_source_bytes`, `omitted_bytes`,
//!     `assertion_payload_omitted_bytes`, `failure_anchor_count`,
//!     `byte_ranges` (when present), `step_attribution` (when present),
//!     `job_id`, `step`.

mod row;
mod snapshot;

use serde::de::Deserializer;
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub use row::*;
pub use snapshot::*;

/// Defines a string-backed enum that preserves unknown wire literals in its
/// `Other` variant.
macro_rules! literal_enum {
    (
        $(#[$meta:meta])*
        $name:ident { $($(#[$variant_meta:meta])* $variant:ident => $literal:literal,)+ }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$variant_meta])* $variant,)+
            /// A literal this build does not know, kept verbatim.
            Other(String),
        }

        impl $name {
            /// The wire literal.
            #[must_use]
            pub fn as_str(&self) -> &str {
                match self {
                    $(Self::$variant => $literal,)+
                    Self::Other(text) => text,
                }
            }
        }

        impl From<&str> for $name {
            fn from(text: &str) -> Self {
                match text {
                    $($literal => Self::$variant,)+
                    other => Self::Other(other.to_string()),
                }
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = String::deserialize(deserializer)?;
                Ok(Self::from(text.as_str()))
            }
        }
    };
}

/// The message collectors before [`CiErrorGap`] wrote for
/// [`CiErrorGap::NoFailedJobs`]; read only by the legacy reader.
// compat-until: 2026-12-28 (e167b2783777, ORB-30149)
const LEGACY_NO_FAILED_JOBS_MESSAGE: &str = "failed run returned no failed jobs";

/// Byte cap on a complete bound `runner_command` diagnostic unit.
pub const MAX_BOUND_RUNNER_COMMAND_BYTES: usize = 262_144;

/// Byte cap on a bound `runner_failure_regions` selection.
pub const MAX_BOUND_FAILURE_REGIONS_BYTES: usize = 65_536;

/// Where collection records a job's concurrency-cancellation annotation.
pub const CONCURRENCY_CANCELLATION_FIELD: &str = "concurrency_cancellation";

const RUNNER_COMMAND_KIND: &str = "runner_command";

const RUNNER_FAILURE_REGIONS_KIND: &str = "runner_failure_regions";

const OUTPUT_BLOCK_CUT_MARKER: &str = "[... output block cut;";

literal_enum! {
    /// The sweep phase that hit the gap.
    CiErrorStage {
        /// Repository, run, branch-head or pull-request listing.
        Discovery => "discovery",
        /// A gap collection recorded without naming a phase; the filing
        /// reader's default for an entry with no `stage`.
        Collection => "collection",
        /// Reading one run's view, logs or checkout evidence.
        Investigation => "investigation",
        /// Binding a finding to the identity filing needs.
        Registration => "registration",
    }
}

literal_enum! {
    /// The read or check that left the gap.
    CiErrorOperation {
        /// The repository view.
        RepoView => "repo_view",
        /// The repository-wide workflow-run listing.
        RunList => "run_list",
        /// The open pull-request listing.
        PrList => "pr_list",
        /// A candidate branch's head on origin.
        RemoteBranchHead => "remote_branch_head",
        /// The retired-ref probe budget ran out.
        RetiredRefBudget => "retired_ref_budget",
        /// Closed pull requests for a branch could not be listed.
        ClosedPullRequestHead => "closed_pull_request_head",
        /// Closed pull requests for a branch were listed at the cap.
        ClosedPullRequestHeadPageTruncated => "closed_pull_request_head_page_truncated",
        /// Open pull requests for a branch could not be listed.
        OpenPullRequestHead => "open_pull_request_head",
        /// Open pull requests for a branch were listed at the cap.
        OpenPullRequestHeadPageTruncated => "open_pull_request_head_page_truncated",
        /// A current failure has no numeric run id.
        RunIdentity => "run_identity",
        /// The investigation budget ran out before this run.
        InvestigationBudget => "investigation_budget",
        /// The run's view. See [`CiErrorGap::NoFailedJobs`].
        RunView => "run_view",
        /// The job-log read budget ran out before this job.
        JobLogBudget => "job_log_budget",
        /// A failed job has no numeric job id.
        JobIdentity => "job_identity",
        /// The failed-step log belongs to another job.
        LogJobIdentity => "log_job_identity",
        /// The job log or its display is incomplete.
        JobLogTruncated => "job_log_truncated",
        /// The failed-step log read.
        RunLogs => "run_logs",
        /// The all-steps log read for checkout evidence.
        RunLogsAll => "run_logs_all",
        /// No actual checkout SHA was found, or the scan hit its limit.
        CheckoutEvidence => "checkout_evidence",
        /// The checkout-log read budget ran out.
        CheckoutEvidenceBudget => "checkout_evidence_budget",
        /// The checkout log belongs to another job.
        CheckoutJobIdentity => "checkout_job_identity",
        /// Filing could not bind evidence to the named job.
        JobEvidenceIdentity => "job_evidence_identity",
        /// A current failure was never fully investigated.
        CurrentFailureNotInvestigated => "current_failure_not_investigated",
        /// The task a branch names could not be read.
        TaskBranchOwner => "task_branch_owner",
        /// A dependency-only job waits on a job whose log is missing.
        DependencyLogPending => "dependency_log_pending",
        /// The evidence-incomplete owner lookup.
        FindEvidenceIncompleteOwner => "find_evidence_incomplete_owner",
        /// Filing a task.
        TaskAdd => "orbit.task.add",
        /// The filing reader's default for an entry with no operation.
        Unknown => "unknown",
    }
}

literal_enum! {
    /// A typed condition the producer sets beside `operation`, for a gap the
    /// reader must recognise without reading `message`.
    CiErrorGap {
        /// A completed failed run's view listed no failed jobs.
        NoFailedJobs => "no_failed_jobs",
    }
}

/// One retryable CI evidence gap.
///
/// `run_id` and `job_id` keep the snapshot's JSON value: collection writes a
/// numeric run id, version-1 snapshots a string one. `None` omits the key;
/// `Some(Value::Null)` writes `null`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CiRetryableError {
    /// The sweep phase.
    pub stage: CiErrorStage,
    /// The read or check.
    pub operation: CiErrorOperation,
    /// The run the gap is about.
    #[serde(default, deserialize_with = "present")]
    pub run_id: Option<Value>,
    /// The job the gap is about.
    #[serde(default, deserialize_with = "present")]
    pub job_id: Option<Value>,
    /// Whether a later sweep may close the gap.
    pub retryable: bool,
    /// Redacted, bounded detail for operators.
    pub message: String,
    /// The typed condition, when the producer sets one.
    #[serde(default)]
    pub gap: Option<CiErrorGap>,
}

impl CiRetryableError {
    /// A retryable gap with no run or job.
    #[must_use]
    pub fn new(
        stage: CiErrorStage,
        operation: CiErrorOperation,
        message: impl Into<String>,
    ) -> Self {
        Self {
            stage,
            operation,
            run_id: None,
            job_id: None,
            retryable: true,
            message: message.into(),
            gap: None,
        }
    }

    /// Name the run, writing `null` when `run_id` is `None`.
    #[must_use]
    pub fn with_run_id(mut self, run_id: Option<&Value>) -> Self {
        self.run_id = Some(run_id.cloned().unwrap_or(Value::Null));
        self
    }

    /// Name the job, writing `null` when `job_id` is `None`.
    #[must_use]
    pub fn with_job_id(mut self, job_id: Option<&Value>) -> Self {
        self.job_id = Some(job_id.cloned().unwrap_or(Value::Null));
        self
    }

    /// Set the typed condition.
    #[must_use]
    pub fn with_gap(mut self, gap: CiErrorGap) -> Self {
        self.gap = Some(gap);
        self
    }

    /// The job id when it is a number.
    #[must_use]
    pub fn job_id_u64(&self) -> Option<u64> {
        self.job_id.as_ref().and_then(Value::as_u64)
    }

    /// Whether the entry names a run (a non-null `run_id`).
    #[must_use]
    pub fn names_run(&self) -> bool {
        self.run_id.as_ref().is_some_and(|run_id| !run_id.is_null())
    }

    /// Whether this is the `run_view` registration gap for a completed failed
    /// run whose view listed no failed jobs.
    #[must_use]
    pub fn is_no_failed_jobs(&self) -> bool {
        if self.stage != CiErrorStage::Registration || self.operation != CiErrorOperation::RunView {
            return false;
        }
        match &self.gap {
            Some(gap) => *gap == CiErrorGap::NoFailedJobs,
            None => self.legacy_no_failed_jobs(),
        }
    }

    /// The entry as a JSON object, keys in wire order.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut entry = Map::new();
        entry.insert("stage".into(), Value::from(self.stage.as_str()));
        entry.insert("operation".into(), Value::from(self.operation.as_str()));
        if let Some(run_id) = &self.run_id {
            entry.insert("run_id".into(), run_id.clone());
        }
        if let Some(job_id) = &self.job_id {
            entry.insert("job_id".into(), job_id.clone());
        }
        entry.insert("retryable".into(), Value::Bool(self.retryable));
        entry.insert("message".into(), Value::from(self.message.as_str()));
        if let Some(gap) = &self.gap {
            entry.insert("gap".into(), Value::from(gap.as_str()));
        }
        Value::Object(entry)
    }

    /// Legacy reader: a snapshot collected before [`CiErrorGap`] existed
    /// carries the condition only in its message.
    fn legacy_no_failed_jobs(&self) -> bool {
        self.message == LEGACY_NO_FAILED_JOBS_MESSAGE
    }
}

impl Serialize for CiRetryableError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(serializer)
    }
}

literal_enum! {
    /// How collection attributed the bound diagnostic's log lines to the
    /// job's failed step.
    CiStepAttribution {
        /// Every line carried `gh`'s unattributed step label (`UNKNOWN STEP`).
        Unattributed => "unattributed",
    }
}

/// One retained original-source byte range in a `runner_failure_regions` unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiFailureRegionByteRange {
    /// Zero-based byte offset in the pre-redaction source log.
    pub start_byte: u64,
    /// End-exclusive byte offset in the pre-redaction source log.
    pub end_byte: u64,
    /// Original source bytes retained from this range.
    pub retained_source_bytes: u64,
    /// Original source bytes omitted from this range.
    pub omitted_bytes: u64,
}

impl CiFailureRegionByteRange {
    /// The byte range as a JSON object in wire key order.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut entry = Map::new();
        entry.insert("start_byte".into(), Value::from(self.start_byte));
        entry.insert("end_byte".into(), Value::from(self.end_byte));
        entry.insert(
            "retained_source_bytes".into(),
            Value::from(self.retained_source_bytes),
        );
        entry.insert("omitted_bytes".into(), Value::from(self.omitted_bytes));
        Value::Object(entry)
    }
}

/// A complete runner command (`kind: "runner_command"`, `complete: true`)
/// bound to one failed job and one failed step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundCiRunnerCommand {
    /// Bound numeric job ID.
    pub job_id: u64,
    /// Bound failed step name.
    pub step: String,
    /// ANSI-stripped command text (non-empty, at most [`MAX_BOUND_RUNNER_COMMAND_BYTES`]).
    pub text: String,
    /// Byte length written at collection. `None` only when decoded from a
    /// snapshot that omitted `returned_bytes`.
    pub returned_bytes: Option<u64>,
    /// Optional step-attribution marker (omitted when named or raw fallback).
    pub step_attribution: Option<CiStepAttribution>,
}

/// Retained failure regions (`kind: "runner_failure_regions"`,
/// `complete: false`, `command_complete: true`, `selection_complete: true`)
/// bound to one failed job and one failed step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundCiFailureRegions {
    /// Bound numeric job ID.
    pub job_id: u64,
    /// Bound failed step name.
    pub step: String,
    /// Selected failure-region text (non-empty, at most [`MAX_BOUND_FAILURE_REGIONS_BYTES`]).
    pub text: String,
    /// Byte length of `text` (`returned_bytes == text.len()`).
    pub returned_bytes: u64,
    /// Total scanned command bytes (`retained_source_bytes + omitted_bytes`).
    pub command_bytes: u64,
    /// Source bytes retained (`> 0`).
    pub retained_source_bytes: u64,
    /// Source bytes omitted (`> 0`).
    pub omitted_bytes: u64,
    /// Assertion payload bytes omitted (`<= omitted_bytes`).
    pub assertion_payload_omitted_bytes: u64,
    /// Count of recognized failure anchors (`> 0`).
    pub failure_anchor_count: u64,
    /// Original pre-redaction byte ranges when supplied by nextest region extraction.
    pub byte_ranges: Option<Vec<CiFailureRegionByteRange>>,
    /// Optional step-attribution marker (omitted when named or raw fallback).
    pub step_attribution: Option<CiStepAttribution>,
}

impl BoundCiFailureRegions {
    /// Whether any retained output block was cut short of its end.
    #[must_use]
    pub fn has_cut_block(&self) -> bool {
        self.text.contains(OUTPUT_BLOCK_CUT_MARKER)
    }
}

/// A CI log diagnostic bound to one failed job and one failed step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundCiDiagnosticUnit {
    /// A complete runner command (`kind: "runner_command"`).
    RunnerCommand(BoundCiRunnerCommand),
    /// Retained failure regions from a completely scanned command
    /// (`kind: "runner_failure_regions"`).
    FailureRegions(BoundCiFailureRegions),
}

impl BoundCiDiagnosticUnit {
    /// Construct a bound complete runner-command diagnostic unit.
    ///
    /// Returns `None` when `step` or `text` is blank, or when `text` exceeds
    /// [`MAX_BOUND_RUNNER_COMMAND_BYTES`].
    #[must_use]
    pub fn runner_command(
        job_id: u64,
        step: impl Into<String>,
        text: impl Into<String>,
    ) -> Option<Self> {
        let step = step.into();
        let text = text.into();
        if step.trim().is_empty()
            || text.trim().is_empty()
            || text.len() > MAX_BOUND_RUNNER_COMMAND_BYTES
        {
            return None;
        }
        let returned_bytes = text.len() as u64;
        Some(Self::RunnerCommand(BoundCiRunnerCommand {
            job_id,
            step,
            text,
            returned_bytes: Some(returned_bytes),
            step_attribution: None,
        }))
    }

    /// Bind an unbound `failure_regions` JSON object from the log reader to
    /// one failed job and step, validating completeness and omission
    /// accounting.
    #[must_use]
    pub fn from_raw_failure_regions(
        raw: &Value,
        job_id: u64,
        step: impl Into<String>,
    ) -> Option<Self> {
        if !raw.is_object() {
            return None;
        }
        let parsed = WireRawFailureRegions::deserialize(raw).ok()?;
        let regions = parsed.regions.into_bound(job_id, step.into(), None).ok()?;
        Some(Self::FailureRegions(regions))
    }

    fn try_from_wire(value: &Value) -> Result<Self, &'static str> {
        if !value.is_object() {
            return Err("bound diagnostic unit must be a JSON object");
        }
        let parsed = WireBoundDiagnosticUnit::deserialize(value)
            .map_err(|_| "invalid bound diagnostic unit")?;
        match parsed {
            WireBoundDiagnosticUnit::RunnerCommand {
                complete,
                text,
                returned_bytes,
                step_attribution,
                job_id,
                step,
            } => {
                if !complete {
                    return Err("runner_command diagnostic unit must have complete=true");
                }
                if step.trim().is_empty() {
                    return Err("diagnostic unit step must be non-empty");
                }
                if text.trim().is_empty() || text.len() > MAX_BOUND_RUNNER_COMMAND_BYTES {
                    return Err("runner_command text must be non-empty and within 256 KiB");
                }
                Ok(Self::RunnerCommand(BoundCiRunnerCommand {
                    job_id,
                    step,
                    text,
                    returned_bytes,
                    step_attribution,
                }))
            }
            WireBoundDiagnosticUnit::RunnerFailureRegions {
                regions,
                step_attribution,
                job_id,
                step,
            } => regions
                .into_bound(job_id, step, step_attribution)
                .map(Self::FailureRegions),
        }
    }

    /// Decode a snapshot failure row's `diagnostic_unit` value once at filing
    /// intake, distinguishing absent units, valid bound units, malformed
    /// `runner_failure_regions`, and other invalid values.
    #[must_use]
    pub fn decode_snapshot(value: Option<&Value>) -> DecodedCiDiagnosticUnit {
        let Some(value) = value else {
            return DecodedCiDiagnosticUnit::Absent;
        };
        if value.is_null() {
            return DecodedCiDiagnosticUnit::Absent;
        }
        if !value.is_object() {
            return DecodedCiDiagnosticUnit::Invalid;
        }
        let is_regions = WireDiagnosticKindProbe::deserialize(value)
            .ok()
            .and_then(|probe| probe.unit_kind)
            .is_some();
        match Self::try_from_wire(value) {
            Ok(unit) => DecodedCiDiagnosticUnit::Bound(unit),
            Err(_) if is_regions => DecodedCiDiagnosticUnit::InvalidFailureRegions,
            Err(_) => DecodedCiDiagnosticUnit::Invalid,
        }
    }

    /// Record step attribution on this bound unit.
    #[must_use]
    pub fn with_step_attribution(mut self, attribution: CiStepAttribution) -> Self {
        match &mut self {
            Self::RunnerCommand(command) => command.step_attribution = Some(attribution),
            Self::FailureRegions(regions) => regions.step_attribution = Some(attribution),
        }
        self
    }

    /// Bound numeric job ID.
    #[must_use]
    pub fn job_id(&self) -> u64 {
        match self {
            Self::RunnerCommand(command) => command.job_id,
            Self::FailureRegions(regions) => regions.job_id,
        }
    }

    /// Bound failed step name.
    #[must_use]
    pub fn step(&self) -> &str {
        match self {
            Self::RunnerCommand(command) => &command.step,
            Self::FailureRegions(regions) => &regions.step,
        }
    }

    /// Selected diagnostic text.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::RunnerCommand(command) => &command.text,
            Self::FailureRegions(regions) => &regions.text,
        }
    }

    /// Recorded step attribution, when present.
    #[must_use]
    pub fn step_attribution(&self) -> Option<&CiStepAttribution> {
        match self {
            Self::RunnerCommand(command) => command.step_attribution.as_ref(),
            Self::FailureRegions(regions) => regions.step_attribution.as_ref(),
        }
    }

    /// Whether this diagnostic is bound to the exact job ID and step name.
    #[must_use]
    pub fn matches_binding(&self, job_id: u64, step: &str) -> bool {
        self.job_id() == job_id && self.step() == step
    }

    /// Borrow the failure-regions payload when this unit is
    /// [`Self::FailureRegions`].
    #[must_use]
    pub fn as_failure_regions(&self) -> Option<&BoundCiFailureRegions> {
        match self {
            Self::RunnerCommand(_) => None,
            Self::FailureRegions(regions) => Some(regions),
        }
    }

    /// The unit as a JSON object in wire key order.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut entry = Map::new();
        match self {
            Self::RunnerCommand(command) => {
                entry.insert("kind".into(), Value::from(RUNNER_COMMAND_KIND));
                entry.insert("complete".into(), Value::Bool(true));
                entry.insert("text".into(), Value::from(command.text.as_str()));
                if let Some(returned_bytes) = command.returned_bytes {
                    entry.insert("returned_bytes".into(), Value::from(returned_bytes));
                }
                if let Some(attribution) = &command.step_attribution {
                    entry.insert("step_attribution".into(), Value::from(attribution.as_str()));
                }
                entry.insert("job_id".into(), Value::from(command.job_id));
                entry.insert("step".into(), Value::from(command.step.as_str()));
            }
            Self::FailureRegions(regions) => {
                entry.insert("kind".into(), Value::from(RUNNER_FAILURE_REGIONS_KIND));
                entry.insert("complete".into(), Value::Bool(false));
                entry.insert("command_complete".into(), Value::Bool(true));
                entry.insert("selection_complete".into(), Value::Bool(true));
                entry.insert("text".into(), Value::from(regions.text.as_str()));
                entry.insert("returned_bytes".into(), Value::from(regions.returned_bytes));
                entry.insert("command_bytes".into(), Value::from(regions.command_bytes));
                entry.insert(
                    "retained_source_bytes".into(),
                    Value::from(regions.retained_source_bytes),
                );
                entry.insert("omitted_bytes".into(), Value::from(regions.omitted_bytes));
                entry.insert(
                    "assertion_payload_omitted_bytes".into(),
                    Value::from(regions.assertion_payload_omitted_bytes),
                );
                entry.insert(
                    "failure_anchor_count".into(),
                    Value::from(regions.failure_anchor_count),
                );
                if let Some(byte_ranges) = &regions.byte_ranges {
                    entry.insert(
                        "byte_ranges".into(),
                        Value::Array(
                            byte_ranges
                                .iter()
                                .map(CiFailureRegionByteRange::to_json)
                                .collect(),
                        ),
                    );
                }
                if let Some(attribution) = &regions.step_attribution {
                    entry.insert("step_attribution".into(), Value::from(attribution.as_str()));
                }
                entry.insert("job_id".into(), Value::from(regions.job_id));
                entry.insert("step".into(), Value::from(regions.step.as_str()));
            }
        }
        Value::Object(entry)
    }
}

impl Serialize for BoundCiDiagnosticUnit {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for BoundCiDiagnosticUnit {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Self::try_from_wire(&value).map_err(serde::de::Error::custom)
    }
}

/// Result of decoding one snapshot failure row's `diagnostic_unit` field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedCiDiagnosticUnit {
    /// Absent key or explicit `null` (legacy snapshots and runs where no unit
    /// was bound).
    Absent,
    /// A structurally valid, self-consistent bound diagnostic unit.
    Bound(BoundCiDiagnosticUnit),
    /// A `runner_failure_regions` payload that failed completeness, omission
    /// accounting, size, text, or binding-field validation.
    InvalidFailureRegions,
    /// Any other malformed or non-actionable `diagnostic_unit` value.
    Invalid,
}

impl DecodedCiDiagnosticUnit {
    /// The decoded bound unit, when valid.
    #[must_use]
    pub fn as_bound(&self) -> Option<&BoundCiDiagnosticUnit> {
        match self {
            Self::Bound(unit) => Some(unit),
            Self::Absent | Self::InvalidFailureRegions | Self::Invalid => None,
        }
    }

    /// Whether the snapshot carried a `runner_failure_regions` diagnostic unit
    /// (valid or malformed), so invalid regions cannot silently fall back to
    /// an untruncated display excerpt.
    #[must_use]
    pub fn is_failure_regions(&self) -> bool {
        matches!(
            self,
            Self::Bound(BoundCiDiagnosticUnit::FailureRegions(_)) | Self::InvalidFailureRegions
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireFailureRegionsTag {
    RunnerFailureRegions,
}

#[derive(Deserialize)]
struct WireDiagnosticKindProbe {
    #[serde(default, rename = "kind")]
    unit_kind: Option<WireFailureRegionsTag>,
}

#[derive(Deserialize)]
struct WireRawFailureRegions {
    #[serde(rename = "kind")]
    _unit_kind: WireFailureRegionsTag,
    #[serde(flatten)]
    regions: WireFailureRegionsFields,
}

#[derive(Deserialize)]
struct WireFailureRegionsFields {
    complete: bool,
    command_complete: bool,
    selection_complete: bool,
    text: String,
    returned_bytes: u64,
    command_bytes: u64,
    retained_source_bytes: u64,
    omitted_bytes: u64,
    assertion_payload_omitted_bytes: u64,
    failure_anchor_count: u64,
    #[serde(default)]
    byte_ranges: Option<Vec<CiFailureRegionByteRange>>,
}

impl WireFailureRegionsFields {
    fn into_bound(
        self,
        job_id: u64,
        step: String,
        step_attribution: Option<CiStepAttribution>,
    ) -> Result<BoundCiFailureRegions, &'static str> {
        if self.complete {
            return Err("failure regions must have complete=false");
        }
        if !self.command_complete || !self.selection_complete {
            return Err(
                "failure regions must have command_complete=true and selection_complete=true",
            );
        }
        if step.trim().is_empty() {
            return Err("diagnostic unit step must be non-empty");
        }
        if self.text.trim().is_empty() || self.text.len() > MAX_BOUND_FAILURE_REGIONS_BYTES {
            return Err("failure regions text must be non-empty and within 64 KiB");
        }
        if self.returned_bytes != self.text.len() as u64 {
            return Err("failure regions returned_bytes must match text length");
        }
        if self.retained_source_bytes == 0 || self.omitted_bytes == 0 {
            return Err("failure regions must retain and omit nonzero source bytes");
        }
        if self.retained_source_bytes.checked_add(self.omitted_bytes) != Some(self.command_bytes) {
            return Err("failure regions retained and omitted bytes must sum to command_bytes");
        }
        if self.assertion_payload_omitted_bytes > self.omitted_bytes {
            return Err("assertion_payload_omitted_bytes cannot exceed omitted_bytes");
        }
        if self.failure_anchor_count == 0 {
            return Err("failure regions must retain at least one failure anchor");
        }
        Ok(BoundCiFailureRegions {
            job_id,
            step,
            text: self.text,
            returned_bytes: self.returned_bytes,
            command_bytes: self.command_bytes,
            retained_source_bytes: self.retained_source_bytes,
            omitted_bytes: self.omitted_bytes,
            assertion_payload_omitted_bytes: self.assertion_payload_omitted_bytes,
            failure_anchor_count: self.failure_anchor_count,
            byte_ranges: self.byte_ranges,
            step_attribution,
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WireBoundDiagnosticUnit {
    RunnerCommand {
        complete: bool,
        text: String,
        #[serde(default)]
        returned_bytes: Option<u64>,
        #[serde(default)]
        step_attribution: Option<CiStepAttribution>,
        job_id: u64,
        step: String,
    },
    RunnerFailureRegions {
        #[serde(flatten)]
        regions: WireFailureRegionsFields,
        #[serde(default)]
        step_attribution: Option<CiStepAttribution>,
        job_id: u64,
        step: String,
    },
}

/// Keep an explicit `null` as `Some(Value::Null)`, distinct from an absent key.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// The concurrency-cancellation annotation collection attached to this job.
#[must_use]
pub fn job_concurrency_cancellation(job: &Value) -> Option<&str> {
    job.get(CONCURRENCY_CANCELLATION_FIELD)
        .and_then(Value::as_str)
}

/// A cancelled job with no failed step is not a repair target: GitHub often
/// reports `steps: []` and 404s the job log. Neither is a job a workflow
/// concurrency group cancelled for a newer run: its interrupted step reads as
/// failed and its log is often incomplete, but nothing in it failed. Either
/// way cancellation is still not a pass.
#[must_use]
pub fn job_is_inconclusive_cancellation(job: &Value) -> bool {
    job.get("conclusion").and_then(Value::as_str) == Some("cancelled")
        && (job
            .get("failed_steps")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
            || job_concurrency_cancellation(job).is_some())
}

/// Whether a failure row is inconclusive cancellation evidence: an explicit
/// `inconclusive` evidence state, or every listed job is an inconclusive
/// cancellation. With no listed jobs, only an investigated cancelled run
/// qualifies, since an unexpanded one might still hide failed steps.
#[must_use]
pub fn is_inconclusive_cancellation(failure: &Value) -> bool {
    if failure.get("evidence_state").and_then(Value::as_str) == Some("inconclusive") {
        return true;
    }
    match failure.get("failed_jobs").and_then(Value::as_array) {
        Some(jobs) if !jobs.is_empty() => jobs.iter().all(job_is_inconclusive_cancellation),
        Some(_) | None => {
            failure.get("conclusion").and_then(Value::as_str) == Some("cancelled")
                && failure.get("investigated").and_then(Value::as_bool) == Some(true)
        }
    }
}
