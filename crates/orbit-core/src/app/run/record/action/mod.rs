//! Cancellation, archive, delete, and run-state helpers for job runs.

mod audit;
mod cancel;
mod cascade;
mod state;

#[cfg(unix)]
use chrono::DateTime;
use chrono::Utc;
use orbit_common::observability::audit_id::audit_execution_id;
use orbit_common::{NotFoundKind, OrbitError};
#[cfg(unix)]
use orbit_store::Store;
#[cfg(unix)]
use orbit_store::contract::AuditEventFilter;
use orbit_store::contract::TaskReservationReleaseReason;
use orbit_store::contract::V2AuditEventInsertParams;
use orbit_types::record::OrbitEvent;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::activity_job::{
    AUDIT_ENVELOPE_SCHEMA_VERSION, V2AuditEnvelope, V2AuditEvent, V2AuditEventKind,
};
use orbit_types::workflow::{
    ChildCancellation, ChildCancellationPolicy, JobRun, JobRunState, PipelineState,
    RunCancellationProvenance, TaskCancellationPolicy,
};
use serde_json::Value;
use std::collections::HashMap;
#[cfg(unix)]
use std::collections::HashSet;

#[cfg(unix)]
use super::owner::{ProviderStop, stop_provider_process};
use super::owner::{signal_run_owner_confirmed, signal_run_owner_process};
use super::state_write::RunStateCreation;
#[cfg(test)]
use super::state_write::run_run_state_write_hook;
use super::types::{JobRunCancelOutcome, JobRunCancelResult};
use crate::app::run::{JobPullSettlementPort, log_best_effort};
use crate::runtime::Run;
use crate::runtime::Stored;
use audit::{record_cancellation_signal_acknowledgement, record_run_cancelled_audit};
use cancel::{CHILD_CASCADE_SOURCE, MAX_CHILD_CANCEL_CASCADE_DEPTH};
use cascade::settle_child_dispatches_on_cancel;
use state::mark_cancelled_pipeline_state;

pub(super) use audit::{
    persist_task_cancellation_policy, record_cancellation_completion, record_cancellation_request,
};
pub(in crate::app::run) use cancel::cancel_job_run_for_task_close;
#[cfg(unix)]
pub(super) use cancel::cancellation_is_settling;
pub(crate) use cancel::{
    CANCELLATION_COMPLETION_AUDIT, CANCELLATION_REQUEST_AUDIT, CANCELLATION_SIGNAL_AUDIT,
    cancel_job_run_with_context, cancel_job_run_with_reason_and_policy,
};
#[cfg(unix)]
pub(crate) use cancel::{CANCELLATION_WORKER_EXIT_AUDIT, active_cancellation_request};
pub(super) use cancel::{
    CancelChildSettlement, CancelSignal, CancellationRequest, TASK_CLOSE_CANCEL_SOURCE,
    cancel_job_run_cascading, cancel_job_run_with_reason_and_policy_and_signal, cancellation_note,
    cancellation_result, pull_settlements_after_cancel, record_cancelled_run,
    task_cancellation_policy,
};
pub use cancel::{archive_job_run, cancel_job_run, cancel_job_run_with_reason, delete_job_run};
pub use state::{read_run_state, read_run_states, read_run_states_exact, write_run_state};
pub(crate) use state::{read_run_state_json, read_run_state_jsons};
