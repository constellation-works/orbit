//! The experiment app: define, run and read experiments.
//!
//! [`Command`] is a verb of the experiment noun in the operation registry
//! (`orbit_common::governance::experiment`) with its fields, named and typed as
//! the verb's spec declares; its [`Outcome`] carries the JSON that spec
//! documents.
//!
//! A command from a surface still runs through the generic tool entry, which
//! checks the fields against the spec, decides the tool row and reaches the
//! experiment tool handler. The handler calls [`exec`] again from inside that
//! entry, and that call runs the flow.
//!
//! Tier: composing. Names: task, run, codebase, agent, crew_memory.

mod assignment;

mod capture;

mod dashboard;

mod definition;

mod distributed_port;

mod job_port;

mod lifecycle;

mod memory_arm;

mod operation;

mod overlay;

mod enrollment;

mod promotion;

mod readout;

mod record;

mod run_policy;

mod skill;

mod tag_instruction_port;

mod task_port;

mod view;

use chrono::{DateTime, Datelike, Days, Utc};
use orbit_common::OrbitError;
use orbit_common::governance::experiment::ExperimentVerb;
use serde_json::Value;
use std::marker::PhantomData;

use super::exec::{self, App, Operation};
use super::tool_call;
use crate::Core;

pub use super::tool_call::Input;
pub(crate) use capture::validate_claimed_experiment_capture;
pub use definition::{EXPERIMENT_COMPLEXITIES, experiment_metric_names, step_local_metric_names};
pub(crate) use distributed_port::DistributedPort;
pub use enrollment::ExperimentProgress;
pub(crate) use job_port::JobPort;
pub use lifecycle::{ExperimentActor, ExperimentChange, ExperimentDefinitionInput};
use lifecycle::{clone_experiment, delete_experiment, experiment_views};
pub(crate) use memory_arm::running_memory_experiments;
pub(crate) use overlay::experiment_overlays_for_activity;
pub use readout::ExperimentReadout;
pub(crate) use tag_instruction_port::TagInstructionPort;
pub(crate) use task_port::TaskPort;
pub use view::{ExperimentArmView, ExperimentEventView, ExperimentView};

#[cfg(not(feature = "test-support"))]
use assignment::force_experiment_assignment;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use assignment::{force_experiment_assignment, task_experiments};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use lifecycle::{change_experiment, create_experiment, experiment_view, update_experiment};
#[cfg(not(feature = "test-support"))]
pub(crate) use lifecycle::{
    change_experiment, create_experiment, experiment_view, update_experiment,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use memory_arm::crew_memory_experiment_running;
#[cfg(not(feature = "test-support"))]
pub(crate) use memory_arm::crew_memory_experiment_running;
pub(crate) use memory_arm::task_in_memory_arm;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use readout::experiment_readout;
#[cfg(not(feature = "test-support"))]
pub(crate) use readout::experiment_readout;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use record::{assign_experiments, write_experiment};

/// Experiments that may run at once in one workspace.
///
/// The former `experiments.max_running` default, fixed when the key was removed [ORB-22808].
pub const EXPERIMENTS_MAX_RUNNING: u32 = 3;

/// Share of a treatment arm's settled tasks that must have received its
/// treatment; below it, a readout gives no verdict.
///
/// The former `experiments.min_delivered_rate` default, fixed when the key was removed [ORB-22808].
pub(crate) const EXPERIMENTS_MIN_DELIVERED_RATE: f64 = 0.9;

type ExperimentFlow<'a, T> = dyn FnOnce(&Core) -> Result<T, OrbitError> + 'a;

/// One experiment operation and the flow that produces its typed result.
pub struct Command<'a, T = Value> {
    operation: Operation,
    flow: Box<ExperimentFlow<'a, T>>,
}

impl Command<'_, Value> {
    /// The command for `verb`, called with `input`.
    pub fn new(verb: ExperimentVerb, input: Input) -> Self {
        Self {
            // The generic tool entry decides the tool row.
            operation: Operation::of(verb, &input.fields).without_tool_row(),
            flow: Box::new(move |core| {
                tool_call::run(core, verb, input, |runtime, input, caller| {
                    operation::dispatch(
                        runtime,
                        verb,
                        input,
                        caller.agent.as_deref(),
                        caller.model.as_deref(),
                    )
                })
            }),
        }
    }
}

/// What a command produced: the verb's documented JSON or a dashboard model.
pub struct Outcome<T = Value>(T);

impl<T> Outcome<T> {
    /// The value this outcome carries.
    pub fn into_value(self) -> T {
        self.0
    }
}

/// Why an experiment command failed.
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

struct ExperimentApp<'a, T>(PhantomData<&'a T>);

impl<'a, T: 'a> App for ExperimentApp<'a, T> {
    type Command = Command<'a, T>;
    type Outcome = Outcome<T>;
    type Error = Error;

    fn operation(command: &Self::Command) -> Operation {
        command.operation.clone()
    }

    fn run(core: &Core, command: Self::Command) -> Result<Self::Outcome, Error> {
        Ok(Outcome((command.flow)(core)?))
    }
}

/// Run one experiment command: authorize it, audit it and return its outcome.
pub fn exec<'a, T: 'a>(core: &Core, command: Command<'a, T>) -> Result<Outcome<T>, crate::Error> {
    exec::run::<ExperimentApp<'a, T>>(core, command)
}

/// Use the four-digit RFC 3339 calendar shared by the API and the dashboard.
fn experiment_horizon_at(start: DateTime<Utc>, days: u32) -> Option<DateTime<Utc>> {
    start
        .checked_add_days(Days::new(u64::from(days)))
        .filter(|end| days > 0 && (1..=9999).contains(&end.year()))
}
