//! Subsystems shared by apps that have no command surface of their own.

pub(crate) mod admission;

pub mod backlog_forecast;

// Surfaces outside the crate reach parts of the drain only under
// `test-support`, as when it was an `application` module.
#[cfg_attr(not(feature = "test-support"), allow(dead_code, unused_imports))]
pub mod distributed;

pub mod landing;

pub(crate) mod managed_asset;

pub(crate) mod pull_drain;

pub(crate) mod sweep_filing;

pub mod workspace_auto;
