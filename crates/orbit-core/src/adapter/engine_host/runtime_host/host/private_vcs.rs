//! Routing for the engine's private VCS operations.

use orbit_common::{NotFoundKind, OrbitError};
use orbit_engine::{RuntimeHostRunSettings, git, pr};
use serde_json::Value;
use std::path::Path;

use super::EngineHost;
use crate::app::run::{get_job_run_state_backend, terminal_run_error};
use crate::app::task::audited_private_vcs_merge;

impl git::Reader for EngineHost<'_> {
    fn revision(&self, workspace: &Path, reference: &str) -> Result<String, OrbitError> {
        git::LocalReader::for_run(&self.run_settings()).revision(workspace, reference)
    }

    fn status(&self, workspace: &Path) -> Result<Vec<u8>, OrbitError> {
        git::LocalReader::for_run(&self.run_settings()).status(workspace)
    }
}

impl EngineHost<'_> {
    pub(super) fn authorize_git_push(&self, requested: Option<&str>) -> Result<(), OrbitError> {
        let run_id = self
            .bound_run_id()
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| OrbitError::JobValidation("git_push requires a bound job run".into()))?;
        if requested.is_some_and(|requested| requested != run_id) {
            return Err(OrbitError::JobValidation(
                "git_push request does not match the bound job run".into(),
            ));
        }
        // The private transport fences terminal runs, but permits missing rows
        // for legacy callers. A scoped push also requires the bound row to exist.
        let state = get_job_run_state_backend(self.runtime.stored(), run_id)?
            .ok_or_else(|| OrbitError::not_found(NotFoundKind::JobRun, run_id.to_owned()))?;
        if state.is_terminal() {
            return Err(terminal_run_error(run_id, state));
        }
        Ok(())
    }
}

impl git::Writer for EngineHost<'_> {
    fn push(&self, request: git::Push<'_>) -> Result<git::PushResult, OrbitError> {
        self.authorize_git_push(request.run_id())?;
        git::HostWriter::new(self).push(request)
    }
}

impl pr::Reader for EngineHost<'_> {
    fn observe(&self, query: pr::StatusQuery<'_>) -> Result<pr::StatusAnswer, OrbitError> {
        pr::HostReader::new(self).observe(query)
    }
}

/// Run one private VCS operation. The engine's PR merge takes the audited
/// branch; every other operation runs the engine's private driver directly.
pub(super) fn run_private_vcs_operation(
    host: &EngineHost<'_>,
    operation: &str,
    input: Value,
) -> Result<Value, OrbitError> {
    if orbit_engine::is_mutating_private_vcs_operation(operation) {
        host.ensure_bound_run_not_terminal()?;
    }
    let runtime = host.runtime;
    // [ORB-26389] Every merge the engine requests leaves an audit row.
    if operation == orbit_engine::PRIVATE_VCS_PR_MERGE {
        return audited_private_vcs_merge(runtime.stored(), &input);
    }
    orbit_engine::run_private_vcs_operation(runtime.base().env(), operation, &input)
}
