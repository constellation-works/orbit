//! Persistence contracts and storage composition for Orbit.
//!
//! File and SQLite drivers stay behind repositories and composition boundaries.

#![deny(clippy::print_stderr, clippy::print_stdout)]
// Existing persistence APIs lack caller-facing docs, so this crate opts out of `missing_docs`.
#![allow(missing_docs)]
// Unit tests use unwrap/expect for fixture setup; production call sites remain linted.
#![cfg_attr(test, allow(clippy::expect_used, clippy::unwrap_used))]
#![cfg_attr(
    not(any(test, feature = "test-support")),
    deny(clippy::disallowed_methods)
)]

mod boundary;
mod claim;
pub mod contract;
mod driver;
mod file_store;
pub(crate) mod json_schema;
pub mod migrate;
mod repository;
mod store;
mod task;

/// Operator-only SQLite and coordination-registry access. Ordinary consumers
/// should depend on [`contract`] and obtain implementations from composition.
pub mod maintenance {
    pub mod task_registry {
        pub use crate::contract::WorkspaceConfig;
        pub use crate::driver::file::workspace_binding::{
            read_workspace_config, read_workspace_config_optional, workspace_config_path,
            write_workspace_config,
        };
        pub use crate::repository::task_index::*;
    }

    pub use crate::driver::sqlite::host::ledger as migration;
}

pub mod skill_store {
    pub use crate::driver::file::skill_store::*;
    pub use crate::repository::skill::SkillRepository;
}

/// Live friction submission and identity backfill.
pub mod friction_submission {
    pub use crate::repository::friction::{
        add, add_or_reuse, add_or_reuse_with_key, backfill_friction_identities,
        next_friction_sequence, submit,
    };
}

/// Workspace configuration for friction tags.
pub mod friction_taxonomy {
    pub use crate::repository::friction::taxonomy::{
        ensure_default_tag_taxonomy, load_tag_taxonomy, load_tag_taxonomy_with_descriptions,
    };
}

/// Host-only recovery authority persistence (`authority.db`).
pub mod recovery_authority {
    pub use crate::driver::sqlite::authority::FILE_NAME;
    pub use crate::repository::recovery_authority::{
        AttemptCertificateRow, RecoveryAttemptRecord, RecoveryAuthorityReadOnly,
        RecoveryAuthorityStore, RecoveryAuthorityTx, RecoveryCertificateRecord,
    };
}

/// The operator's standing acts (`standing-acts.db`).
pub mod standing_act {
    pub use crate::driver::sqlite::standing_act::FILE_NAME;
    pub use crate::repository::standing_act::StandingActStore;
}

/// Hooks for tests in crates that depend on `orbit-store`, behind the
/// `test-support` feature. Enable it only from `[dev-dependencies]`.
#[cfg(feature = "test-support")]
pub mod test_support {
    use crate::driver::file::task_bundle;
    use crate::driver::file::task_bundle::bundle_io::{
        jsonl_append_fault, pending_drop_fault, pending_finish_checkpoint,
    };
    use crate::repository::job_run;
    use crate::repository::retention::RETENTION_PAYLOAD_SCANS;
    use crate::repository::task_bundle::{
        CANONICAL_BUNDLE_READS, LIGHTWEIGHT_BUNDLE_READS, LISTING_BUNDLE_READS,
    };

    pub use crate::boundary::task_write_hold_hook::with_task_commit_write_hold;
    pub use crate::claim::fallback_hook::with_repair_owner_fallback_elapsed;
    pub use crate::repository::recovery_authority::seed_legacy_authority_certificate;
    pub use crate::repository::task_bundle::lock_timeout_hook::with_task_commit_lock_timeout;
    pub use crate::store::before_write_hook::with_change_before_next_write;

    /// Snapshot of thread-local store diagnostic counters on one thread, used
    /// to carry worker-thread counts back to a calling thread.
    #[derive(Debug, Clone, Copy, Default)]
    pub struct DiagnosticCounters {
        canonical_bundle_reads: u64,
        lightweight_bundle_reads: u64,
        listing_bundle_reads: u64,
        job_run_full_step_reads: u64,
        job_run_rows_hydrated: u64,
        retention_payload_scans: u64,
    }

    impl DiagnosticCounters {
        /// Capture the current thread's diagnostic counters.
        pub fn capture() -> Self {
            Self {
                canonical_bundle_reads: canonical_bundle_reads(),
                lightweight_bundle_reads: lightweight_bundle_reads(),
                listing_bundle_reads: listing_bundle_reads(),
                job_run_full_step_reads: job_run_full_step_reads(),
                job_run_rows_hydrated: job_run_rows_hydrated(),
                retention_payload_scans: retention_payload_scans(),
            }
        }

        /// Compute the per-counter increment from `self` to `after`.
        pub fn delta_to(self, after: Self) -> Self {
            Self {
                canonical_bundle_reads: after
                    .canonical_bundle_reads
                    .saturating_sub(self.canonical_bundle_reads),
                lightweight_bundle_reads: after
                    .lightweight_bundle_reads
                    .saturating_sub(self.lightweight_bundle_reads),
                listing_bundle_reads: after
                    .listing_bundle_reads
                    .saturating_sub(self.listing_bundle_reads),
                job_run_full_step_reads: after
                    .job_run_full_step_reads
                    .saturating_sub(self.job_run_full_step_reads),
                job_run_rows_hydrated: after
                    .job_run_rows_hydrated
                    .saturating_sub(self.job_run_rows_hydrated),
                retention_payload_scans: after
                    .retention_payload_scans
                    .saturating_sub(self.retention_payload_scans),
            }
        }

        /// Add this counter snapshot onto the current thread's counters.
        pub fn apply(self) {
            fn add(cell: &std::cell::Cell<u64>, delta: u64) {
                if delta > 0 {
                    cell.set(cell.get().saturating_add(delta));
                }
            }
            CANONICAL_BUNDLE_READS.with(|cell| add(cell, self.canonical_bundle_reads));
            LIGHTWEIGHT_BUNDLE_READS.with(|cell| add(cell, self.lightweight_bundle_reads));
            LISTING_BUNDLE_READS.with(|cell| add(cell, self.listing_bundle_reads));
            job_run::add_job_run_diagnostic_deltas(
                self.job_run_full_step_reads,
                self.job_run_rows_hydrated,
            );
            RETENTION_PAYLOAD_SCANS.with(|cell| add(cell, self.retention_payload_scans));
        }
    }

    /// Target path used to lock a task bundle directory.
    pub fn bundle_lock_target(bundle_dir: &std::path::Path) -> std::path::PathBuf {
        task_bundle::bundle_lock_target(bundle_dir)
    }

    /// Canonical (artifact-hashing) task-bundle reads on this thread.
    pub fn canonical_bundle_reads() -> u64 {
        CANONICAL_BUNDLE_READS.with(std::cell::Cell::get)
    }

    /// Lightweight task-bundle reads on this thread, listing or by id.
    pub fn lightweight_bundle_reads() -> u64 {
        LIGHTWEIGHT_BUNDLE_READS.with(std::cell::Cell::get)
    }

    /// Listing-path task-bundle reads on this thread.
    pub fn listing_bundle_reads() -> u64 {
        LISTING_BUNDLE_READS.with(std::cell::Cell::get)
    }

    /// Full job-run step hydrations (`read_steps` / `read_steps_for_runs`) on
    /// this thread.
    pub fn job_run_full_step_reads() -> u64 {
        job_run::job_run_full_step_reads()
    }

    /// `JobRun` rows decoded on this thread.
    pub fn job_run_rows_hydrated() -> u64 {
        job_run::job_run_rows_hydrated()
    }

    /// Retention payload-measuring queries (size sums over a partition or
    /// the host store, page accounting by object) on this thread.
    pub fn retention_payload_scans() -> u64 {
        RETENTION_PAYLOAD_SCANS.with(std::cell::Cell::get)
    }

    /// Arm the next JSONL append targeting `path` to fail right after
    /// `repair_jsonl_tail`, optionally writing `partial_bytes` of the
    /// uncommitted replacement row first.
    pub fn fail_next_jsonl_append_after_repair(path: std::path::PathBuf, partial_bytes: usize) {
        jsonl_append_fault::set(path, partial_bytes);
    }

    /// Arm the next `PendingWriteGuard` drop on `bundle_dir` to skip abort
    /// recovery, simulating a process crash that leaves `.pending-write.yaml`
    /// on disk.
    pub fn abandon_next_pending_write(bundle_dir: std::path::PathBuf) {
        pending_drop_fault::set_abandon(bundle_dir);
    }

    /// Arm the next `PendingWriteGuard::finish` on `bundle_dir` to run `hook`.
    ///
    /// `finish` commits the write (a write that did not publish a changed
    /// envelope moves its journal's phase to committed), runs the hook, then
    /// stores the write's receipt and removes `.pending-write.yaml`. The hook
    /// therefore always sees the journal on disk.
    ///
    /// The arm is thread-local: only a `finish` on the calling thread can take
    /// it. The supplied `bundle_dir` is canonicalized when arming, falling back
    /// to its original path if canonicalization fails. The finishing guard's
    /// bundle directory is canonicalized independently, with the same fallback
    /// to its original path on failure. A finish matches when the resulting
    /// paths are equal; a finish for any other bundle leaves the arm in place.
    /// The first match takes the hook and runs it once. Arming again on the same
    /// thread replaces an arm that has not fired, dropping that hook unrun.
    ///
    /// A matching finish does not guarantee an envelope rewrite. `finish` also
    /// runs while `task.yaml` still holds its pre-image, on the no-publish
    /// branches of `write_task_history` and `update_task_document`. A hook that
    /// must observe the post-rename state has to check the envelope bytes
    /// itself.
    pub fn pause_next_pending_write_finish(
        bundle_dir: std::path::PathBuf,
        hook: impl FnOnce() + 'static,
    ) {
        pending_finish_checkpoint::set(bundle_dir, hook);
    }

    /// Run `operation` with the next initial-artifact blob write during task
    /// bundle creation failing once (optionally only when the artifact path
    /// equals `path`), before the bundle is published or registered.
    ///
    /// The arm is cleared when `operation` returns, including on panic.
    pub fn with_next_initial_artifact_write_failure<T>(
        path: Option<&str>,
        operation: impl FnOnce() -> T,
    ) -> T {
        use crate::driver::file::task_bundle::bundle_io::initial_artifact_write_fault;
        initial_artifact_write_fault::set(path.map(str::to_string));
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                initial_artifact_write_fault::clear();
            }
        }
        let _clear = Clear;
        operation()
    }
}

use chrono::{DateTime, Utc};

pub use boundary::TaskCommitBoundary;
pub use claim::{AdmissionCall, TaskCoordination, admission_refusal};
pub use contract::incident::{
    CauseBasis, DOCTOR_FINDINGS_MESSAGE_PREFIX, FailureClass, FailureIncident,
    FailureIncidentQuery, FailureIncidentReport, IncidentCause, IncidentEventRef,
    JOB_RUN_LIFECYCLE_LABEL, LIFECYCLE_DIAGNOSTIC_LABEL, PropagationLink,
};
pub(crate) use contract::{
    ActiveTaskReservation, ExpiredTaskReservation, ReleasedTaskReservation,
    TaskReservationCheckParams, TaskReservationCheckResult, TaskReservationListResult,
    TaskReservationOwnedConflictsParams, TaskReservationOwnedConflictsResult,
    TaskReservationRecord, TaskReservationReleaseByOwnerParams,
    TaskReservationReleaseByOwnerResult, TaskReservationReleaseParams,
    TaskReservationReleaseResult, TaskReservationReserveResult, TaskReservationScope,
    WorkspaceClaimAcquireParams, WorkspaceClaimAcquireResult, WorkspaceClaimCheckParams,
    WorkspaceClaimCheckResult, WorkspaceClaimHolder, WorkspaceClaimReleaseParams,
    WorkspaceClaimReleaseResult, WorkspaceClaimStatusResult,
};
pub use contract::{
    ActivityInvocationCount, ActivityInvocationMetrics, AuditEventFilter, AuditEventInsertParams,
    AuditToolAggregate, AuditToolModelAggregate, InvocationInsertParams, InvocationQuery,
    InvocationRecord, InvocationRunCoverage, JobRunOutcomeFact, JobRunStepParams,
    RegisteredTaskResolution, RoutineFireIntentParams, RoutineFireRecord, RoutineFireState,
    SessionLogAppendParams, SessionLogEntry, SessionLogKind, TaskArtifactUpdateParams,
    TaskCompletionByComplexity, TaskCreateParams, TaskDefectFiling, TaskInvocationMetrics,
    TaskLockConflict, TaskLockHolder, TaskReservationReleaseReason, TaskReservationReserveParams,
    TaskTerminalTransition, ToolInvocationMetrics, V2AuditEventFilter, V2AuditEventInsertParams,
    V2AuditEventRow,
};
pub use driver::file::auto_task::cursor_state_path;
pub use driver::file::executor_def_store::ExecutorDefDir;
pub use driver::file::policy_def_store::PolicyDefDirs;
pub use driver::file::session_log_store::SessionLogDir;
pub use driver::file::task_bundle::bundle_io::is_unpublished_stub;
pub use driver::file::workspace_binding::workspace_id_for_orbit_dir;
pub use driver::sqlite::commit_step::AuditStepScope;
pub use driver::sqlite::host::connection::Store;
pub(crate) use driver::sqlite::host::connection::StoreTx;
pub use file_store::{AutoTaskStore, FileSnapshot, FileStore, FileTx};
pub use repository::admission_load::AdmissionLoadRepository;
pub use repository::audit::{
    AuditCallKeyRepository, AuditEventRepository, AuditReservationRepository, AuditStepRepository,
    CallerReportRepository, V2AuditRepository,
};
pub use repository::auto_task::AutoTaskWriteRepository;
pub use repository::automation::AutomationRepository;
pub use repository::backlog_forecast::BacklogForecastRepository;
pub use repository::codebase_fact::{AgentFactRepository, CodebaseFactRepository};
pub use repository::condition::ConditionRepository;
pub use repository::drain_intent::DrainIntentRepository;
pub use repository::executor_def::{ExecutorDefDirStamp, ExecutorDefRepository};
pub use repository::experiment::{ExperimentAssignmentRepository, ExperimentRepository};
pub use repository::friction::FrictionRepository;
pub use repository::incident::IncidentRepository;
pub use repository::invocation::InvocationRepository;
pub use repository::job_run::JobRunRepository;
pub use repository::landed_diff::LandedDiffRepository;
pub use repository::local_pull::LocalPullRepository;
pub use repository::notice::NoticeRepository;
pub use repository::plugin::PluginRepository;
pub use repository::plugin_load_refusal::PluginLoadRefusalRepository;
pub use repository::policy_def::PolicyDefRepository;
pub use repository::provider_limit::ProviderLimitRepository;
pub use repository::reliability::ReliabilityRepository;
pub use repository::resource_usage::{
    ResourceUsageRepository, RunMemoryPressureRepository, WorkerResourceLimitRepository,
};
pub use repository::retention::{RetentionRepository, visit_blob_reference_text};
pub use repository::review::ReviewRepository;
pub use repository::script_grant::ScriptGrantRepository;
pub use repository::session_log::SessionLogRepository;
pub use repository::skill::SkillRepository;
pub use repository::tool::ToolRepository;
pub use store::{Snapshot, Tx};
pub use task::TaskV2Store;
pub use task::{
    CoordinatedWorkspaceBackends, TaskArtifactRepository, TaskDocumentRepository,
    TaskHistoryRepository, TaskReservationRepository, WorkspaceTaskBackends,
};

pub(crate) fn parse_timestamp(raw: &str) -> rusqlite::Result<DateTime<Utc>> {
    let parsed = DateTime::parse_from_rfc3339(raw)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    Ok(parsed.with_timezone(&Utc))
}

pub(crate) fn parse_timestamp_column(raw: &str, index: usize) -> rusqlite::Result<DateTime<Utc>> {
    parse_timestamp(raw).map_err(|error| match error {
        rusqlite::Error::ToSqlConversionFailure(source) => {
            rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, source)
        }
        other => other,
    })
}

pub(crate) fn now_string() -> String {
    Utc::now().to_rfc3339()
}

#[cfg(test)]
#[path = "../tests/store/support/git.rs"]
mod git_test_support;
