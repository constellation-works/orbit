//! The worker side of a pipeline run, split by who owns which half.
//!
//! - `command` / `log` — how a worker process is launched and where its stdio
//!   lands.
//! - `supervisor` — the parent-side [`PipelineWorkerSupervisor`] that spawns a
//!   worker, watches its startup, and settles a run whose worker died.
//! - `exit` — how a worker process's exit is observed and written, and a late
//!   exit amended into reconciliation's diagnostic. The persisted record's
//!   format and its readers belong to `app/run/record` (`worker_exit`).
//!
//! What takes an [`OrbitRuntime`] here is the *child* process's own work:
//! executing the run it was handed (`execute`), its startup checks (`start`),
//! the diagnostics it records (`audit`) and the per-minute resource history
//! of its own scope on Linux, or its process tree on macOS (`usage`, keyed
//! by the `class_capture` captured at admission), plus thin delegations to
//! the supervisor for callers that
//! already hold a runtime.

mod audit;
mod class_capture;
pub(super) mod command;
mod cwd;
mod execute;
pub(super) mod exit;
pub(super) mod log;
pub(super) mod scope;
mod start;
pub(super) mod supervisor;
mod usage;

use std::sync::Arc;

use super::admission::pipeline_run_is_runnable;
use super::wait::PIPELINE_WAIT_MIN_POLL_SECONDS;
use super::*;
use crate::runtime::upgrade_handover;
use command::*;
use log::*;
use supervisor::{PipelineWorkerSupervisor, WorkerLaunchError};

pub use audit::read_pipeline_worker_log;
pub(crate) use audit::worker_resource_limit_evidence;
pub(crate) use class_capture::install_resource_class_admission;
pub use execute::execute_pipeline_run_worker;
pub(in crate::app::run::pipeline) use start::spawn_pipeline_worker;
pub(crate) use start::{finalize_pipeline_worker_startup_failure, spawn_claimed_leaf_worker};

#[cfg(test)]
mod tests;
