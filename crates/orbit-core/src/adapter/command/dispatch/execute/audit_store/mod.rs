//! The audit-store dispatch core: builds the audit row for one tool call,
//! persists it, and hands the outcome to success finalization.

mod call;
mod recorder;
mod refusal;
mod reservation;
mod stamp;

pub(in crate::adapter::command::dispatch) use call::BrokeredAudit;
pub use call::ToolDispatchOutcome;
pub(super) use call::{
    AuditedToolCall, ToolDispatchAuditContext, execute_tool_dispatch_with_audit_store,
};
pub(super) use recorder::{AuditRecorder, StoreAuditRecorder};
#[cfg(unix)]
pub(in crate::adapter::command::dispatch) use refusal::refused_arguments_json;
pub(super) use stamp::stamp_registered_tool_denial_liveness_if_absent;
pub(crate) use stamp::{stamp_plugin_call_binding, stamp_registered_tool_denial_liveness};
