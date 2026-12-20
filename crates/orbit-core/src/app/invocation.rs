//! Public command-line invocation scope, implemented by the execution boundary.

pub use super::exec::{
    AuditWriteFailure, CommandMeta, InvocationAuditScope, record_bootstrap_failure_audit,
};
