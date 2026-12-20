//! The `orbit.automation.*` flows: the read-only condition and job explain,
//! and the operator's audited clear-stall.

use orbit_common::OrbitError;
use orbit_common::governance::automation::{AutomationVerb, EXPLAIN_DEFINITION_MISSING_HINT};
use orbit_common::governance::operation::OperationInput;
use serde_json::Value;

use crate::runtime::Run;

/// Run one automation verb. The tool entry checked `input` against the
/// verb's spec.
pub(super) fn dispatch(
    runtime: &Run,
    verb: AutomationVerb,
    input: &OperationInput,
) -> Result<Value, OrbitError> {
    match verb {
        AutomationVerb::Explain => {
            // The spec layer refuses a missing `definition` first; mirror its
            // hint here so a direct dispatch call recovers the same way.
            let definition = input.required_string("definition").map_err(|error| {
                if matches!(input.as_value().get("definition"), None | Some(Value::Null)) {
                    OrbitError::InvalidInput(EXPLAIN_DEFINITION_MISSING_HINT.to_string())
                } else {
                    error
                }
            })?;
            let subject = input.optional_string("subject")?;
            let report = super::explain_automation(runtime, &definition, subject.as_deref())?;
            serde_json::to_value(report)
                .map_err(|error| OrbitError::Execution(format!("automation explain: {error}")))
        }
        AutomationVerb::ClearStall => {
            let definition = input.required_string("definition")?;
            let reason = input.required_string("reason")?;
            let cleared = super::clear_condition_stall(runtime.host(), &definition, &reason)?;
            serde_json::to_value(cleared)
                .map_err(|error| OrbitError::Execution(format!("automation clear-stall: {error}")))
        }
    }
}
