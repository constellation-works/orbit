//! Routing for the engine's private VCS operations.

use orbit_common::OrbitError;
use orbit_engine::pr;
use serde_json::Value;

use super::EngineHost;
use crate::app::task::audited_private_vcs_merge;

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
