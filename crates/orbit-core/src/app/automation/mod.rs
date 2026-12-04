//! The automation app: explain a delivery automation, clear a stalled
//! condition, and read a consumer's persisted state and coverage evidence.
//!
//! [`Command::Operation`] is a verb of the automation noun in the operation
//! registry (`orbit_common::governance::automation`) with its fields, named
//! and typed as the verb's spec declares; its [`Outcome`] carries the JSON
//! that spec documents.
//!
//! A registry command from a surface still runs through the generic tool
//! entry, which checks the fields against the spec, decides the tool row and
//! reaches the automation tool handler. The handler calls [`exec`] again from
//! inside that entry, and that call runs the flow. The two dashboard reads
//! have no registry verb and no tool: they read the store directly.
//!
//! The flows beside those commands are the Core composition of source facts,
//! existing lifecycle actions and evidence.
//!
//! Tier: core. Names: task, run.

mod after_landing;

mod auto_task_port;

mod board_port;

pub(crate) mod condition;

mod consumer_states;

mod deadline;

mod direct;

mod evaluation;

mod explain;

pub(crate) mod incidents;

mod inspect;

mod job_port;

pub(crate) mod members;

mod notice_port;

mod operation;

mod ownership;

mod pilot_presence;

mod pilot_reservation;

mod pins;

mod preparation;

mod projection;

mod provider;

mod read;

mod recovery;

mod reset;

mod resident_port;

mod review_port;

pub(crate) mod source;

mod source_cache;

mod stall;

pub(crate) mod task;

use orbit_common::OrbitError;
use orbit_common::governance::automation::AutomationVerb;
use serde_json::Value;

use super::exec::{self, App, Operation};
use super::tool_call;
use crate::Core;
use crate::OrbitRuntime;
use evaluation::{auto_task_action_liveness, auto_task_admission_deferral};

pub use super::tool_call::Input;
pub(crate) use after_landing::{
    AfterLandingHealth, after_landing_health, after_landing_switch, auto_task_enabled,
    minted_review_crew, review_crew_overrides_definition,
};
pub(crate) use auto_task_port::AutomationAutoTaskPort;
pub(crate) use board_port::AutomationBoardPort;
pub(crate) use condition::{
    auto_task_condition_listing, auto_task_enable_preview, clear_condition_stall,
    routine_condition_listing,
};
pub(crate) use consumer_states::for_each_workspace_consumer_state;
pub(crate) use deadline::expiring_frozen_batch_tasks;
pub(crate) use direct::record_direct_landing_intent;
pub(crate) use evaluation::{evaluate_auto_task_with_cache, evaluate_routine_with_cache};
pub(crate) use inspect::{
    delivery_ownership_refusal, inspect_auto_task, inspect_auto_task_with_open_instance,
    inspect_routine_with_cache, unadmittable_delivery_definitions, unresolvable_delivery_branches,
    wedged_delivery_consumers,
};
pub(crate) use job_port::JobPort;
pub(crate) use notice_port::AutomationNoticePort;
pub(crate) use ownership::resolve as resolve_delivery_ownership;
pub(crate) use pilot_presence::task_pilot_warning;
pub(crate) use pilot_reservation::reserve as reserve_pilot_run_tasks;
pub(crate) use pins::{Owner as PinOwner, pin as pin_attempt, release as release_attempt_pin};
pub(crate) use preparation::{FootprintPilots, active_task_pilot_preparations};
pub(crate) use provider::{
    association as provider_association, group as group_provider_deliveries,
};
pub(crate) use recovery::recover_auto_task;
pub(crate) use reset::{
    ConsumerTeardown, consumer_teardown_refusals, tear_down_auto_task_consumer,
};
pub(crate) use resident_port::{
    AutomationResidentPort, DueMandate, MandateDue, MandateEvaluationMode,
};
pub(crate) use review_port::AutomationReviewPort;
pub(crate) use source_cache::SourceCache;
pub(crate) use stall::stalled_minutes;
pub(crate) use task::{TaskPort, accepted_action_coverage};
// Surface re-exports: what the CLI, dashboard and composition name from this subject.
pub use condition::{
    ConditionChainLink, ConditionEnablePreview, ConditionFireView, ConditionListing,
    ConditionStallCleared, ConditionStatus,
};
pub use explain::{AutomationExplain, ConditionExplain, JobStepsExplain, explain_automation};
pub use pins::AttemptPinCleanup;
pub use projection::automation_summary;

#[cfg(not(feature = "test-support"))]
pub(crate) use evaluation::evaluate_auto_task;
#[cfg(not(feature = "test-support"))]
pub(crate) use pins::release_unreferenced_attempt_pins;
#[cfg(not(feature = "test-support"))]
pub(crate) use reset::reset_auto_task;
#[cfg(not(feature = "test-support"))]
pub(crate) use stall::stalled_consumers;
// Fixture re-exports: what integration fixtures drive directly.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use evaluation::{evaluate_auto_task, evaluate_routine};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use inspect::inspect_routine;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use pins::{pin_attempt_source, release_unreferenced_attempt_pins};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use reset::probe_hook::with_reset_probe_hook;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use reset::reset_auto_task;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use stall::stalled_consumers;

/// What the automation app can be asked to do.
pub enum Command {
    /// One registry verb and the fields it is called with.
    Operation(AutomationVerb, Input),
    /// Read the persisted membership state of one delivery consumer.
    State(Consumer),
    /// Read the evidence one consumer accepted for `batch`.
    Evidence {
        /// The consumer that accepted the batch.
        consumer: Consumer,
        /// The accepted batch's id.
        batch: String,
    },
}

/// One delivery consumer of this workspace on this machine.
pub struct Consumer {
    /// `auto-task` or `routine`.
    pub kind: String,
    /// The definition's name.
    pub name: String,
}

/// What a command produced.
pub enum Outcome {
    /// The JSON a registry verb's spec documents.
    Value(Value),
    /// The consumer's persisted state, if it has any.
    State(Option<Value>),
    /// The accepted evidence document, if the batch has a receipt.
    Evidence(Option<Vec<u8>>),
}

impl Outcome {
    /// The JSON a registry verb answered with; null for a dashboard read.
    pub fn into_value(self) -> Value {
        match self {
            Self::Value(value) => value,
            Self::State(_) | Self::Evidence(_) => Value::Null,
        }
    }
}

/// Why an automation command failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A flow, or the tool entry in front of it, refused or failed the
    /// command.
    #[error(transparent)]
    Flow(#[from] OrbitError),
}

impl From<Error> for crate::Error {
    fn from(error: Error) -> Self {
        match error {
            Error::Flow(error) => error,
        }
    }
}

struct AutomationApp;

impl App for AutomationApp {
    type Command = Command;
    type Outcome = Outcome;
    type Error = Error;

    fn operation(command: &Command) -> Operation {
        match command {
            // The generic tool entry decides the tool row.
            Command::Operation(verb, input) => {
                Operation::of(*verb, &input.fields).without_tool_row()
            }
            Command::State(_) => Operation::dashboard_read("automation", "state"),
            Command::Evidence { .. } => Operation::dashboard_read("automation", "evidence"),
        }
    }

    fn run(core: &Core, command: Command) -> Result<Outcome, Error> {
        Ok(match command {
            Command::Operation(verb, input) => Outcome::Value(tool_call::run(
                core,
                verb,
                input,
                |runtime, input, _caller| operation::dispatch(runtime, verb, input),
            )?),
            Command::State(consumer) => Outcome::State(read::state(core.runtime(), &consumer)?),
            Command::Evidence { consumer, batch } => {
                Outcome::Evidence(read::evidence(core.runtime(), &consumer, &batch)?)
            }
        })
    }
}

/// Run one automation command: authorize it, audit it and return its outcome.
pub fn exec(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
    exec::run::<AutomationApp>(core, command)
}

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

#[cfg(test)]
mod tests;
