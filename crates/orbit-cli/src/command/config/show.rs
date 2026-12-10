use clap::Args;
use orbit_core::Core;
use orbit_core::app::config::{Command, Outcome, exec};

use super::support::ConfigScopeArg;
use crate::command::{CommandOut, ExecuteCore};
use crate::output::config::ConfigShowDetail;

#[derive(Args)]
pub struct ConfigShowArgs {
    /// Read the layered effective config, or resolve one file in isolation
    ///
    /// Resolving one file includes built-in defaults for keys that file omits.
    #[arg(long, value_enum, default_value_t = ConfigScopeArg::Effective)]
    pub scope: ConfigScopeArg,
    /// List every key, including unconfigured advanced keys and unset sections
    ///
    /// Also shows the Paths, Crew purposes and Review summaries.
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
        Ok(crate::output::config::show_payload(*shown, detail).into())
    }
}
