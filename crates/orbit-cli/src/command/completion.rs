use clap::{Args, Command, CommandFactory, ValueEnum};
use serde_json::Value;

use crate::command::{Cli, CommandOut, Payload};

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
            Box::new(move |_sink, output| {
                let mut command = Cli::command();
                let script = generate_script(shell, &mut command);
                output.write_all(&script).map_err(|error| {
                    orbit_common::OrbitError::Execution(format!(
                        "could not write shell completion script: {error}"
                    ))
                })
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
