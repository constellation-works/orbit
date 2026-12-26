//! `orbit job run <yaml-path>` — schemaVersion 2 job entrypoint.
//!
//! Reads the YAML, routes through the two-pass loader, and dispatches via the
//! Phase 3 DAG executor.
//! orbit-core never names orbit-agent types — transport/session construction
//! lives below the boundary in `orbit_engine::job_executor`.

mod entry;
mod finalize;

pub use entry::V2JobRunResult;
pub(in crate::app::run) use entry::execute_started_job;
pub use entry::{replay_job_run_with_claim, submit_replay_run};
#[cfg(test)]
pub(in crate::app::run) use finalize::record_delivered_worktree_cleanup;
pub(in crate::app::run) use finalize::seeded_resume_state;
pub(crate) use finalize::{V2RunFinalizationOptions, audit_terminal_outcome};
pub(crate) use finalize::{finalize_v2_pipeline_run, seed_v2_pipeline_run};

#[cfg(feature = "test-support")]
pub use entry::{replay_job_run, run_job_v2_from_yaml};
