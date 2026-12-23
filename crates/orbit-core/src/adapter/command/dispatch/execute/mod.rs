//! Run one tool call inside the audit boundary: authorize, execute, and
//! persist its audit row before surfacing the result.

mod audit_store;
mod entry;
mod finalize;
mod global;
mod runtime;

pub(super) use audit_store::BrokeredAudit;
#[cfg(test)]
pub(super) use audit_store::ToolDispatchOutcome;
#[cfg(unix)]
pub(super) use audit_store::refused_arguments_json;
pub(crate) use audit_store::{stamp_plugin_call_binding, stamp_registered_tool_denial_liveness};
pub use entry::{
    InvocationRow, ToolEntryPoint, audit_write_warning, take_owed_audit_warning,
    take_tool_audit_recorded, tool_suggestion_context,
};
pub use global::{
    GlobalAuditStoreCache, GlobalCallEffect, GlobalToolCall,
    execute_global_in_process_tool_dispatch,
    execute_global_in_process_tool_dispatch_with_audit_writer,
};
pub(in crate::adapter::command) use global::{
    execute_global_plugin_dispatch, host_global_plugin_registry,
};
pub use runtime::ToolCommandCall;
pub(in crate::adapter::command::dispatch) use runtime::execute_brokered_dispatch;
pub(crate) use runtime::execute_named_repository_read;
pub use runtime::{
    execute_in_process_tool_dispatch, execute_tool_command, execute_tool_command_dispatch,
    execute_tool_command_dispatch_with_session_context,
    execute_tool_command_dispatch_with_session_context_and_env,
    execute_tool_command_with_session_context,
};
