//! Migration plans for v2 task-bundle YAML artifacts.
//!
//! Register a forward-only `add_step` for each artifact schema version change.
//! Bundle reads use `envelope_plan`; see ADR-008 for the framework constraints.

use orbit_common::migration::Plan;
use orbit_types::task::TASK_ARTIFACT_SCHEMA_VERSION;
use std::sync::OnceLock;

/// Migration plan for the `task.yaml` envelope (the top-level metadata
/// document in each bundle directory).
pub(crate) fn envelope_plan() -> &'static Plan {
    static PLAN: OnceLock<Plan> = OnceLock::new();
    PLAN.get_or_init(|| Plan::new("task-bundle:envelope", TASK_ARTIFACT_SCHEMA_VERSION))
}
