//! The floor: calls that are `operator_only` whatever `[consensus]` lists.
//!
//! Without it two residents could approve each other into anything. The
//! floor is code so that no configuration can lower it.

use std::collections::BTreeMap;

use super::selector::{Selector, SelectorValue};
use crate::governance::authorization::{
    DASHBOARD_CONFIG_SET, DASHBOARD_RESIDENT_WRITE, RESIDENT_GRANT_OPERATION_ID,
};

const GRANTING_RIGHTS: &str = "granting or widening resident rights";

const CONSENSUS_CHANGE: &str = "changing the consensus configuration";

const ACTS_CHANGE: &str = "changing the operator act configuration";

const CREDENTIALS: &str = "changing credentials";

/// The resident configuration write's tool name.
const CONFIG_SET_TOOL: &str = "orbit.config.set";

const RESIDENT_KEEPER: &str = "changing the resident keeper";

const AUTHORITY_ANSWER: &str = "answering a resident_authority request";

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
