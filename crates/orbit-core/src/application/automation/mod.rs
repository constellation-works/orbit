//! Core composition of source facts, existing lifecycle actions and evidence.

mod after_landing;
mod auto_task_port;
mod board_port;
mod consumer_states;
mod deadline;
mod direct;
mod evaluation;
pub(crate) mod incidents;
mod inspect;
mod job_port;
mod ownership;
mod pilot_presence;
mod pilot_reservation;
mod pins;
pub(crate) mod preparation;
pub mod projection;
mod provider;
mod recovery;
mod reset;
mod review_port;
mod source_cache;
pub(crate) mod stall;

use crate::OrbitRuntime;
pub(crate) use after_landing::minted_review_crew;
pub(crate) use after_landing::review_crew_overrides_definition;
pub use after_landing::{AfterLandingHealth, AfterLandingSource};
pub(crate) use after_landing::{after_landing_health, after_landing_switch};
pub(crate) use auto_task_port::AutomationAutoTaskPort;
pub(crate) use board_port::AutomationBoardPort;
pub(crate) use consumer_states::for_each_workspace_consumer_state;
pub(crate) use deadline::expiring_frozen_batch_tasks;
pub(crate) use direct::record_direct_landing_intent;
use evaluation::{auto_task_action_liveness, auto_task_admission_deferral};
pub use evaluation::{evaluate_auto_task, evaluate_routine};
pub(crate) use evaluation::{evaluate_auto_task_with_cache, evaluate_routine_with_cache};
pub(crate) use inspect::inspect_routine_with_cache;
pub use inspect::{
    UnadmittableDefinition, UnresolvableBranch, WedgedConsumer, inspect_routine,
    unadmittable_delivery_definitions, unresolvable_delivery_branches, wedged_delivery_consumers,
};
pub(crate) use inspect::{
    delivery_ownership_refusal, inspect_auto_task, inspect_auto_task_with_open_instance,
};
use orbit_common::OrbitError;
pub use orbit_types::workflow::automation::COVERAGE_ARTIFACT;
pub(crate) use ownership::resolve as resolve_delivery_ownership;
pub(crate) use pilot_reservation::reserve as reserve_pilot_run_tasks;
pub use pins::{AttemptPinCleanup, pin_attempt_source, release_unreferenced_attempt_pins};
pub(crate) use pins::{Owner as PinOwner, pin as pin_attempt, release as release_attempt_pin};
pub(crate) use provider::{
    association as provider_association, group as group_provider_deliveries,
};
pub(crate) use recovery::recover_auto_task;
#[cfg(feature = "test-support")]
pub use reset::probe_hook::with_reset_probe_hook;
pub use reset::{ConsumerTeardown, reset_auto_task};
pub(crate) use reset::{consumer_teardown_refusals, tear_down_auto_task_consumer};
pub(crate) use review_port::AutomationReviewPort;
pub(crate) use source_cache::SourceCache;
pub use stall::{StalledConsumer, stalled_consumers, stalled_minutes};

#[cfg(test)]
mod tests;

/// Identity is machine/workspace-qualified in the authoritative host database.
pub fn consumer_key(runtime: &OrbitRuntime, kind: &str, name: &str) -> Result<String, OrbitError> {
    let machine = runtime.automation_machine_identity().ok_or_else(|| {
        OrbitError::InvalidInput(
            "delivery automation requires a registered machine identity".into(),
        )
    })?;
    Ok(format!(
        "{machine}/{}/{kind}/{name}",
        runtime.workspace_id()?
    ))
}
