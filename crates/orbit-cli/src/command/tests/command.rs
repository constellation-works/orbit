use clap::CommandFactory;
use orbit_types::plugin::RESERVED_CLI_COMMANDS;

use crate::command::Cli;

#[test]
fn reserved_names_cover_cli_commands_and_aliases() {
    let cli = Cli::command();
    for command in cli.get_subcommands() {
        for name in std::iter::once(command.get_name()).chain(command.get_all_aliases()) {
            assert!(
                RESERVED_CLI_COMMANDS.contains(&name),
                "CLI command or alias {name:?} must be reserved for plugin validation"
            );
        }
    }
}
