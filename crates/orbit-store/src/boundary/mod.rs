//! Task writes spanning the canonical bundle, registry index and host database.
//! Coordinated transitions follow the commit and replay protocol in `coordination`.
//! Ordinary mutations and bulk maintenance retain their own lock and rollback rules.

pub(crate) mod coordination;

pub use coordination::{AdmissionCall, TaskCommitBoundary, TaskCoordination, admission_refusal};
