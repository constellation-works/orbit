//! Resident consensus policy, leader selection and shadow agreement.
//!
//! Tier: composing. Names: resident.

mod view;

use std::collections::BTreeMap;

use super::exec::{self, App, Operation};
use crate::Core;

pub use view::{ConsensusExplanation, ConsensusLine, ConsensusView};

/// One consensus command.
pub enum Command {
    /// Print the effective table for `orbit consensus show`.
    Show,
    /// Name the leader for a live seat.
    Lead(String),
    /// Report shadow agreement.
    Stats,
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
    /// New lease.
    LeaderNamed(orbit_store::ConsensusLease),
    /// Shadow agreement counts and shares.
    Stats(serde_json::Value),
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
            Command::Stats => {
                return Operation::command("consensus", "stats")
                    .require_native_operator("viewing shadow agreement requires the operator");
            }
            Command::Lead(seat) => {
                return Operation::command("consensus", "lead")
                    .target(Some("resident_seat"), Some(seat.clone()))
                    .require_native_operator("naming the leader requires the operator's terminal");
            }

            Command::Explain { .. } => "explain",
        };
        Operation::command("consensus", subcommand)
    }

    fn run(core: &Core, command: Self::Command) -> Result<Outcome, crate::Error> {
        if matches!(command, Command::Lead(_) | Command::Stats)
            && !matches!(core.caller(), exec::Caller::CommandLine)
        {
            return Err(orbit_common::OrbitError::CapabilityRefused(
                "leader selection and shadow agreement are available from the operator terminal"
                    .into(),
            ));
        }
        let settings = core.runtime().consensus_settings();
        Ok(match command {
            Command::Show => Outcome::Shown(view::show(settings)),
            Command::Lead(seat) => {
                let rt = core.runtime();
                let leader = super::resident::ConsensusLeader(rt);
                // Refuse an unnameable seat, including a shift past its
                // deadline, before any election is touched.
                leader.ensure_nameable(&seat, chrono::Utc::now())?;
                // The operator's choice ends any open election first, so a
                // deciding ballot cannot install a winner after the lease is
                // named; a ballot that lands first is overridden by the
                // lease written next. Hold the naming fence across both so a
                // new election cannot observe the pre-naming incumbent after
                // the withdrawal scan.
                let actor = rt.actor().resolve_write_label(None, None)?;
                let lease = leader.with_naming(|| {
                    super::resident::ConsensusReader(rt).end_elections(&actor)?;
                    #[cfg(feature = "test-support")]
                    super::resident::notify_operator_naming_withdrawal();
                    leader.name(&seat, chrono::Utc::now())
                })?;
                Outcome::LeaderNamed(lease)
            }
            Command::Stats => {
                Outcome::Stats(super::resident::ConsensusReader(core.runtime()).stats()?)
            }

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
