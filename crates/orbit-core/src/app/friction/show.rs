//! `show`: show one friction record.

use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationInput;
use serde_json::Value;

use super::reference::Target;
use crate::OrbitRuntime;
use crate::unit::friction::record_to_json;

pub(super) fn show(
    runtime: &OrbitRuntime,
    input: &OperationInput,
    hub_granted: bool,
) -> Result<Value, OrbitError> {
    let target = Target::resolve(runtime, &input.required_string("id")?, hub_granted)?;
    let stored = target.record()?;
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
