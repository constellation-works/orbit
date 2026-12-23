//! Public command-line invocation scope, implemented by the execution boundary.

pub use super::exec::take_owed_audit_warning;
pub use super::exec::{
    AuditWriteFailure, CommandMeta, InvocationAuditScope, record_bootstrap_failure_audit,
    record_runtime_free_audit, report_refused_invocation,
};
