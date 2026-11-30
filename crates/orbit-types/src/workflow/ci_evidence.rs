//! One retryable gap in a CI evidence snapshot: an entry of
//! `retryable_errors[]`, or a `reasons[]` entry of a deferred failure.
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

use serde::de::Deserializer;
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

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
const LEGACY_NO_FAILED_JOBS_MESSAGE: &str = "failed run returned no failed jobs";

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

/// Keep an explicit `null` as `Some(Value::Null)`, distinct from an absent key.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}
