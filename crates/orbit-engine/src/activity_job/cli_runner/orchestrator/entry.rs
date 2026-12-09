//! Public entry point for CLI backend dispatch.

use orbit_types::workflow::activity_job::AgentLoopSpec;
use serde_json::Value;
use std::sync::Arc;

use super::continuation::run_cli_backend_for_step;
use super::dispatch::CliDispatchContext;
use crate::activity_job::audit_writer::V2AuditWriter;
use crate::activity_job::dispatcher::{DispatchError, DispatchOutcome};
use crate::context::RuntimeHost;

pub fn run_cli_backend(
    host: &dyn RuntimeHost,
    spec: &AgentLoopSpec,
    activity_name: &str,
    run_id: &str,
    audit: Arc<V2AuditWriter>,
    input: &Value,
    fs_profile: Option<&str>,
) -> Result<DispatchOutcome, DispatchError> {
    run_cli_backend_for_step(
        CliDispatchContext {
            host,
            spec,
            step_id: activity_name,
            activity_name,
            run_id,
            audit: &audit,
            input,
            fs_profile,
        },
        None,
    )
}
