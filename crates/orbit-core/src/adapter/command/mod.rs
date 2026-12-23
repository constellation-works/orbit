//! Tool command/runtime helpers.
//!
//! Two independent concerns live behind this module and are re-exported here
//! so `command::tool::*` remains the single import path for consumers:
//! - `dispatch` — tool dispatch, audit correlation, agent-identity
//!   resolution, the trusted MCP envelope boundary, and the calls a run's
//!   plugin broker executes.
//! - `registry` — registry CRUD (list/show/add/remove/enable/disable/doctor).

mod dispatch;
mod plugin;
mod registry;

#[cfg(unix)]
pub(crate) use dispatch::RunDispatch;
pub(crate) use dispatch::call_claim_answer;
pub(crate) use dispatch::execute_named_repository_read;
pub(crate) use dispatch::run_tool_dry_run_with_session_context;
pub(crate) use dispatch::with_decision_apply_attribution;
#[cfg(unix)]
pub use dispatch::{
    ClaimedOwnerCall, ClaimedOwnerRoute, bridge_claimed_owner_call, owner_route_unavailable,
};
pub use dispatch::{
    DryRunResult, GlobalAuditStoreCache, GlobalCallEffect, GlobalToolCall, InvocationRow,
    ToolCommandCall, ToolEntryPoint, audit_role_label_for_entry_point, audit_write_warning,
    execute_global_in_process_tool_dispatch,
    execute_global_in_process_tool_dispatch_with_audit_writer, refuse_plugin_child_cli_command,
    refuse_plugin_child_remote_callback, take_owed_audit_warning, take_tool_audit_recorded,
    tool_suggestion_context, trusted_mcp_audit_context,
};
#[cfg(unix)]
pub(in crate::adapter) use dispatch::{ReportSource, store_invocation_report};
pub use dispatch::{
    execute_in_process_tool_dispatch, execute_tool_command, execute_tool_command_dispatch,
    execute_tool_command_dispatch_with_session_context,
    execute_tool_command_dispatch_with_session_context_and_env,
    execute_tool_command_with_session_context,
};
pub(crate) use dispatch::{stamp_plugin_call_binding, stamp_registered_tool_denial_liveness};
pub use orbit_tools::tool_suggestions;
pub use plugin::{
    HostPluginMcpCache, HostPluginMcpSurface, MAX_PLUGIN_SECRET_BYTES, PluginAddOptions,
    PluginCliGroup, PluginCliVerb, PluginEnableOptions, PluginMigrateRequest,
    PluginPermissionChange, PluginRemoveOptions, PluginSecretStatus, PluginSecretValue,
    PluginSeedOutcome, PluginSkillLink, PluginSummary, PluginSummaryJsonProfile, PluginTestOptions,
    PluginTestReport, PluginTestValidationGate, PluginUpgradeOptions, PluginUpgradeResult,
    execute_global_plugin_tool, host_plugin_cli_groups, host_plugin_rows, plugin_summary_json,
};
pub use registry::{DoctorResult, DoctorStatus, ToolInfo};
pub use registry::{
    add_tool, disable_tool, doctor, enable_tool, list_all_tools, list_mcp_tool_definitions,
    list_tools, remove_tool,
};
pub(crate) use registry::{
    ensure_plugin_enabled_in_workspace, ensure_tool_agent_facing,
    ensure_tool_agent_facing_with_context, show_tool,
};
