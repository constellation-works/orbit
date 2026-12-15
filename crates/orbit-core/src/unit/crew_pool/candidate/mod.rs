//! Crew candidate pools, candidate selection with usage-pressure redraw, and
//! the task crew assignment with its durable provenance.

mod assignment;
mod pool;
mod redraw;

pub(crate) use assignment::{creation_crew_assignment, rerate_task_crew, task_crew_source};
pub use pool::workspace_complexity_crew_pools;
pub(crate) use pool::{
    auto_crew_pools_for_input, complexity_pool_candidates, configured_complexity_pool,
    dispatch_crew_pools, inspection_capable_default_crew, inspection_capable_pool,
    pool_health_crew_pools,
};
pub(in crate::unit::crew_pool) use pool::{
    capture_auto_crew_pools, pool_member_candidates, refresh_auto_crew_pools,
};
pub(in crate::unit::crew_pool) use redraw::auto_task_crew_candidates_before_model_access;
pub(crate) use redraw::{
    auto_task_crew_candidates, claimed_leaf_redrawn_crew, unheld_claimed_leaf_crew_candidates,
    unheld_task_crew_candidates, usage_pressure_redraw_view,
};
