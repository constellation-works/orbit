//! Handlers for the task write verbs, `add` and `update`, and for the
//! artifact put that shares the update write.
//!
//! The tool entry has already checked the input against the verb's spec, so
//! these read canonical field names only. A request the CLI built carries a
//! [`TASK_CLI_OPTIONS_PARAM`] object holding the CLI-only options; it selects
//! the operator command's semantics (its screening, `--approve`, `--force`),
//! which no MCP request can reach.

mod add_update;
mod artifact_param;
mod response;

pub(super) use add_update::{TaskWriteOutput, add, update};
pub(super) use artifact_param::{
    artifact_put, task_update_params_from_input, write_response_fields,
};
pub use response::TaskWriteMetadata;
pub(super) use response::insert_delivery_attention;
pub(crate) use response::{
    DashboardPageReads, TaskWriteResponsePolicy, active_task_triage_map,
    job_run_is_locally_navigable, link_pull_requests, mark_readiness_preparing,
    screened_task_write_response_json, summary_status_transitions,
    task_detail_with_dashboard_extras, task_write_response_from_tool_answer,
    task_write_response_json, tasks_in_pilot_preparation,
};
pub(crate) use response::{
    TaskFieldProjection, task_fields_response_json_projected_hydrated, task_reference_status_index,
};

#[cfg(feature = "test-support")]
pub use artifact_param::with_artifact_put_after_write_hook;
