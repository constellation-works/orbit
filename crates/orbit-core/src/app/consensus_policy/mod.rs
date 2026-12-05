//! The consensus app: `orbit consensus show` and `explain`, and the
//! classification every resident cycle write is logged with.
//!
//! Slice 1 of resident consensus classifies and logs. No call is held or
//! refused because of the lists.
//!
//! Tier: leaf. Names: none.

mod classify;
mod view;

use std::collections::BTreeMap;

use super::exec::{self, App, Operation};
use crate::Core;

pub(crate) use classify::classify_resident_write;
pub use view::{ConsensusExplanation, ConsensusLine, ConsensusView};

/// One consensus command.
pub enum Command {
    /// Print the effective table for `orbit consensus show`.
    Show,
    /// Classify one call for `orbit consensus explain`.
    Explain {
        /// The operation id.
        operation: String,
        /// The call's named input, as `name=value` words.
        inputs: Vec<String>,
    },
}

/// What a consensus command produced.
pub enum Outcome {
    /// The effective table.
    Shown(ConsensusView),
    /// The list one call lands in.
    Explained(ConsensusExplanation),
}

/// Canonical call inputs, by name.
type CallInputs = BTreeMap<String, String>;

struct ConsensusApp;

impl App for ConsensusApp {
    type Command = Command;
    type Outcome = Outcome;
    type Error = crate::Error;

    fn operation(command: &Self::Command) -> Operation {
        let subcommand = match command {
            Command::Show => "show",
            Command::Explain { .. } => "explain",
        };
        Operation::command("consensus", subcommand)
    }

    fn run(core: &Core, command: Self::Command) -> Result<Outcome, crate::Error> {
        let settings = core.runtime().consensus_settings();
        Ok(match command {
            Command::Show => Outcome::Shown(view::show(settings)),
            Command::Explain { operation, inputs } => {
                let inputs = view::parse_inputs(&operation, &inputs)?;
                Outcome::Explained(view::explain(settings, &operation, &inputs))
            }
        })
    }
}

/// Run one consensus command: authorize it, audit it and return its outcome.
pub fn exec(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
    exec::run::<ConsensusApp>(core, command)
}
