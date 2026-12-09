//! Protocol adapters that translate tool and engine-host requests into Core operations.

pub mod command;

#[cfg(feature = "test-support")]
pub mod engine_host;

#[cfg(not(feature = "test-support"))]
pub(crate) mod engine_host;

pub mod tool_execution;
pub(crate) mod tool_host;
