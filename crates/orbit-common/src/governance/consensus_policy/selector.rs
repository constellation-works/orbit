//! A `[consensus.tools]` entry: an operation id and optional `name=value`
//! pairs matched against the call's named input.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use super::catalog::{ConsensusOperation, consensus_operation};

/// The value one selector pair matches.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SelectorValue {
    /// `*`: any value the call sets for the input.
    Any,
    /// Exactly this value.
    Exact(String),
}

/// An operation and the input values a call must carry to match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    operation: &'static ConsensusOperation,
    pairs: BTreeMap<&'static str, SelectorValue>,
}

impl Selector {
    /// Parse `text`: an operation id from the catalogue, then any
    /// `name=value` pairs, separated by whitespace. A word without `=` is
    /// part of the id, so a command id such as `decision answer` parses.
    ///
    /// Refuses an unknown operation, a read, an unknown or repeated input
    /// and an empty value, naming the entry.
    pub fn parse(text: &str) -> Result<Self, String> {
        let words = text.split_whitespace().collect::<Vec<_>>();
        let split = words
            .iter()
            .position(|word| word.contains('='))
            .unwrap_or(words.len());
        let (id_words, pair_words) = words.split_at(split);
        let id = id_words.join(" ");
        if id.is_empty() {
            return Err(format!("`{text}` names no operation"));
        }
        let Some(operation) = consensus_operation(&id) else {
            return Err(format!(
                "`{text}`: `{id}` is not an operation in the governed-operations catalogue"
            ));
        };
        if operation.reads {
            return Err(format!(
                "`{text}`: `{id}` only reads, and reads are never classified"
            ));
        }
        let mut pairs = BTreeMap::new();
        for word in pair_words {
            let Some((name, value)) = word.split_once('=') else {
                return Err(format!(
                    "`{text}`: `{word}` follows an input pair, so it must be `name=value` too"
                ));
            };
            let Some(canonical) = operation.canonical_input(name) else {
                let known = operation.inputs.keys().copied().collect::<Vec<_>>();
                let known = if known.is_empty() {
                    "it takes no named input".to_string()
                } else {
                    format!("its inputs are {}", known.join(", "))
                };
                return Err(format!(
                    "`{text}`: `{name}` is not an input of `{id}`; {known}"
                ));
            };
            if value.is_empty() {
                return Err(format!(
                    "`{text}`: `{name}` has no value; use `*` for any value"
                ));
            }
            let value = if value == "*" {
                SelectorValue::Any
            } else {
                SelectorValue::Exact(value.to_string())
            };
            if pairs.insert(canonical, value).is_some() {
                return Err(format!("`{text}` names `{canonical}` twice"));
            }
        }
        Ok(Self { operation, pairs })
    }

    /// The bare selector of one catalogue operation: its shipped default.
    pub(super) fn bare(operation: &'static ConsensusOperation) -> Self {
        Self {
            operation,
            pairs: BTreeMap::new(),
        }
    }

    /// The operation the selector names.
    pub fn operation(&self) -> &'static ConsensusOperation {
        self.operation
    }

    /// The selector's `name=value` pairs, by canonical name.
    pub fn pairs(&self) -> &BTreeMap<&'static str, SelectorValue> {
        &self.pairs
    }

    /// How specific the selector is.
    pub fn specificity(&self) -> Specificity {
        Specificity {
            pairs: self.pairs.len(),
            exact: self
                .pairs
                .values()
                .filter(|value| matches!(value, SelectorValue::Exact(_)))
                .count(),
        }
    }

    /// Whether a call to `operation` with these canonical inputs matches.
    pub fn matches(&self, operation: &str, inputs: &BTreeMap<String, String>) -> bool {
        self.operation.id == operation
            && self.pairs.iter().all(|(name, value)| match value {
                SelectorValue::Any => inputs.contains_key(*name),
                SelectorValue::Exact(expected) => inputs.get(*name) == Some(expected),
            })
    }
}

impl std::fmt::Display for Selector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.operation.id)?;
        for (name, value) in &self.pairs {
            match value {
                SelectorValue::Any => write!(f, " {name}=*")?,
                SelectorValue::Exact(value) => write!(f, " {name}={value}")?,
            }
        }
        Ok(())
    }
}

impl PartialOrd for Selector {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Selector {
    fn cmp(&self, other: &Self) -> Ordering {
        self.operation
            .id
            .cmp(other.operation.id)
            .then_with(|| self.pairs.cmp(&other.pairs))
    }
}

/// How specific a selector is: more pairs first, then more exact values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Specificity {
    pairs: usize,
    exact: usize,
}
