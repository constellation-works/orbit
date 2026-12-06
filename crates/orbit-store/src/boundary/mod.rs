//! Task writes spanning the canonical bundle, registry index and host database.
//! Coordinated transitions follow the commit and replay protocol in `coordination`.
//! Ordinary mutations and bulk maintenance retain their own lock and rollback rules.

pub(crate) mod coordination;
pub(crate) mod journal;
mod operations;
pub(crate) mod v2;
pub(crate) mod v2_bundle;
mod workspace;

pub use coordination::{AdmissionCall, TaskCommitBoundary, TaskCoordination, admission_refusal};
pub use v2::TaskV2Store;
pub use workspace::{CoordinatedWorkspaceBackends, WorkspaceTaskBackends};

#[cfg(test)]
pub(crate) mod tests;
