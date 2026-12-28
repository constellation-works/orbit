//! `orbit clock` — inspect, control, and manually tick the host scheduler.

mod command;
mod install;
mod repair;
pub(crate) mod tick;

pub use command::{ClockCommand, ClockSubcommand};
pub use install::ClockInstallArgs;
pub use tick::ClockTickArgs;

#[cfg(test)]
mod tests;
