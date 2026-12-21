//! Supervised Git commands for host delivery and workspace recovery.
//!
//! Callers select a Git operation and its remaining budget. This module applies
//! a single child environment and launch policy, including on raw byte reads.

mod command;
mod local;

pub use command::{Command, Outcome, failure_error, timeout_error};
pub use local::{IndexChange, Rewrite, literal_pathspec, remove_cached};
