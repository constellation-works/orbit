//! `rehome`: move a record into the workspace that owns it.

use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationInput;
use serde_json::Value;

use super::record::rehome_to_json;
use super::reference::Target;
use crate::OrbitRuntime;

pub(super) fn rehome(
    runtime: &OrbitRuntime,
    input: &OperationInput,
    hub_granted: bool,
) -> Result<Value, OrbitError> {
    let target = Target::resolve(runtime, &input.required_string("id")?, hub_granted)?;
    target.require_local("re-home")?;
    let to_workspace = input.required_string("to_workspace")?;
    rehome_to_json(
        runtime,
        runtime.rehome_friction(&target.resolved.friction_id, &to_workspace, None, None)?,
        Vec::new(),
    )
}
