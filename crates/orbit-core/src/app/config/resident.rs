//! A resident's configuration write, after its guard admitted the call.

use orbit_common::OrbitError;
use serde_json::{Value, json};

use super::write::{ConfigWriteInit, set_key_bound_for_caller};
use super::{ConfigScope, caller_for_core};
use crate::Core;
use crate::app::resident::ResidentConfigCalls;

/// Set the key in the workspace's own file once the old value still holds.
pub(super) fn set(core: &Core, input: &Value) -> Result<Value, OrbitError> {
    let call = ResidentConfigCalls(core.base()).validate(input)?;
    #[cfg(feature = "test-support")]
    super::write::write_gate::wait(
        core.base().environment().config_write_gate.as_deref(),
        "resident-after-validation",
    );
    let outcome = set_key_bound_for_caller(
        core,
        &caller_for_core(core),
        &call.key,
        &call.value,
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
        Some(&call.old_value),
    )?;
    let mut response = json!({
        "key": call.key,
        "scope": outcome.scope,
        "old_value": outcome.old_value,
        "new_value": outcome.new_value,
    });
    if !outcome.warnings.is_empty() {
        response["warnings"] = json!(outcome.warnings);
    }
    Ok(response)
}
