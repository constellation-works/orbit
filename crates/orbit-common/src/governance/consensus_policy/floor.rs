//! The floor: calls that are `operator_only` whatever `[consensus]` lists,
//! and that an act only the operator approves whatever `[acts]` says.
//!
//! Without it two residents, or a council's members, could approve each
//! other into anything. The floor is code so that no configuration can
//! lower it.

use std::collections::BTreeMap;

use super::selector::{Selector, SelectorValue};
use crate::governance::authorization::{
    DASHBOARD_CONFIG_SET, DASHBOARD_PLUGIN_ENABLE, DASHBOARD_RESIDENT_WRITE,
    DASHBOARD_SCRIPT_GRANT, RESIDENT_GRANT_OPERATION_ID,
};

const GRANTING_RIGHTS: &str = "granting or widening resident rights";

const CONSENSUS_CHANGE: &str = "changing the consensus configuration";

const ACTS_CHANGE: &str = "changing the operator act configuration";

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

/// Settings that name seats, rights or the keeper: a resident never sets them.
const RESIDENT_FLOOR_KEYS: &[&str] = &["resident.seats", "resident.default_rights"];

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
        input: FloorInput::Prefix("key", "consensus"),
        reason: CONSENSUS_CHANGE,
    },
    FloorRule {
        operation: CONFIG_SET_TOOL,
        input: FloorInput::Prefix("key", "consensus"),
        reason: CONSENSUS_CHANGE,
    },
    FloorRule {
        operation: DASHBOARD_CONFIG_SET.id,
        input: FloorInput::Prefix("key", "acts"),
        reason: ACTS_CHANGE,
    },
    FloorRule {
        operation: CONFIG_SET_TOOL,
        input: FloorInput::Prefix("key", "acts"),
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

/// Why an act calling `operation` with these canonical inputs must be
/// approved by the operator whatever the approval table says (operator acts
/// §5, rule 1), if it must: the consensus floor, and a setting the resident
/// configuration floor keeps or any `resident.*` key.
pub fn act_floor_reason(
    operation: &str,
    inputs: &BTreeMap<String, String>,
) -> Option<&'static str> {
    if let Some(reason) = floor_reason(operation, inputs) {
        return Some(reason);
    }
    if operation != CONFIG_SET_TOOL && operation != DASHBOARD_CONFIG_SET.id {
        return None;
    }
    let key = inputs.get("key")?;
    resident_config_floor_reason(key).or_else(|| {
        let key = key.trim().to_ascii_lowercase();
        (key == "resident" || key.starts_with("resident.")).then_some(RESIDENT_CHANGE)
    })
}

/// Why some call `selector` matches is on the floor, if one is.
pub(super) fn floor_reachable(selector: &Selector) -> Option<&'static str> {
    FLOOR
        .iter()
        .find(|rule| rule.operation == selector.operation().id && rule.input.reachable_by(selector))
        .map(|rule| rule.reason)
}

/// Why a resident may never set configuration `key`, if it may not: the
/// consensus configuration, seats, default rights, the keeper and credentials.
/// Refused to a resident whatever its rights and whatever the lists say.
pub fn resident_config_floor_reason(key: &str) -> Option<&'static str> {
    let key = key.trim().to_ascii_lowercase();
    let under = |root: &str| {
        key == root
            || key
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('.'))
    };
    if under("consensus") {
        return Some(CONSENSUS_CHANGE);
    }
    if under("acts") {
        return Some(ACTS_CHANGE);
    }
    if RESIDENT_FLOOR_KEYS.iter().any(|root| under(root)) {
        return Some(GRANTING_RIGHTS);
    }
    if under("resident.keeper") {
        return Some(RESIDENT_KEEPER);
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
