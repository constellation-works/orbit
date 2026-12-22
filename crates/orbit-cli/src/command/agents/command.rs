use clap::{Args, Subcommand};
use orbit_common::governance::agents::AgentsVerb;
use orbit_core::Core;
use orbit_core::app::agent::{self, Command, Input};

use super::{ci_failures, scorecard, show};
use crate::command::operation_args::Invocation;
use crate::command::{CommandOut, ExecuteCore, Payload};

#[derive(Args)]
#[command(about = orbit_common::governance::agents::AGENTS.cli_about)]
pub struct AgentsCommand {
    #[command(subcommand)]
    pub command: AgentsSubcommand,
}

impl ExecuteCore for AgentsCommand {
    fn execute(self, core: &Core) -> CommandOut {
        match self.command {
            AgentsSubcommand::Operation(invocation) => {
                let Invocation { spec, input } = invocation;
                let value = agent::exec(core, Command::Operation(spec.verb, Input::new(input)))?
                    .into_value()?;
                let blocks = match spec.verb {
                    AgentsVerb::Scorecard => scorecard::blocks(&value),
                    AgentsVerb::Show => show::blocks(&value),
                    AgentsVerb::CiFailures => ci_failures::blocks(&value),
                };
                let records = matches!(spec.verb, AgentsVerb::CiFailures)
                    .then(|| value["records"].as_array().cloned().unwrap_or_default());
                let payload = Payload::blocks(value, blocks);
                Ok(match records {
                    Some(records) => payload.with_records(records),
                    None => payload,
                }
                .into())
            }
        }
    }
}

#[derive(Subcommand)]
pub enum AgentsSubcommand {
    // Scorecard, show and ci-failures, derived from the agents operation registry.
    #[command(flatten)]
    Operation(Invocation<AgentsVerb>),
}
