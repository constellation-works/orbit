//! The agent scorecard CLI, derived from the agents operation registry.
//!
//! The verbs call the read-only `orbit.agents.*` tools, so `--json` is the
//! payload the dashboard's Agents view reads. What is left here is the text
//! rendering: one row per crew and model for `scorecard`, one row's terms
//! with the tasks behind every count for `show`, and one row per recorded
//! required-check failure for `ci-failures`.

mod ci_failures;
mod command;
mod scorecard;
mod show;
mod support;

pub use command::{AgentsCommand, AgentsSubcommand};
