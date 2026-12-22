use clap::Args;
use orbit_common::governance::experiment::ExperimentVerb;
use orbit_core::Core;
use orbit_core::app::experiment::{self, Command, Input};

use super::{delete, list, readout, support};
use crate::command::operation_args::Invocation;
use crate::command::{CommandOut, ExecuteCore, Payload};
use crate::output::common::payload::Block;

#[derive(Args)]
#[command(about = orbit_common::governance::experiment::EXPERIMENT.cli_about)]
pub struct ExperimentCommand {
    #[command(subcommand)]
    pub command: Invocation<ExperimentVerb>,
}

impl ExecuteCore for ExperimentCommand {
    fn execute(self, core: &Core) -> CommandOut {
        let Invocation { spec, input } = self.command;
        let value =
            experiment::exec(core, Command::new(spec.verb, Input::new(input)))?.into_value();
        let blocks = match spec.verb {
            ExperimentVerb::Assign => vec![Block::text(value.to_string())],
            ExperimentVerb::Delete => delete::blocks(&value),
            ExperimentVerb::List => list::blocks(&value),
            ExperimentVerb::Readout => readout::blocks(&value),
            ExperimentVerb::Create
            | ExperimentVerb::Update
            | ExperimentVerb::Clone
            | ExperimentVerb::Start
            | ExperimentVerb::Pause
            | ExperimentVerb::Resume
            | ExperimentVerb::Reweight
            | ExperimentVerb::Conclude
            | ExperimentVerb::Abandon
            | ExperimentVerb::Show => support::experiment_blocks(&value),
        };
        let records = matches!(spec.verb, ExperimentVerb::List)
            .then(|| value["experiments"].as_array().cloned().unwrap_or_default());
        let payload = Payload::blocks(value, blocks);
        Ok(match records {
            Some(records) => payload.with_records(records),
            None => payload,
        }
        .into())
    }
}
