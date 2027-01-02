//! Supervision of a detached pipeline worker process.
//!
//! A submitted run is executed by a child `orbit` process. Between spawning
//! that child and its exit, something on the parent side must watch it: record
//! when it claims the persisted run, reap it, and translate an exit that left
//! the run non-terminal into a diagnostic step, a terminal state, and an audit
//! row. That is one job, and [`PipelineWorkerSupervisor`] owns it.
//! Store-read faults keep the observer alive: it continues reaping the child
//! and retries until fresh run state permits ownership-safe exit settlement.
//! It never stops a worker merely because its persisted state is unreadable.
//!
//! The supervisor is built from the handles that work needs — the run and
//! audit stores, workspace paths, the session event log, the worker command
//! configuration, and a [`PipelineRunHost`] for the run-lifecycle decisions it
//! must not own — so its failure paths can be exercised against a store alone.
//! [`Run`] keeps its worker methods as thin delegations.

mod finalize;
mod hook;
mod host;
mod launch;
mod observe;

use chrono::DateTime;
use orbit_common::env_vars;
use orbit_config::ConfigRoots;
use orbit_store::Store;
use orbit_store::contract::{AuditEffect, AuditEffectReceipt};
use orbit_types::workflow::{OPERATOR_STOPPED_ERROR_CODE, WorkerStartupConfigFailure};
use std::sync::Arc;

use super::command::WorkerCommandConfig;
use super::exit::note_exit_after_reconciliation;
use super::*;
use crate::app::run::WORKER_TERMINATED_ERROR_CODE;
use crate::app::run::WorkerScopeCgroup;
#[cfg(unix)]
use crate::app::run::active_cancellation_request;
use crate::app::run::finalize_job_run_with_reservation_cleanup;
use crate::app::run::get_job_run_backend;
use crate::app::run::keep_rescue_candidate;
use crate::app::run::pipeline::wait::LocalWorkerObserver;
use crate::app::run::pipeline::wait::announce_worker_exit;
#[cfg(feature = "test-support")]
use crate::app::run::pipeline::wait::record_worker_exit;
#[cfg(feature = "test-support")]
use crate::app::run::pipeline::wait::record_worker_spawn;
use crate::app::run::provider_evidence_allows_orphan_finalization;
use crate::app::run::record::{
    WORKER_RESOURCE_LIMIT_ERROR_CODE, WORKER_STARTUP_CONFIG_INVALID_ERROR_CODE,
};
use crate::app::run::record_worker_reap;
use crate::app::run::show_job_run;
use crate::app::run::{PipelineAuditRow, SupervisedRuns, diagnostic_step, pipeline_audit};
use crate::app::run::{WORKER_CLAIM_AUDIT, WORKER_EXIT_AUDIT, WorkerExit};
use crate::runtime::Run;
use crate::runtime::event_bus::EventLog;

pub(crate) use host::{PipelineRunHost, WorkerLaunchError};
#[cfg(test)]
pub(super) use launch::handoff_worker;

#[cfg(feature = "test-support")]
pub(crate) use hook::worker_reap_hook;
#[cfg(all(feature = "test-support", target_os = "linux"))]
pub use hook::worker_scope_hook;

/// Owns one workspace's detached worker processes: spawning them, watching
/// startup, and terminalizing a run whose worker died.
///
/// Cloneable and `'static` because the startup observer runs on its own
/// thread: it outlives the spawning call and must carry its own handles.
#[derive(Clone)]
pub(crate) struct PipelineWorkerSupervisor {
    runs: Arc<dyn SupervisedRuns>,
    store: Store,
    paths: WorkspacePaths,
    event_log: EventLog,
    command: WorkerCommandConfig,
    host: Arc<dyn PipelineRunHost>,
}

impl PipelineWorkerSupervisor {
    pub(crate) fn new(
        runs: Arc<dyn SupervisedRuns>,
        store: Store,
        paths: WorkspacePaths,
        event_log: EventLog,
        command: WorkerCommandConfig,
        host: Arc<dyn PipelineRunHost>,
    ) -> Self {
        Self {
            runs,
            store,
            paths,
            event_log,
            command,
            host,
        }
    }

    /// The registered workspace every worker of this supervisor runs in, and
    /// the one named in its audit rows.
    fn workspace(&self) -> &Path {
        &self.paths.repo_root
    }
}
