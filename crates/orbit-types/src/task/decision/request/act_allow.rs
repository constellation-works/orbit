//! A pre-approved line's settlement (operator acts §5.1): the act request
//! settled at its raise because its `free_form` line matched an
//! `[[acts.allow]]` entry the operator wrote.

use serde::{Deserialize, Serialize};

/// The writer of an act request settled by a pre-approved line. An
/// automation actor: no guard that asks for a person accepts it.
pub const ACT_ALLOW_ACTOR: &str = "act:allow";

/// What a settlement by [`ACT_ALLOW_ACTOR`] matched: the entry, the line and
/// the words its run executes with no shell.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActAllowCitation {
    /// The entry that matched (`acts.allow[n]`).
    pub entry: String,
    /// The entry's pattern, as the operator wrote it.
    pub pattern: String,
    /// The act's line, as raised.
    pub line: String,
    /// The line's words: the program and its arguments, run directly.
    pub words: Vec<String>,
    /// The run's limit: the entry's `timeout_seconds` when it sets one,
    /// otherwise the act's.
    pub timeout_seconds: u64,
    /// Whether the raiser was a resident the entry's `by = "resident"`
    /// admits. A record written before this field reads `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_resident: bool,
}
