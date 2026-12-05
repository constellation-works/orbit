//! Resident consensus lists: which of a resident's writes need a second
//! reader. Only the classification is here; nothing is held yet.

mod catalog;
mod floor;
mod selector;
mod table;

pub use catalog::{ConsensusOperation, consensus_operation, consensus_operations};
pub use floor::floor_reason;
pub use orbit_types::workflow::ConsensusList;
pub use selector::{Selector, SelectorValue, Specificity};
pub use table::{
    Classification, ConsensusRule, ConsensusTable, DecidedBy, RuleSource, call_inputs,
};

#[cfg(test)]
mod tests;
