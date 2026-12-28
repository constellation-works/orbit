use clap::{Args, Command, ValueEnum};
use serde_json::Value;

use crate::command::{CommandOut, Payload};

/// Generate a static shell completion script for Orbit's command tree.
#[derive(Args)]
pub struct CompletionCommand {
    /// Shell whose completion script to generate.
    #[arg(value_enum, value_name = "shell")]
    shell: CompletionShell,
}

impl CompletionCommand {
    pub(crate) fn execute(self) -> CommandOut {
        let shell = self.shell.into();
        // A completion script is an executable artifact, so it stays raw in
        // stdout even when a caller selected a structured output mode.
        Ok(Payload::stream(
            Value::Null,
            Box::new(move |_sink, output, _ready| {
                let mut command = crate::entry::builtin_cli_command();
                let script = generate_script(shell, &mut command);
                // A closed stdout pipe is an early exit, not a command
                // failure (spec §5): exit 0 silently. Any other write
                // failure still reports a diagnostic.
                if let Err(error) = output.write_all(&script) {
                    if crate::output::common::pipe::is_broken_pipe(&error) {
                        return Ok(());
                    }
                    return Err(orbit_common::OrbitError::Execution(format!(
                        "could not write shell completion script: {error}"
                    )));
                }
                if let Err(error) = output.flush() {
                    if crate::output::common::pipe::is_broken_pipe(&error) {
                        return Ok(());
                    }
                    return Err(orbit_common::OrbitError::Execution(format!(
                        "could not write shell completion script: {error}"
                    )));
                }
                Ok(())
            }),
        )
        .into())
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CompletionShell {
    #[value(name = "bash")]
    Bash,
    #[value(name = "zsh")]
    Zsh,
    #[value(name = "fish")]
    Fish,
}

impl From<CompletionShell> for clap_complete::Shell {
    fn from(shell: CompletionShell) -> Self {
        match shell {
            CompletionShell::Bash => Self::Bash,
            CompletionShell::Zsh => Self::Zsh,
            CompletionShell::Fish => Self::Fish,
        }
    }
}

fn generate_script(shell: clap_complete::Shell, command: &mut Command) -> Vec<u8> {
    let mut script = Vec::new();
    clap_complete::generate(shell, command, "orbit", &mut script);
    script
}
