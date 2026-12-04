//! `resolve`: mark a record resolved.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationInput;
use serde_json::Value;

use super::record::record_to_json;
use super::reference::{Target, Write};
use crate::OrbitRuntime;

pub(super) fn resolve(runtime: &OrbitRuntime, input: &OperationInput) -> Result<Value, OrbitError> {
    let target = Target::resolve(runtime, &input.required_string("id")?)?;
    target.authorize(runtime, Write::Resolve)?;
    let stored = target
        .partition
        .frictions
        .resolve(&target.resolved.friction_id, Utc::now())?;
    Ok(target.identify(record_to_json(stored)?))
}
