//! `resolve`: mark a record resolved.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationInput;
use serde_json::Value;

use super::reference::{Target, Write};
use crate::OrbitRuntime;
use crate::unit::friction::record_to_json;

pub(super) fn resolve(
    runtime: &OrbitRuntime,
    input: &OperationInput,
    hub_granted: bool,
) -> Result<Value, OrbitError> {
    let target = Target::resolve(runtime, &input.required_string("id")?, hub_granted)?;
    target.authorize(runtime, Write::Resolve)?;
    let stored = target
        .partition
        .frictions
        .resolve(&target.resolved.friction_id, Utc::now())?;
    let targets = stored.applicable_workspace_ids.clone();
    let mut value = record_to_json(stored)?;
    if !targets.is_empty() {
        crate::unit::friction::render_applicability(
            &mut value,
            &targets,
            &crate::unit::friction::workspace_names(runtime),
        );
    }
    Ok(target.identify(value))
}
