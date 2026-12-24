//! Routing for the engine's private VCS operations.

use orbit_common::{EnvSnapshot, NotFoundKind, OrbitError};
use serde_json::Value;

use super::EngineHost;
use crate::app::run::{get_job_run_state_backend, terminal_run_error};
use crate::app::task::audited_private_vcs_merge;

impl EngineHost<'_> {
    pub(in crate::adapter::engine_host) fn forge_store(&self) -> &crate::runtime::Stored {
        self.runtime.stored()
    }

    /// Recheck publication authority before admitting a writer and each time
    /// the retry policy is about to send a push.
    pub(in crate::adapter::engine_host) fn authorize_git_push(
        &self,
        requested: Option<&str>,
    ) -> Result<&EnvSnapshot, OrbitError> {
        self.authorize_vcs_write("git_push", requested)?;
        Ok(self.runtime.base().env())
    }

    /// The batch owner can differ from the executing target on a resumed run.
    /// Check the host binding even when an operation carries no explicit run ID.
    pub(in crate::adapter::engine_host) fn authorize_vcs_write(
        &self,
        operation: &str,
        requested: Option<&str>,
    ) -> Result<(), OrbitError> {
        let run_id = self
            .bound_run_id()
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| {
                OrbitError::JobValidation(format!("{operation} requires a bound job run"))
            })?;
        if requested.is_some_and(|requested| requested != run_id) {
            return Err(OrbitError::JobValidation(format!(
                "{operation} request does not match the bound job run"
            )));
        }
        // The private transport fences terminal runs, but permits missing rows
        // for legacy callers. A scoped write requires the bound row to exist.
        let state = get_job_run_state_backend(self.runtime.stored(), run_id)?
            .ok_or_else(|| OrbitError::not_found(NotFoundKind::JobRun, run_id.to_owned()))?;
        if state.is_terminal() {
            return Err(terminal_run_error(run_id, state));
        }
        Ok(())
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
        if !host.has_owner_checkout() {
            return Err(OrbitError::JobValidation(
                "PR merge requires an owner merger".into(),
            ));
        }
        return audited_private_vcs_merge(runtime.stored(), runtime.base().env(), &input);
    }
    orbit_engine::run_private_vcs_operation(runtime.base().env(), operation, &input)
}
