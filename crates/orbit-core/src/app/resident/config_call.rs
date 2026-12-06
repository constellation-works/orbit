//! A resident's configuration write: one key, never one on the floor, with
//! the old value as its binding.

use orbit_common::OrbitError;
use orbit_common::governance::consensus_policy::resident_config_floor_reason;
use orbit_common::protocol::tool_input::{reject_unknown_tool_fields, required_string};
use orbit_config::{ConfigRoots, load_effective_config};
use serde_json::Value;

use crate::OrbitRuntime;

/// The tool a resident with the `config` right calls.
pub(crate) const RESIDENT_CONFIG_SET_TOOL: &str = "orbit.config.set";

/// A call's key, new value and the old value it binds to.
pub(crate) struct ResidentConfigCall {
    pub(crate) key: String,
    pub(crate) value: Value,
    pub(crate) old_value: Value,
}

impl ResidentConfigCall {
    /// Parse `orbit.config.set` input: the key and two JSON texts.
    pub(crate) fn parse(input: &Value) -> Result<Self, OrbitError> {
        reject_unknown_tool_fields(input, &["key", "value", "old_value", "workspace", "model"])?;
        Ok(Self {
            key: required_string(input, &["key"], "key")?,
            value: json_text(input, "value")?,
            old_value: json_text(input, "old_value")?,
        })
    }
}

/// The workspace whose configuration a resident's call reads and writes.
pub(crate) struct ResidentConfigCalls<'a>(pub(crate) &'a OrbitRuntime);

impl ResidentConfigCalls<'_> {
    /// Refuse a call before consensus can hold it or a ledger row records
    /// it: a key on the floor, and an old value the key no longer holds.
    pub(crate) fn validate(&self, input: &Value) -> Result<ResidentConfigCall, OrbitError> {
        let call = ResidentConfigCall::parse(input)?;
        if let Some(reason) = resident_config_floor_reason(&call.key) {
            return Err(OrbitError::PolicyDenied(format!(
                "resident_config_floor: `{}` is never set by a resident ({reason})",
                call.key
            )));
        }
        if self.effective_value(&call.key)? != call.old_value {
            return Err(OrbitError::PolicyDenied(format!(
                "consensus_lapsed: `{}` changed since the request named its old value",
                call.key
            )));
        }
        Ok(call)
    }

    /// The key's effective value, `null` when unset.
    fn effective_value(&self, key: &str) -> Result<Value, OrbitError> {
        let rt = self.0;
        let roots = ConfigRoots::new(rt.global_root(), rt.shared_root());
        let effective = load_effective_config(rt.env(), &roots)?;
        Ok(effective.value_for(key).unwrap_or(Value::Null))
    }
}

/// A field that carries JSON text, such as `"main"`, `true` or `null`.
fn json_text(input: &Value, field: &str) -> Result<Value, OrbitError> {
    let text = required_string(input, &[field], field)?;
    serde_json::from_str(text.trim())
        .map_err(|error| OrbitError::InvalidInput(format!("`{field}` is not JSON text: {error}")))
}
