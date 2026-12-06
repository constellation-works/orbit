//! Shared scheduling domain. Core supplies sources and lifecycle adapters;
//! Store owns durability. This crate owns no clock, runtime or executor.
//! Deferrals use [`DeferredReason`] in process; its display preserves the reason
//! text stored in diagnostics and translated at the Core boundary.
#![cfg_attr(test, allow(clippy::expect_used, clippy::unwrap_used))]
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
// Extracted legacy projections retain their existing documentation coverage.
#![allow(missing_docs)]

pub mod auto_tasks;
pub mod checkpoint;
pub mod condition;
mod definition_directory;
pub mod delivery;
mod error;
mod excluded_prefix;
pub mod members;
pub mod review;
pub mod routines;

pub use error::{AutomationError, DeferredReason, automation_error_to_orbit};
