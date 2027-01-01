//! Task contracts: the commit boundary (`coordination`), request-scoped
//! selection and response rows (`query`), and the task registry's bindings,
//! index rows and allocator (`registry`).

mod artifact_repair;
mod coordination;
mod query;
mod recovery_revision;
mod registry;

pub use artifact_repair::*;
pub use coordination::*;
pub use query::*;
pub use recovery_revision::FinalRecoveryTaskRevision;
pub use registry::*;
