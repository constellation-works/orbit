//! `orbit clock` — inspect, control, and manually tick the host scheduler.

mod command;
mod install;
mod repair;
pub(crate) mod tick;

pub(crate) use command::{ClockCommand, ClockSubcommand};
pub(crate) use install::ClockInstallArgs;
pub(crate) use tick::ClockTickArgs;

#[cfg(test)]
mod tests;
