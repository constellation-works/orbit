//! Condition triggers on the workspace owner
//! (`docs/design/condition-triggers/2_design.md`): one pass of the firing
//! protocol per definition per clock tick, `when:` guards beside the typed
//! kinds, the enable dry run, `clear-stall`, and the read projections that
//! explain, lists and the dashboard show. Task and workspace scopes only.

mod enable;
mod evaluate;
pub(crate) mod facts;
mod host;
mod runtime;
mod status;

pub use enable::{ConditionEnablePreview, ConditionStallCleared};
pub(crate) use enable::{enable_preview, forget_condition_state, record_condition_disabled};
pub(crate) use evaluate::{
    ConditionDefinition, condition_refusal, evaluate_auto_task_condition, evaluate_guard,
    evaluate_routine_condition, load_condition_state,
};
pub(crate) use host::{Host, render_placeholders};
pub(crate) use runtime::{auto_task_enable_preview, clear_condition_stall};
#[cfg(test)]
pub(crate) use status::condition_status;
pub use status::{ConditionChainLink, ConditionFireView, ConditionListing, ConditionStatus};
pub(crate) use status::{
    ConditionSubjectView, auto_task_condition_listing, condition_definition_for,
    condition_status_from_loaded, routine_condition_listing,
};
