//! `show`: show one friction record.

use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationInput;
use serde_json::Value;

use super::record::record_to_json;
use super::reference::Target;
use crate::OrbitRuntime;

pub(super) fn show(runtime: &OrbitRuntime, input: &OperationInput) -> Result<Value, OrbitError> {
    let target = Target::resolve(runtime, &input.required_string("id")?)?;
    Ok(target.identify(record_to_json(target.record()?)?))
}
