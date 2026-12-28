use clap::Args;
use orbit_core::Core;
use orbit_core::app::plugin::{Command, Outcome, exec};

use super::support;
use super::support::{host_state, plugin_record, state_reason};
use crate::command::{CommandOut, ExecuteCore, Payload};
use crate::output::common::color;
use crate::output::common::color::Domain;

#[derive(Args)]
pub struct PluginListArgs {}

impl ExecuteCore for PluginListArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let Outcome::Listed(plugins) = exec(core, Command::List)? else {
            unreachable!("plugin command returned an unrelated outcome");
        };
        let records = plugins.iter().map(plugin_record).collect::<Vec<_>>();

        use crate::output::common::table::Cell;
        use crate::output::common::table::{Column, Table};
        let mut table = Table::new(vec![
            Column::new("NAME").fixed(),
            Column::new("VERSION").fixed(),
            Column::new("HOST").fixed(),
            Column::new("STATUS").fixed(),
            Column::new("TOOLS").fixed(),
            Column::new("AGENT TOOLS"),
            Column::new("DETAILS"),
        ])
        .empty_message("no plugins installed or pinned");
        for plugin in &plugins {
            table.add_row(vec![
                Cell::new(&plugin.name),
                Cell::new(&plugin.version),
                Cell::new(host_state(plugin)),
                color::cell(plugin.status.as_str(), Domain::JobState),
                Cell::new(plugin.tools.len().to_string()),
                Cell::new(support::declared_agent_tool_names(plugin)),
                Cell::new(state_reason(plugin).unwrap_or_default()),
            ]);
        }
        Ok(Payload::list(records, table).into())
    }
}
