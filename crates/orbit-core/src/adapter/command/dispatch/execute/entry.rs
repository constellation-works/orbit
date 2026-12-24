//! Entry points for one tool call: where it arrived from, the audit hand-off
//! its dispatch leaves on the thread (owned by `app::exec`), and the context
//! used for recovery hints.

use orbit_tools::ToolContext;
use orbit_types::tool::ToolSessionContext;

use crate::adapter::command::dispatch::audit::managed_run_context;
use crate::adapter::command::dispatch::callback::read_activity_tool_policy_from_env;

// The invocation's audit hand-off is the command chokepoint's; the tool entry
// starts it and marks its row recorded or owed. Re-exported so the dispatch
// siblings and the `adapter::command` path keep resolving.
pub use crate::app::exec::{
    InvocationRow, audit_write_warning, take_owed_audit_warning, take_tool_audit_recorded,
};
pub(super) use crate::app::exec::{
    begin_tool_invocation, mark_tool_audit_owed, mark_tool_audit_recorded,
};

/// Where a tool invocation arrived from. Captured in the audit row so a single
/// audit table can attribute tool calls back to their origin (CLI vs MCP).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolEntryPoint {
    /// `orbit tool run ...` from the CLI binary.
    Cli,
    /// MCP `tools/call` over `orbit mcp serve`.
    Mcp,
}

impl ToolEntryPoint {
    /// Subcommand value written into the audit row. Distinct values let
    /// downstream queries filter MCP-originated calls without a schema change.
    pub fn audit_subcommand(self) -> &'static str {
        match self {
            ToolEntryPoint::Cli => "run",
            ToolEntryPoint::Mcp => "run-mcp",
        }
    }
}

/// A plugin backend's host route carries the entry point its nested `orbit`
/// received a call at, so the host audits the call under it.
impl From<ToolEntryPoint> for orbit_tools::plugin::HostRouteEntryPoint {
    fn from(entry_point: ToolEntryPoint) -> Self {
        match entry_point {
            ToolEntryPoint::Cli => Self::Cli,
            ToolEntryPoint::Mcp => Self::Mcp,
        }
    }
}

impl From<orbit_tools::plugin::HostRouteEntryPoint> for ToolEntryPoint {
    fn from(entry_point: orbit_tools::plugin::HostRouteEntryPoint) -> Self {
        match entry_point {
            orbit_tools::plugin::HostRouteEntryPoint::Cli => Self::Cli,
            orbit_tools::plugin::HostRouteEntryPoint::Mcp => Self::Mcp,
        }
    }
}

/// Resolve the activity grants relevant to recovery hints using the same
/// trusted-envelope rule as dispatch. Unmanaged MCP sessions ignore process policy.
pub fn tool_suggestion_context(
    env: &orbit_common::EnvSnapshot,
    entry_point: ToolEntryPoint,
    session_context: ToolSessionContext,
) -> ToolContext {
    let policy = if entry_point != ToolEntryPoint::Mcp || managed_run_context(env) {
        read_activity_tool_policy_from_env(env)
    } else {
        Default::default()
    };
    ToolContext {
        env: env.clone(),
        session_context,
        allowed_tools: policy.allowed_tools,
        tool_deny_policy: policy.deny_policy,
        ..Default::default()
    }
}

#[cfg(unix)]
pub(super) fn broker_entry_point(entry_point: ToolEntryPoint) -> &'static str {
    match entry_point {
        ToolEntryPoint::Cli => "cli",
        ToolEntryPoint::Mcp => "mcp",
    }
}
