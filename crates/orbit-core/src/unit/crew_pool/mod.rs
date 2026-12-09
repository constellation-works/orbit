//! Draw a task's crew from the complexity pools when it is created
//! [ORB-12717], and capture pool policy on the admitting pipeline so each
//! task's selection is frozen in its run input. Descendant pipelines inherit
//! the same task choice; a task created without a crew before assignment moved
//! to creation time, a stale pool assignment after rerating, or a default
//! fallback for an empty pool, is routed through the current pools at
//! admission. Whatever crew admission chooses is written back to the task
//! ([`write_back`], ORB-19416), so `task.crew` names the crew of its latest
//! delivery. One older write is an
//! auto-task task whose explicit crew is provider-limited [ORB-17638]:
//! admission durably reassigns that task to its complexity pool and records
//! a warning comment on it. The other is `workflow.crew_selection =
//! "usage_pressure"` [ORB-17770]: creation, re-rate and admission draws weigh
//! each member by its crew's weekly usage pressure, and admission draws a
//! system-chosen crew again from its whole pool, persisting a changed crew
//! under the task's existing automatic source. Activity, review and verifier
//! pools use the same helper through `draw_crew_pool`, after their
//! existing membership filters, and carry each member's draw provenance.
//! `workflow.type_complexity_crews` gives a task type its own pool per tier
//! ([`task_type`]), drawn wherever the complexity pool would be, behind an
//! explicit crew and a purpose pool, under the same filters and weights.

mod activity;
mod admission;
mod auto_effort;
#[cfg(feature = "test-support")]
mod auto_effort_exploration;
mod candidate;
mod candidate_assignment;
mod claim;
mod draw;
#[cfg(feature = "test-support")]
mod draw_quantile;
mod host_os_wait;
mod model_refusal;
mod pool;
mod port;
mod purpose;
#[cfg(feature = "test-support")]
mod selection_checkpoint;
mod task_type;
mod write_back;

mod experiment_pool;
mod filing_tags;
mod host_provider_hold;

pub(crate) use activity::{
    complexity_pool_activity_crew, final_recovery_crew, purpose_activity_crew,
    task_pilot_provider_withhold,
};
pub(crate) use admission::{
    AdmissionTaskWrites, admitted_task_crew_for_input, apply_admission_task_writes,
    capture_task_crew_selection, crew_admission_task_id, enforce_admitted_crew_allowlist,
    install_auto_crew_admission, set_auto_crew_overrides, strip_auto_crew_admission,
};
pub(crate) use auto_effort::{reresolve_auto_candidates, resolve_auto_effort};
pub use candidate::workspace_complexity_crew_pools;
pub(crate) use candidate::{
    auto_crew_pools_for_input, auto_task_crew_candidates, complexity_pool_candidates,
    dispatch_crew_pools, inspection_capable_default_crew, inspection_capable_pool,
    pool_health_crew_names, unheld_claimed_leaf_crew_candidates, unheld_task_crew_candidates,
};
pub(crate) use candidate_assignment::{
    creation_crew_assignment, rerate_task_crew, task_crew_source,
};
pub(crate) use claim::{fresh_claim_crew_task, redraw_unrunnable_pool_crew};
pub use claim::{record_run_crew_for_job, resolve_crew_for_run_input};
pub(crate) use draw::{
    complexity_crews_key, complexity_of_crews_key, draw_crew_pool, random_crew_ticket,
    seeded_crew_ticket,
};
pub(crate) use experiment_pool::ExperimentCrewPool;
pub(crate) use filing_tags::{
    CI_FAILURE_TAG, CODE_SCANNING_TAG, DEPENDABOT_TAG, RECONCILIATION_FOLLOW_UP_TAG_PREFIX,
};
pub(crate) use host_os_wait::{task_host_os_wait, task_host_os_wait_with_admitted_crew};
pub(crate) use host_provider_hold::{HostProviderHold, canonical_provider};
pub(crate) use model_refusal::{
    AdmissionModelAccessPass, MUSE_MODEL_REFUSAL_WINDOW_HOURS, is_muse_crew,
    pass_workspace_muse_model_refusals, workspace_muse_model_refusals,
};
pub(crate) use pool::{CapturedCrewPools, PoolHost};
pub(crate) use port::{CrewPoolDrainPort, CrewPoolExperimentPort};
pub(crate) use purpose::{purpose_assignment_candidates, purpose_pool_candidates};
pub(crate) use task_type::type_assignment_candidates;
pub(crate) use write_back::write_back_claimed_leaf_crew;
pub use write_back::{TaskCrewBackfill, backfill_admitted_task_crews};

#[cfg(feature = "test-support")]
pub use auto_effort_exploration::without_auto_effort_exploration;
#[cfg(feature = "test-support")]
pub use draw_quantile::with_crew_draw_quantile;
#[cfg(feature = "test-support")]
pub use selection_checkpoint::with_crew_selection_checkpoint;
#[cfg(feature = "test-support")]
pub use write_back::with_crew_backfill_checkpoint;
