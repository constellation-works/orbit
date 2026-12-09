//! The remote-command app: execute one explicit-argv command in an explicit
//! working directory (`orbit.command.exec`).
//!
//! Tier: leaf. Names: none.

mod flow;

use serde_json::Value;

use super::exec::{self, App, Operation};
use crate::Core;

/// What the remote-command app can be asked to do.
pub enum Command {
    /// Execute one command as an explicit `argv` array in a confined
    /// working directory.
    Exec {
        /// Raw JSON tool input (`argv`, `working_directory`, optional
        /// `claim_token` and `timeout_ms`).
        input: Value,
        /// Optional agent override for actor attribution.
        agent: Option<String>,
        /// Optional model override for actor attribution.
        model: Option<String>,
    },
}

/// What a remote-command operation produced.
pub enum Outcome {
    /// The JSON execution result returned by `orbit.command.exec`.
    Value(Value),
}

impl Outcome {
    /// Unwrap the JSON execution result.
    pub fn into_value(self) -> Value {
        match self {
            Self::Value(value) => value,
        }
    }
}

struct RemoteCommandApp;

impl App for RemoteCommandApp {
    type Command = Command;

    type Outcome = Outcome;

    type Error = crate::Error;

    fn operation(command: &Self::Command) -> Operation {
        match command {
            Command::Exec { .. } => Operation::command("command", "exec"),
        }
    }

    fn run(core: &Core, command: Self::Command) -> Result<Self::Outcome, Self::Error> {
        match command {
            Command::Exec {
                input,
                agent,
                model,
            } => flow::exec(core.runtime().stored(), input, agent, model).map(Outcome::Value),
        }
    }
}

/// Authorize, audit and run one remote-command operation.
pub fn exec(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
    exec::run::<RemoteCommandApp>(core, command)
}
