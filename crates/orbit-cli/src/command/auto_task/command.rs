//! The auto-task CLI, derived from the auto-task operation registry.
//!
//! Flags, help text and input projection are declared once in
//! `orbit_common::governance::auto_task::operations`; the clap tree is the
//! noun-agnostic adapter in [`super::super::operation_args`]. Every verb runs
//! through the tool, including the CLI-only ones. `enable` and `disable` are
//! the two commands over the one toggle operation.
//!
//! What stays here is CLI-specific: [`prepare`] composes the per-field flags
//! into the tool's structured fields, and [`render`] builds the text output.
//! Both are exhaustive matches on [`AutoTaskVerb`].

use clap::{ArgMatches, Args, Command as ClapCommand, FromArgMatches, Subcommand};
use orbit_common::governance::auto_task::AutoTaskVerb;
use orbit_common::governance::operation::OperationVerb;
use orbit_core::Core;
use orbit_core::app::auto_task::{self, Command, Input};
use serde_json::{Map, Value, json};

use super::prepare::prepare;
use super::render::render;
use crate::command::operation_args::Invocation;
use crate::command::{CommandOut, ExecuteCore};

#[derive(Args)]
#[command(about = orbit_common::governance::auto_task::AUTO_TASK.cli_about)]
pub struct AutoTaskCommand {
    #[command(subcommand)]
    pub command: AutoTaskInvocation,
}

impl ExecuteCore for AutoTaskCommand {
    fn execute(self, core: &Core) -> CommandOut {
        let Invocation { spec, mut input } = self.command.invocation;
        let filter = prepare(spec.verb, &mut input)?;
        let name = input
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let value = if spec.verb == AutoTaskVerb::List {
            let include_inactive_plugins = input
                .get("include_inactive_plugins")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            auto_task::exec(
                core,
                Command::CliList {
                    include_inactive_plugins,
                },
            )?
            .into_value()
        } else {
            auto_task::exec(core, Command::Operation(spec.verb, Input::new(input)))?.into_value()
        };
        render(spec.verb, &name, value, filter)
    }
}

/// One parsed auto-task command: its registry operation and the name typed
/// for it.
pub struct AutoTaskInvocation {
    invocation: Invocation<AutoTaskVerb>,
    /// `enable` or `disable`, which the toggle operation does not name.
    state_command: Option<&'static str>,
}

impl AutoTaskInvocation {
    fn toggle(command: &'static str, state: &str, name: String, dry_run: bool) -> Self {
        let mut input = Map::new();
        input.insert("name".into(), json!(name));
        input.insert("state".into(), json!(state));
        if dry_run {
            input.insert("dry_run".into(), json!(true));
        }
        Self {
            invocation: Invocation {
                spec: AutoTaskVerb::Toggle.spec(),
                input,
            },
            state_command: Some(command),
        }
    }

    pub(crate) fn invocation(&self) -> &Invocation<AutoTaskVerb> {
        &self.invocation
    }

    /// The audit `subcommand` label: the command as typed.
    pub(crate) fn audit_subcommand(&self) -> String {
        self.state_command
            .map_or_else(|| self.invocation.audit_subcommand(), str::to_owned)
    }
}

impl Subcommand for AutoTaskInvocation {
    fn augment_subcommands(cmd: ClapCommand) -> ClapCommand {
        Invocation::<AutoTaskVerb>::augment_subcommands(cmd)
            .subcommand(EnableArgs::augment_args(ClapCommand::new("enable")))
            .subcommand(DisableArgs::augment_args(ClapCommand::new("disable")))
    }

    fn augment_subcommands_for_update(cmd: ClapCommand) -> ClapCommand {
        Self::augment_subcommands(cmd)
    }

    fn has_subcommand(name: &str) -> bool {
        matches!(name, "enable" | "disable") || Invocation::<AutoTaskVerb>::has_subcommand(name)
    }
}

impl FromArgMatches for AutoTaskInvocation {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        match matches.subcommand() {
            Some(("enable", leaf)) => EnableArgs::from_arg_matches(leaf)
                .map(|args| Self::toggle("enable", "on", args.name, args.dry_run)),
            Some(("disable", leaf)) => DisableArgs::from_arg_matches(leaf)
                .map(|args| Self::toggle("disable", "off", args.name, false)),
            _ => Invocation::from_arg_matches(matches).map(|invocation| Self {
                invocation,
                state_command: None,
            }),
        }
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

/// Enable a definition
#[derive(Args)]
struct EnableArgs {
    /// Definition name
    name: String,
    /// For a condition definition: preview the effect without enabling it
    #[arg(long)]
    dry_run: bool,
}

/// Disable a definition (the kill-switch; it is kept, not removed)
#[derive(Args)]
struct DisableArgs {
    /// Definition name
    name: String,
}
