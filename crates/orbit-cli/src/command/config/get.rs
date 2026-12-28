use clap::Args;
use orbit_core::Core;
use orbit_core::app::config::{Command, Outcome, exec};

use super::support::ConfigScopeArg;
use crate::command::{CommandOut, ExecuteCore};
use crate::output::config;

#[derive(Args)]
pub struct ConfigGetArgs {
    /// Dotted config.toml key, e.g. workflow.base_branch
    pub key: String,
    /// Config to read
    #[arg(long, value_enum, default_value_t = ConfigScopeArg::Effective)]
    pub scope: ConfigScopeArg,
}

impl ExecuteCore for ConfigGetArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let Outcome::Got(result) = exec(
            core,
            Command::Get {
                key: self.key.clone(),
                scope: self.scope.into(),
            },
        )?
        else {
            unreachable!("config get returned an unrelated outcome");
        };
        Ok(config::get_payload(&self.key, result).into())
    }
}
