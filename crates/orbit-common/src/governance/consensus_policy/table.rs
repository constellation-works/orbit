//! The effective consensus table and the classification of one call.
//!
//! Classification follows the resident-consensus design: reads pass, the
//! floor is `operator_only`, the most specific matching selector wins (more
//! pairs, then more exact values), a tie goes to the stricter list, and a
//! call no selector matches needs leader approval. Order in the file does
//! not matter: the rules are compared, never scanned first to last.

use orbit_types::workflow::ConsensusList;
use serde_json::Value;
use std::collections::BTreeMap;

use super::catalog::{consensus_operation, consensus_operations, is_derived_input};
use super::floor::{floor_reachable, floor_reason};
use super::selector::Selector;

/// Shipped selectors that are more specific than an operation's default.
const INPUT_DEFAULTS: &[(ConsensusList, &str)] = &[(
    ConsensusList::LeaderApproval,
    "orbit.pipeline.invoke job_name=store_gc_pipeline",
)];

/// Where an effective rule comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleSource {
    /// The list the operation ships with.
    Default,
    /// The operator's `[consensus.tools]` entry.
    Override,
}

impl RuleSource {
    /// The label `orbit consensus show` prints.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Override => "override",
        }
    }
}

/// One line of the effective table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsensusRule {
    /// The calls the rule covers.
    pub selector: Selector,
    /// The list they land in.
    pub list: ConsensusList,
    /// A shipped default or the operator's override.
    pub source: RuleSource,
}

/// What decided a call's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecidedBy {
    /// The operation only reads, so it is never classified.
    Read,
    /// The call is on the floor, for this reason.
    Floor(&'static str),
    /// The most specific matching rule.
    Rule {
        /// The rule's selector.
        selector: String,
        /// Whether it is a default or an override.
        source: RuleSource,
    },
    /// No rule matched: an operation the catalogue does not hold.
    NoMatch,
}

impl std::fmt::Display for DecidedBy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read => f.write_str("read"),
            Self::Floor(reason) => write!(f, "floor: {reason}"),
            Self::Rule { selector, source } => write!(f, "{} {selector}", source.as_str()),
            Self::NoMatch => f.write_str("no matching selector"),
        }
    }
}

/// The list one call lands in, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classification {
    /// The list; `None` for a read, which is never classified.
    pub list: Option<ConsensusList>,
    /// What decided it.
    pub decided_by: DecidedBy,
}

/// The shipped defaults with the operator's overrides applied.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConsensusTable {
    rules: Vec<ConsensusRule>,
}

impl ConsensusTable {
    /// The effective table for these overrides. An override with the same
    /// selector as a shipped default replaces it.
    pub fn new(overrides: &[(ConsensusList, Selector)]) -> Self {
        let mut rules = overrides
            .iter()
            .map(|(list, selector)| ConsensusRule {
                selector: selector.clone(),
                list: *list,
                source: RuleSource::Override,
            })
            .collect::<Vec<_>>();
        for operation in consensus_operations().iter().filter(|op| !op.reads) {
            let bare = Selector::bare(operation);
            if !rules.iter().any(|rule| rule.selector == bare) {
                rules.push(ConsensusRule {
                    selector: bare,
                    list: operation.default_list,
                    source: RuleSource::Default,
                });
            }
        }
        for (list, text) in INPUT_DEFAULTS {
            let selector = Selector::parse(text)
                .unwrap_or_else(|error| panic!("invalid shipped consensus selector: {error}"));
            if !rules.iter().any(|rule| rule.selector == selector) {
                rules.push(ConsensusRule {
                    selector,
                    list: *list,
                    source: RuleSource::Default,
                });
            }
        }
        rules.sort_by(|left, right| {
            left.selector
                .cmp(&right.selector)
                .then(left.list.cmp(&right.list))
        });
        Self { rules }
    }

    /// The warning for each override that lists a floor call under a weaker
    /// list. The floor still applies to those calls.
    pub fn floor_warnings(overrides: &[(ConsensusList, Selector)]) -> Vec<String> {
        overrides
            .iter()
            .filter(|(list, _)| *list < ConsensusList::OperatorOnly)
            .filter_map(|(list, selector)| {
                floor_reachable(selector).map(|reason| {
                    format!(
                        "consensus.tools.{list} lists `{selector}`, but {reason} is on the floor; \
                         those calls stay operator_only"
                    )
                })
            })
            .collect()
    }

    /// Every effective rule, by selector.
    pub fn rules(&self) -> &[ConsensusRule] {
        &self.rules
    }

    /// Classify a call to `operation` with these canonical inputs.
    pub fn classify(&self, operation: &str, inputs: &BTreeMap<String, String>) -> Classification {
        if consensus_operation(operation).is_some_and(|op| op.reads) {
            return Classification {
                list: None,
                decided_by: DecidedBy::Read,
            };
        }
        if let Some(reason) = floor_reason(operation, inputs) {
            return Classification {
                list: Some(ConsensusList::OperatorOnly),
                decided_by: DecidedBy::Floor(reason),
            };
        }
        let winner = self
            .rules
            .iter()
            .filter(|rule| rule.selector.matches(operation, inputs))
            .max_by(|left, right| {
                left.selector
                    .specificity()
                    .cmp(&right.selector.specificity())
                    .then(left.list.cmp(&right.list))
            });
        match winner {
            Some(rule) => Classification {
                list: Some(rule.list),
                decided_by: DecidedBy::Rule {
                    selector: rule.selector.to_string(),
                    source: rule.source,
                },
            },
            None => Classification {
                list: Some(ConsensusList::LeaderApproval),
                decided_by: DecidedBy::NoMatch,
            },
        }
    }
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
