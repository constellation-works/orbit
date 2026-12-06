//! Subsystems shared by apps that have no command surface of their own.

pub(crate) mod admission;

pub mod backlog_forecast;

pub mod crew_pool;

pub mod distributed;

pub(crate) mod friction;

pub mod landing;

pub(crate) mod managed_asset;

pub(crate) mod pull_drain;

pub(crate) mod routine_sweep_lock;

pub(crate) mod sweep_filing;

pub mod workspace_auto;
