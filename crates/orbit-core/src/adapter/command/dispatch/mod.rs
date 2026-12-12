//! Tool dispatch: audit correlation, agent-identity resolution, the trusted
//! MCP envelope boundary, and the calls a run's plugin broker executes,
//! including a claimed worker's owner coordination.

mod audit;
#[cfg(unix)]
mod brokered;
mod callback;
#[cfg(unix)]
mod claimed;
mod dry_run;
mod execute;

pub use audit::{audit_role_label, audit_role_label_for_entry_point, trusted_mcp_audit_context};
#[cfg(unix)]
pub(crate) use brokered::RunDispatch;
pub(crate) use callback::with_decision_apply_attribution;
pub use callback::{refuse_plugin_child_cli_command, refuse_plugin_child_remote_callback};
#[cfg(unix)]
pub use claimed::{
    ClaimedOwnerCall, ClaimedOwnerRoute, bridge_claimed_owner_call, owner_route_unavailable,
};
pub use dry_run::DryRunResult;
pub(crate) use dry_run::run_tool_dry_run_with_session_context;
pub(super) use execute::execute_global_plugin_dispatch;
pub use execute::{
    GlobalAuditStoreCache, GlobalToolCall, ToolCommandCall, ToolEntryPoint,
    execute_global_in_process_tool_dispatch,
    execute_global_in_process_tool_dispatch_with_audit_writer, take_tool_audit_recorded,
    tool_suggestion_context,
};
pub use execute::{
    execute_in_process_tool_dispatch, execute_tool_command, execute_tool_command_dispatch,
    execute_tool_command_dispatch_with_session_context,
    execute_tool_command_dispatch_with_session_context_and_env,
    execute_tool_command_with_session_context,
};
pub(crate) use execute::{
    mark_tool_audit_recorded, stamp_plugin_call_binding, stamp_registered_tool_denial_liveness,
};

fn is_notice_mutation(tool: &str) -> bool {
    matches!(tool, "orbit.notice.post" | "orbit.notice.close")
}

#[cfg(test)]
mod tests;
