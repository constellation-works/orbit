//! Subsystems shared by apps that have no command surface of their own.

pub(crate) mod admission;
pub mod backlog_forecast;
pub(crate) mod change_watch;
pub mod crew_pool;
pub mod distributed;
pub(crate) mod executor;
pub(crate) mod friction;
pub mod host_label;
pub mod landing;
pub(crate) mod managed_asset;
pub(crate) mod pull_drain;
pub(crate) mod routine_sweep_lock;
pub(crate) mod seeding_policy;
pub(crate) mod statistics;
pub(crate) mod store_opener;
pub(crate) mod sweep_filing;
pub(crate) mod tag_instruction;
pub mod workspace_auto;
#[cfg(test)]
// Keep tests last for the module-order gate; rustfmt otherwise reorders this declaration.
#[rustfmt::skip]
mod tests;
