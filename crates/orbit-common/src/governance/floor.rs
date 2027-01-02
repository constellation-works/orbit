//! The floor: calls that are `operator_only` and that an act only the
//! operator approves whatever `[decision.council]` says.
//!
//! Without it two residents, or a council's members, could approve each
//! other into anything. The floor is code so that no configuration can
//! lower it.

use serde_json::Value;
use std::collections::BTreeMap;

use super::authorization::{
    DASHBOARD_CONFIG_SET, DASHBOARD_PLUGIN_ENABLE, DASHBOARD_RESIDENT_WRITE,
    DASHBOARD_SCRIPT_GRANT, RESIDENT_GRANT_OPERATION_ID,
};
use super::consensus_policy::{Selector, SelectorValue, consensus_operation, is_derived_input};

const GRANTING_RIGHTS: &str = "granting or widening resident rights";

const ACTS_CHANGE: &str = "changing the operator act configuration";

const STANDING_ACTS: &str = "changing the operator's standing acts";

const COUNCIL_SWITCH: &str = "switching the act council";

const CREDENTIALS: &str = "changing credentials";

/// The resident configuration write's tool name.
const CONFIG_SET_TOOL: &str = "orbit.config.set";

const RESIDENT_KEEPER: &str = "changing the resident keeper";

const AUTHORITY_ANSWER: &str = "answering a resident_authority request";

const SCRIPT_GRANT: &str = "granting a script";

const APPLY_TOOLS: &str = "changing the plugin apply-tool allowlist";

const CHANNEL_REGISTRATION: &str = "registering a decision channel";

const PLUGIN_ENABLE: &str = "enabling a plugin";

const RESIDENT_CHANGE: &str = "changing the resident configuration";

const TOOL_GRANTS: &str = "granting tools to a task or auto-task";

const APPROVAL_HOLD: &str = "changing which proposals wait for a person";

const DELIVERY_LINK: &str = "linking a manually opened pull request to a task";

const AUTO_TASK_EXPECTED_ENABLED: &str = "toggling an auto-task with expected_enabled";

const BATCH_WAIVER: &str = "waiving a failed delivery batch";

/// Fields whose presence in an `orbit` act keeps the call with the operator
/// whatever `[decision.council]` says, matching the tool chokepoint's presence rules.
/// Empty lists, empty strings, `false` and `null` all count: an empty
/// `granted_tools` clears a grant, and `expected_enabled` stays operator-only
/// whatever its value.
const ACT_PRESENT_FLOOR: &[(&str, &str, &str)] = &[
    ("orbit.task.add", "granted_tools", TOOL_GRANTS),
    ("orbit.task.update", "granted_tools", TOOL_GRANTS),
    ("orbit.task.update", "delivery_pr", DELIVERY_LINK),
    ("orbit.task.update", "delivery_head", DELIVERY_LINK),
    ("orbit.task.update", "delivery_reading", DELIVERY_LINK),
    ("orbit.auto_task.add", "granted_tools", TOOL_GRANTS),
    ("orbit.auto_task.update", "granted_tools", TOOL_GRANTS),
    (
        "orbit.auto_task.add",
        "expected_enabled",
        AUTO_TASK_EXPECTED_ENABLED,
    ),
    (
        "orbit.auto_task.update",
        "expected_enabled",
        AUTO_TASK_EXPECTED_ENABLED,
    ),
    ("orbit.auto_task.update", "waive_batch", BATCH_WAIVER),
];

/// The operations of an `orbit` act that a council may release, by resolved
/// name. Every other operation is the operator's whatever `[decision.council]`
/// says, so a new tool starts there. The floor's own rules stand ahead of this list.
pub const COUNCIL_RELEASES: &[&str] = &["orbit.auto_task.add", "orbit.auto_task.update"];

const NOT_RELEASED: &str = "an operation that is not on the council's list";

/// Settings that name seats, rights or the keeper: a resident never sets them.
const RESIDENT_FLOOR_KEYS: &[&str] = &["resident.seats", "resident.default_rights"];

/// The tags whose proposals no automatic authority approves: whoever could
/// shorten the list could release a held proposal.
const APPROVAL_HOLD_KEY: &str = "workflow.approval_hold_tags";

/// Key segments that mark a credential.
const CREDENTIAL_WORDS: &[&str] = &["token", "secret", "credential", "password", "api_key"];

const FLOOR: &[FloorRule] = &[
    FloorRule {
        operation: RESIDENT_GRANT_OPERATION_ID,
        input: FloorInput::Any,
        reason: GRANTING_RIGHTS,
    },
    FloorRule {
        operation: DASHBOARD_RESIDENT_WRITE.id,
        input: FloorInput::Any,
        reason: GRANTING_RIGHTS,
    },
    FloorRule {
        operation: DASHBOARD_CONFIG_SET.id,
        input: FloorInput::Prefix("key", "acts"),
        reason: ACTS_CHANGE,
    },
    FloorRule {
        operation: DASHBOARD_CONFIG_SET.id,
        input: FloorInput::Prefix("key", "decision."),
        reason: ACTS_CHANGE,
    },
    FloorRule {
        operation: CONFIG_SET_TOOL,
        input: FloorInput::Prefix("key", "acts"),
        reason: ACTS_CHANGE,
    },
    FloorRule {
        operation: CONFIG_SET_TOOL,
        input: FloorInput::Prefix("key", "decision."),
        reason: ACTS_CHANGE,
    },
    FloorRule {
        operation: "orbit.decision.answer",
        input: FloorInput::Equals("gate", "resident_authority"),
        reason: AUTHORITY_ANSWER,
    },
    FloorRule {
        operation: "decision answer",
        input: FloorInput::Equals("gate", "resident_authority"),
        reason: AUTHORITY_ANSWER,
    },
    FloorRule {
        operation: "orbit.script.grant",
        input: FloorInput::Any,
        reason: SCRIPT_GRANT,
    },
    FloorRule {
        operation: "script grant",
        input: FloorInput::Any,
        reason: SCRIPT_GRANT,
    },
    FloorRule {
        operation: DASHBOARD_SCRIPT_GRANT.id,
        input: FloorInput::Any,
        reason: SCRIPT_GRANT,
    },
    FloorRule {
        operation: "orbit.decision.apply_tool_allow",
        input: FloorInput::Any,
        reason: APPLY_TOOLS,
    },
    FloorRule {
        operation: "orbit.decision.apply_tool_revoke",
        input: FloorInput::Any,
        reason: APPLY_TOOLS,
    },
    FloorRule {
        operation: "orbit.decision.channel_register",
        input: FloorInput::Any,
        reason: CHANNEL_REGISTRATION,
    },
    FloorRule {
        operation: "decision act-add",
        input: FloorInput::Any,
        reason: STANDING_ACTS,
    },
    FloorRule {
        operation: "decision act-update",
        input: FloorInput::Any,
        reason: STANDING_ACTS,
    },
    FloorRule {
        operation: "decision act-on",
        input: FloorInput::Any,
        reason: STANDING_ACTS,
    },
    FloorRule {
        operation: "decision act-off",
        input: FloorInput::Any,
        reason: STANDING_ACTS,
    },
    FloorRule {
        operation: "decision act-remove",
        input: FloorInput::Any,
        reason: STANDING_ACTS,
    },
    FloorRule {
        operation: "decision council-on",
        input: FloorInput::Any,
        reason: COUNCIL_SWITCH,
    },
    FloorRule {
        operation: "decision council-off",
        input: FloorInput::Any,
        reason: COUNCIL_SWITCH,
    },
    FloorRule {
        operation: DASHBOARD_PLUGIN_ENABLE.id,
        input: FloorInput::Any,
        reason: PLUGIN_ENABLE,
    },
];

/// Which calls to an operation are on the floor.
#[derive(Debug, Clone, Copy)]
enum FloorInput {
    /// Every call.
    Any,
    /// Calls whose input `name` equals the value.
    Equals(&'static str, &'static str),
    /// Calls whose input `name` starts with the prefix.
    Prefix(&'static str, &'static str),
}

impl FloorInput {
    fn matches(self, inputs: &BTreeMap<String, String>) -> bool {
        match self {
            Self::Any => true,
            Self::Equals(name, expected) => inputs.get(name).is_some_and(|value| value == expected),
            Self::Prefix(name, prefix) => inputs
                .get(name)
                .is_some_and(|value| value.starts_with(prefix)),
        }
    }

    /// Whether some call the selector matches is on the floor.
    fn reachable_by(self, selector: &Selector) -> bool {
        let pair = |name: &str| selector.pairs().get(name);
        match self {
            Self::Any => true,
            Self::Equals(name, expected) => match pair(name) {
                None | Some(SelectorValue::Any) => true,
                Some(SelectorValue::Exact(value)) => value == expected,
            },
            Self::Prefix(name, prefix) => match pair(name) {
                None | Some(SelectorValue::Any) => true,
                Some(SelectorValue::Exact(value)) => value.starts_with(prefix),
            },
        }
    }
}

/// One floor rule.
#[derive(Debug, Clone, Copy)]
struct FloorRule {
    operation: &'static str,
    input: FloorInput,
    reason: &'static str,
}

/// Why a call to `operation` with these canonical inputs is on the floor,
/// if it is.
pub fn floor_reason(operation: &str, inputs: &BTreeMap<String, String>) -> Option<&'static str> {
    FLOOR
        .iter()
        .find(|rule| rule.operation == operation && rule.input.matches(inputs))
        .map(|rule| rule.reason)
}

fn act_present_floor_reason(
    operation: &str,
    has_field: impl Fn(&str) -> bool,
) -> Option<&'static str> {
    ACT_PRESENT_FLOOR
        .iter()
        .find(|(op, field, _)| *op == operation && has_field(field))
        .map(|(_, _, reason)| *reason)
}

/// Why an act calling `operation` with raw JSON `input` must be approved by
/// the operator whatever the council may approve (operator acts §5, rule 1),
/// if it must. Unlike [`act_floor_reason`], this also checks non-scalar
/// fields (such as `granted_tools` arrays, including empty lists, and nulls)
/// that [`call_inputs`] drops.
pub fn act_call_floor_reason(operation: &str, input: &Value) -> Option<&'static str> {
    if let Some(fields) = input.as_object()
        && let Some(reason) =
            act_present_floor_reason(operation, |field| fields.contains_key(field))
    {
        return Some(reason);
    }
    act_floor_reason(operation, &call_inputs(operation, input))
}

/// Why an act calling `operation` with these canonical inputs must be
/// approved by the operator whatever the council may approve (operator acts
/// §5, rule 1), if it must: the floor rules, a presence-keyed tool-grant,
/// `expected_enabled` or `waive_batch` field, a setting of the resident configuration floor or
/// under `resident.*`, and any operation not in [`COUNCIL_RELEASES`].
pub fn act_floor_reason(
    operation: &str,
    inputs: &BTreeMap<String, String>,
) -> Option<&'static str> {
    floor_reason(operation, inputs)
        .or_else(|| act_present_floor_reason(operation, |field| inputs.contains_key(field)))
        .or_else(|| act_setting_floor_reason(operation, inputs))
        .or_else(|| (!COUNCIL_RELEASES.contains(&operation)).then_some(NOT_RELEASED))
}

/// The named reason of a setting change whose key has one.
fn act_setting_floor_reason(
    operation: &str,
    inputs: &BTreeMap<String, String>,
) -> Option<&'static str> {
    if operation != CONFIG_SET_TOOL && operation != DASHBOARD_CONFIG_SET.id {
        return None;
    }
    act_config_floor_reason(inputs.get("key")?)
}

/// The operator floor specific to the setting named by a config act.
pub fn act_config_floor_reason(key: &str) -> Option<&'static str> {
    resident_config_floor_reason(key).or_else(|| {
        let key = key.trim().to_ascii_lowercase();
        (key == "resident" || key.starts_with("resident.")).then_some(RESIDENT_CHANGE)
    })
}

/// Why some call `selector` matches is on the floor, if one is.
///
/// Consensus classification uses this to warn when a list names a floor
/// call. The floor still applies to those calls.
pub(crate) fn floor_reachable(selector: &Selector) -> Option<&'static str> {
    FLOOR
        .iter()
        .find(|rule| rule.operation == selector.operation().id && rule.input.reachable_by(selector))
        .map(|rule| rule.reason)
}

/// Why a resident may never set configuration `key`, if it may not: the
/// decision and acts configuration, seats, default rights, the keeper, the approval hold
/// tags and credentials.
/// Refused to a resident whatever its rights say.
pub fn resident_config_floor_reason(key: &str) -> Option<&'static str> {
    let key = key.trim().to_ascii_lowercase();
    let under = |root: &str| {
        key == root
            || key
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('.'))
    };
    if under("decision") || under("acts") {
        return Some(ACTS_CHANGE);
    }
    if RESIDENT_FLOOR_KEYS.iter().any(|root| under(root)) {
        return Some(GRANTING_RIGHTS);
    }
    if under("resident.keeper") {
        return Some(RESIDENT_KEEPER);
    }
    if under(APPROVAL_HOLD_KEY) {
        return Some(APPROVAL_HOLD);
    }
    if key == "execution.env.login_auth"
        || key
            .split('.')
            .any(|segment| CREDENTIAL_WORDS.iter().any(|word| segment.contains(word)))
    {
        return Some(CREDENTIALS);
    }
    None
}

/// The named scalar inputs of a call, keyed by canonical input name.
///
/// Strings, numbers and booleans are kept; objects, arrays and nulls are
/// not values a selector can name. Derived inputs (ones core reads from the
/// record the call names, such as a decision request's `gate`) are never
/// taken from caller input, so a caller cannot spoof them.
pub fn call_inputs(operation: &str, input: &Value) -> BTreeMap<String, String> {
    let catalogue = consensus_operation(operation);
    let Some(fields) = input.as_object() else {
        return BTreeMap::new();
    };
    fields
        .iter()
        .filter_map(|(name, value)| {
            let value = match value {
                Value::String(text) => text.trim().to_string(),
                Value::Bool(flag) => flag.to_string(),
                Value::Number(number) => number.to_string(),
                Value::Null | Value::Array(_) | Value::Object(_) => return None,
            };
            let name = catalogue
                .and_then(|op| op.canonical_input(name))
                .map_or_else(|| name.clone(), str::to_string);
            if is_derived_input(operation, &name) {
                return None;
            }
            Some((name, value))
        })
        .collect()
}
