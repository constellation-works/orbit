//! Orbit's Model Context Protocol framing, tool surface, and transports.
//!
//! This crate owns protocol framing, advertised-name translation, structured
//! responses, canonical tool discovery, server identity presentation, the TCP
//! listener transport, the direct SSH stdio proxy, and the federated mux over
//! operator-configured destinations. Workspace resolution, domain validation,
//! auditing, and authorization remain behind the injected [`McpHost`]
//! boundary.

#![deny(clippy::print_stderr, clippy::print_stdout)]
// Internal MCP kernel surfaces still need a focused documentation pass.
#![allow(missing_docs)]
// Unit tests use unwrap/expect for fixture setup; production call sites remain linted.
#![cfg_attr(test, allow(clippy::expect_used, clippy::unwrap_used))]
#![cfg_attr(
    not(any(test, feature = "test-support")),
    deny(clippy::disallowed_methods)
)]

mod adapter;
mod error;
#[doc(hidden)]
pub mod federated;
mod internal_drain;
mod listener;
mod name_map;
mod presentation_definition;
mod remote;
mod stdio_session;
mod toolset;

use orbit_common::{Env, OrbitError};
use orbit_types::tool::{McpToolDefinition, ToolSessionContext};
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::Arc;

pub use adapter::OrbitToolServer;
pub use internal_drain::{INTERNAL_DRAIN_PROTOCOL, internal_drain_name};
pub use listener::{DEFAULT_MCP_LISTEN_PORT, ListenerExposure, McpListener};
pub use orbit_tools::validate_family_action;
pub use remote::{
    ACT_SHOW_TOOL, FEDERATED_DESTINATION_WORKSPACE_LIST_TOOL, HostFacts, McpServerIdentity,
    McpSessionAuthority, RemoteProxyArgs, WORKSPACE_LIST_INCLUDE_CREWS,
    canonical_mcp_tool_definitions, execute_discovery_tool, execute_federated_workspace_discovery,
    mcp_server_identity, safe_mcp_tool_names, serve_mcp_remote_proxy, validate_act_show_input,
    workspace_list_includes_crews,
};
pub use stdio_session::{LIFECYCLE_INTERVAL_ENV, RESUME_ENV, StdioExit, stdin_supports_handover};
pub use toolset::{
    MCP_ROLE_CONFIG_KEY, MCP_TOOLSETS_CONFIG_KEY, McpSurfaceReport, TOOLSET_NOT_ENABLED_CODE,
    mcp_surface_report, with_mcp_toolsets, with_mcp_toolsets_and_audit,
};

/// Back-end for the complete MCP tool surface.
///
/// The host returns the definitions it intends to expose and receives every
/// canonicalized call with one trusted per-call context. The host owns domain
/// authorization and cross-machine routing.
pub trait McpHost: Send + Sync + 'static {
    fn list_mcp_tool_definitions(&self) -> Result<Vec<McpToolDefinition>, OrbitError>;

    /// A live tool surface, when the host supports changes during a session.
    /// Return the same Arc until discovery inputs change. The adapter refreshes
    /// definitions, wire-name translation and tool lists together on replacement.
    /// Hosts returning `None` retain their immutable session cache.
    fn dynamic_mcp_tool_definitions(
        &self,
    ) -> Result<Option<std::sync::Arc<Vec<McpToolDefinition>>>, OrbitError> {
        Ok(None)
    }

    /// Return the bound workspace's friction taxonomy for tools/list schema
    /// decoration. An unbound or routing-only host returns `None`, which makes
    /// the schema advertise the shipped defaults.
    fn friction_tag_taxonomy(
        &self,
        _session_context: &ToolSessionContext,
    ) -> Result<Option<Vec<(String, String)>>, OrbitError> {
        Ok(None)
    }

    /// Canonical names to leave out of this session's `tools/list`: tools the
    /// host serves but that are switched off wherever this session's calls
    /// would land (a plugin disabled in the bound workspace). Advisory and
    /// read on every `tools/list`, so a toggle change shows without a new
    /// session; `tools/call` enforces the same state on its own.
    fn hidden_tool_names(&self, _session_context: &ToolSessionContext) -> BTreeSet<String> {
        BTreeSet::new()
    }

    /// Whether the adapter may expose its UI entrypoints.
    fn presentation_enabled(&self) -> bool {
        true
    }

    /// Whether a call to the advertised or canonical tool `name` selecting
    /// `action` is served here, so the UI panel can avoid a call the host
    /// would refuse. A family is advertised when any action is served, so
    /// the listing alone does not answer this. The default serves every call.
    fn serves_tool_call(&self, _name: &str, _action: Option<&str>) -> bool {
        true
    }

    /// Refusal for a presentation tool call when [`Self::presentation_enabled`]
    /// is false.
    fn presentation_disabled_error(&self) -> OrbitError {
        toolset::presentation_toolset_not_enabled(None)
    }

    /// Execute one canonicalized call and return its finished result. The
    /// host applies the operation's result policy (such as `orbit.task.list`'s
    /// default compact rows); the adapter renders the value without per-tool
    /// shaping of its own.
    fn call_tool(
        &self,
        name: &str,
        input: Value,
        session_context: ToolSessionContext,
    ) -> Result<Value, OrbitError>;

    /// [`Self::call_tool`], with the warning a host leaves when the call
    /// succeeded but its audit record was not written. The adapter shows it
    /// in the result's `_meta`, never in the tool's own document. A host that
    /// cannot tell returns none.
    fn call_tool_with_audit_warning(
        &self,
        name: &str,
        input: Value,
        session_context: ToolSessionContext,
    ) -> Result<(Value, Option<String>), OrbitError> {
        self.call_tool(name, input, session_context)
            .map(|value| (value, None))
    }

    /// Execute a deterministic protocol operation through a launch-selected
    /// internal transport. The default host has no such route.
    fn call_internal_drain(
        &self,
        _name: &str,
        _input: Value,
        _context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        Err(internal_drain::refusal())
    }

    /// Persist a public/internal-route refusal using the host's audit boundary.
    fn refuse_internal_drain(
        &self,
        _name: &str,
        _input: Value,
        _context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        Err(internal_drain::refusal())
    }

    /// Whether workspace-scoped tools on this host take the federated
    /// host-qualified selector rather than a v1 local selector.
    ///
    /// The default is the authoritative server: a registered name, a logical
    /// `ws_*`, or an absolute path. The federated mux overrides this so
    /// `tools/list` tells callers to copy `selector` from federated
    /// `orbit.workspace.list` and routing refuses anything else as
    /// `unknown_selector`.
    fn federated_workspace_selectors(&self) -> bool {
        false
    }
}

/// Serve MCP stdio with trusted session context.
///
/// Resumes a session handed over by a previous image of this process, and
/// returns [`StdioExit::HandOver`] when this one should hand over in turn;
/// see `stdio_session`.
pub async fn serve_stdio_with_context(
    host: Arc<dyn McpHost>,
    trusted_context: ToolSessionContext,
    env: &Env,
) -> Result<StdioExit, OrbitError> {
    let server = OrbitToolServer::new_with_context(host, trusted_context);
    stdio_session::serve(
        server,
        stdio_session::resumed_session(env),
        stdio_session::lifecycle_interval(env),
        env,
    )
    .await
}

/// Serve the deterministic drain RPC on a server explicitly launched for it.
/// Client names, metadata and public tools/call never enable this route.
pub async fn serve_internal_drain_stdio(
    host: Arc<dyn McpHost>,
    trusted_context: ToolSessionContext,
    env: &Env,
) -> Result<StdioExit, OrbitError> {
    let mut server = OrbitToolServer::new_with_context(host, trusted_context);
    server.internal_drain = true;
    stdio_session::serve(
        server,
        stdio_session::resumed_session(env),
        stdio_session::lifecycle_interval(env),
        env,
    )
    .await
}
