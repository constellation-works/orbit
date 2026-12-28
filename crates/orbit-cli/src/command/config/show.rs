use clap::Args;
use orbit_core::Core;
use orbit_core::app::config::{Command, Outcome, exec};

use super::support::ConfigScopeArg;
use crate::command::{CommandOut, ExecuteCore};
use crate::output::config;
use crate::output::config::ConfigShowDetail;

#[derive(Args)]
pub struct ConfigShowArgs {
    /// Config to read
    #[arg(long, value_enum, default_value_t = ConfigScopeArg::Effective)]
    pub scope: ConfigScopeArg,
    /// List every key, including unconfigured and unset ones
    #[arg(long, visible_alias = "advanced")]
    pub all: bool,
}

impl ExecuteCore for ConfigShowArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let Outcome::Shown(shown) = exec(
            core,
            Command::Show {
                scope: self.scope.into(),
            },
        )?
        else {
            unreachable!("config show returned an unrelated outcome");
        };
        let detail = if self.all {
            ConfigShowDetail::Full
        } else {
            ConfigShowDetail::Summary
        };
        Ok(config::show_payload(*shown, detail).into())
    }
}
