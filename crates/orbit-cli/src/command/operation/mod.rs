//! Command operation declarations, registry, and clap adapter.

pub mod args;
mod plugin;
mod registry;
mod run;
mod spec;
mod task;
mod workspace;

pub use spec::*;
