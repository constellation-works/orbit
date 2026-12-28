//! Process entry for the `orbit` binary: parse argv, classify the command,
//! admit a generation, dispatch, and report the result.

mod classify;
mod discover;
mod finish;
pub(crate) mod forward_warning;
mod host_ssh;
mod old_names;
mod output_args;
pub(crate) mod resolved;
pub(super) mod run;
mod run_broker;

pub(crate) use discover::builtin_cli_command;

#[cfg(test)]
mod tests;
