//! The tool app: tool registry management (`orbit tool list|show|add|remove|enable|disable|doctor`)
//! and the generic JSON tool entry shared by `orbit tool run`, plugin CLI groups and MCP.
//!
//! Tier: leaf. Names: none.

mod dispatch;

use orbit_common::OrbitError;
use orbit_types::tool::{ToolParam, ToolSessionContext};
use serde_json::Value;
use std::any::Any;
use std::path::PathBuf;
use std::sync::Arc;

use super::exec::{self, App, Operation};
use crate::Core;
use dispatch::ToolApp;

pub use crate::adapter::command::{
    DoctorResult, DoctorStatus, DryRunResult, ToolEntryPoint, ToolInfo,
};
// Surface re-exports: what the CLI, dashboard and composition name from this subject.
pub use crate::adapter::command::tool_suggestions::unknown_tool_error;
pub use crate::adapter::command::{
    ClaimedOwnerCall, ClaimedOwnerRoute, GlobalAuditStoreCache, GlobalCallEffect, GlobalToolCall,
    bridge_claimed_owner_call, execute_global_in_process_tool_dispatch,
    execute_global_in_process_tool_dispatch_with_audit_writer, owner_route_unavailable,
    tool_suggestion_context,
};
pub use crate::composition::stamp_native_record_session;
pub use orbit_tools::is_active_builtin_tool;

const LOCAL_MACHINE_ID_FALLBACK: &str = "host/local";

/// One tool command, shared by the CLI and MCP surfaces.
pub enum Command {
    /// List active tools, or all tools including inactive ones.
    List {
        /// Include inactive tools hidden from the default agent surface.
        all: bool,
    },
    /// Show detailed metadata and input schema for one tool.
    Show(String),
    /// Register an external tool.
    Add {
        /// Resolved tool name to register.
        name: String,
        /// Explicit `--name` flag for audit attribution, when provided.
        audit_name: Option<String>,
        /// Path to the external tool executable.
        path: String,
        /// Tool description.
        description: String,
        /// Declared tool parameters.
        parameters: Vec<ToolParam>,
    },
    /// Remove an external tool.
    Remove(String),
    /// Enable a tool.
    Enable(String),
    /// Disable a tool.
    Disable(String),
    /// Diagnose registered tool health.
    Doctor {
        /// Optional tool name filter, recorded as the audit target.
        name: Option<String>,
    },
    /// Preview CLI tool admission and missing required parameters without executing.
    DryRun {
        /// Tool name.
        name: String,
        /// Prepared JSON input.
        input: Value,
        /// Explicit agent override.
        agent: Option<String>,
        /// Explicit model override.
        model: Option<String>,
        /// Session context for admission.
        session: ToolSessionContext,
    },
    /// Execute a tool through the generic audited tool entry.
    Run {
        /// Tool name.
        name: String,
        /// Tool JSON input.
        input: Value,
        /// Explicit agent override.
        agent: Option<String>,
        /// Explicit model override.
        model: Option<String>,
        /// Entry point (CLI or MCP).
        entry_point: ToolEntryPoint,
        /// Session context.
        session: ToolSessionContext,
    },
    /// Audit an in-process refusal through the tool dispatch audit boundary.
    AuditRefusal {
        /// Tool name.
        name: String,
        /// Tool JSON input.
        input: Value,
        /// Entry point (CLI or MCP).
        entry_point: ToolEntryPoint,
        /// Session context.
        session: ToolSessionContext,
        /// The refusal error to record and return.
        error: OrbitError,
    },
    /// Read the workspace roots, identity and claim state needed to bind a CLI tool call.
    CliWorkspaceBinding,
    /// Read what the run's host recorded for this run's keyed calls: the one
    /// `key` names, or the newest. Only inside a run, through its broker.
    CallState {
        /// The key a lost answer named, or `None` for the run's newest calls.
        key: Option<String>,
    },
}

/// Workspace and identity facts read from a [`Core`] for CLI tool binding and session context.
pub struct CliWorkspaceBinding {
    /// Host global Orbit data root.
    pub global_root: PathBuf,
    /// Bound checkout repository root.
    pub repo_root: PathBuf,
    /// Bound workspace task-partition id, when available.
    pub workspace_id: Result<String, OrbitError>,
    /// Local machine identity (or the historical unattributed fallback).
    pub machine_id: String,
    /// Local machine name, when configured.
    pub machine_name: Option<String>,
    /// Whether this process is a claimed worker routed to a remote owner.
    pub is_remote_claimed_owner: bool,
    /// Registered `(id, name)` of the bound checkout, if registered.
    pub registered_workspace: Option<(String, String)>,
    /// Composition snapshot attached when this workspace was opened, if any.
    pub composition_snapshot: Option<Arc<dyn Any + Send + Sync>>,
}

/// What a tool command produced.
pub enum Outcome {
    /// Listed tools.
    Listed(Vec<ToolInfo>),
    /// One tool's metadata and schema.
    Shown(Box<ToolInfo>),
    /// Tool health diagnostics.
    Diagnosed(Vec<DoctorResult>),
    /// Dry-run admission preview.
    DryRun(DryRunResult),
    /// JSON value returned by a tool call.
    Executed(Value),
    /// Workspace binding facts for CLI tool calls.
    CliWorkspaceBinding(Box<CliWorkspaceBinding>),
    /// A write with no payload.
    Done,
}

pub fn exec(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
    exec::run::<ToolApp>(core, command)
}

/// Whether calling `name` with `input` is a mutating tool invocation.
pub fn is_mutating_tool_call(core: &Core, name: &str, input: &Value) -> bool {
    let Ok(host) = core.host() else {
        return false;
    };
    let op_name = orbit_types::tool::tool_operation_name(name, input);
    host.tool_registry()
        .execution_kind(op_name)
        .or_else(|| host.tool_registry().execution_kind(name))
        .is_some_and(|kind| kind == orbit_tools::ToolExecutionKind::Mutating)
}
