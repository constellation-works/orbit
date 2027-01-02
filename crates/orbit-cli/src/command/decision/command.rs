use clap::{Args, Subcommand};
use orbit_common::Env;
use orbit_common::governance::decision::DecisionVerb;
use orbit_core::Core;
use orbit_core::app::task::{self, Command, Input};
use serde_json::Value;
use std::path::Path;

use super::act::ActCommand;
use super::council::CouncilCommand;
use super::{
    answer, apply_tool, channel_list, channel_register, channel_revoke, channel_rotate_key, digest,
    list, raise, reverse, rule_auto, show, submit,
};
use crate::command::operation_args::Invocation;
use crate::command::{CommandOut, ExecuteCore};

#[derive(Args)]
#[command(about = orbit_common::governance::decision::DECISION.cli_about)]
pub struct DecisionCommand {
    #[command(subcommand)]
    pub command: DecisionSubcommand,
}

impl DecisionCommand {
    /// The registry verb this command runs, when it is one.
    pub(crate) fn operation(&self) -> Option<&Invocation<DecisionVerb>> {
        match &self.command {
            DecisionSubcommand::Operation(invocation) => Some(invocation),
            DecisionSubcommand::Act(_) | DecisionSubcommand::Council(_) => None,
        }
    }

    /// Run with the environment and global root `council on|off` reads the
    /// host's routines from.
    pub(crate) fn execute_in(self, core: &Core, env: &Env, global_root: &Path) -> CommandOut {
        match self.command {
            DecisionSubcommand::Act(act) => act.execute(core),
            DecisionSubcommand::Council(council) => council.execute_in(core, env, global_root),
            DecisionSubcommand::Operation(invocation) => invocation.execute(core),
        }
    }
}

#[derive(Subcommand)]
pub enum DecisionSubcommand {
    Act(ActCommand),
    Council(CouncilCommand),
    // Every other verb, derived from the decision operation registry.
    #[command(flatten)]
    Operation(Invocation<DecisionVerb>),
}

impl ExecuteCore for Invocation<DecisionVerb> {
    fn execute(self, core: &Core) -> CommandOut {
        let Invocation { spec, input } = self;
        let answer_text = input
            .get("answer")
            .and_then(Value::as_str)
            .map(str::to_string);
        let outcome = task::exec(core, Command::Decision(spec.verb, Input::new(input)))?;
        match spec.verb {
            DecisionVerb::List => list::render(outcome),
            DecisionVerb::Show => show::render(outcome),
            DecisionVerb::Raise => raise::render(outcome),
            DecisionVerb::Answer => answer::render(outcome, answer_text),
            DecisionVerb::Reverse => reverse::render(outcome),
            DecisionVerb::RuleAuto => rule_auto::render(outcome),
            DecisionVerb::Submit => submit::render(outcome),
            DecisionVerb::Digest => digest::render(outcome),
            DecisionVerb::ChannelRegister => channel_register::render(outcome),
            DecisionVerb::ChannelList => channel_list::render(outcome),
            DecisionVerb::ChannelRevoke => channel_revoke::render(outcome),
            DecisionVerb::ChannelRotateKey => channel_rotate_key::render(outcome),
            DecisionVerb::ApplyToolAllow => apply_tool::render_allow(outcome),
            DecisionVerb::ApplyToolRevoke => apply_tool::render_revoke(outcome),
            DecisionVerb::ApplyToolList => apply_tool::render_list(outcome),
        }
    }
}
