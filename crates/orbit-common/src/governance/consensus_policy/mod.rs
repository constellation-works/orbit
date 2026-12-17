//! Resident consensus operation catalogue, lists, and call classification.
//!
//! Orbit checks the mandate's rights before classifying a write. A write classified as
//! `leader_approval`, `quorum_approval` or `operator_only` is refused with
//! `consensus_held` and opens a `consensus_call` request. `no_approval` calls
//! and `orbit.resident.checkpoint` are not held.

mod catalog;
mod floor;
mod selector;
mod table;

pub use catalog::{ConsensusOperation, consensus_operation, consensus_operations};
pub use floor::{act_floor_reason, floor_reason, resident_config_floor_reason};
pub use orbit_types::workflow::ConsensusList;
pub use selector::{Selector, SelectorValue, Specificity};
pub use table::{
    Classification, ConsensusRule, ConsensusTable, DecidedBy, RuleSource, call_inputs,
};

#[cfg(test)]
mod tests;
