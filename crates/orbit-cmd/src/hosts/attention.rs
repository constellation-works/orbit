//! Federated and local `orbit.attention` reads for dashboard surfaces.
//!
//! When the host has no registered remote hosts, this runs `orbit.attention`
//! directly on a local observational `Core`. When remote hosts are registered,
//! it fans out through the same [`FederatedMcpHost`] aggregator (`orbit-mcp`)
//! that `orbit attention` uses — this machine in-process plus every configured
//! remote over SSH, under the same 20 s fan-out budget, reachability checks,
//! offline acknowledgements, degraded reporting, and item order.

use orbit_common::governance::attention::ATTENTION_AGGREGATOR_CLIENT;
use orbit_common::{Env, OrbitError};
use orbit_core::Core;
use orbit_core::app::tool::{self, ToolEntryPoint};
use orbit_mcp::federated::{
    self, CompositeDestinationProbe, DEFAULT_PROBE_TIMEOUT, DEFAULT_ROUTED_DELIVERY_TIMEOUT,
    FederatedMcpHost, InProcessDestinationProbe, SshDestinationProbe,
};
use orbit_mcp::{McpHost, McpSessionAuthority};
use orbit_registry::workspace_registry::{
    WorkspaceValidationMode, load_validated_registry_from, local_workspaces, registry_path_for,
};
use orbit_types::tool::{McpToolDefinition, ToolSessionContext, mcp_advertised_tool_name};
use orbit_types::workspace::WorkspaceStatus;
use serde_json::{Value, json};
use std::borrow::Borrow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::registry_runtime::{RegisteredRuntimeFactory, ResolvedWorkspaceSelection};

/// The largest public page `orbit.attention` serves.
const ATTENTION_MAX_LIMIT: usize = 500;

/// Host coordinates for an unbound local `orbit.attention` read.
pub struct LocalAttentionHost<'a> {
    /// Entry snapshot for selector resolution.
    pub env: &'a Env,
    /// Global Orbit root holding the workspace registry.
    pub global_root: &'a Path,
    /// Machine ID stamped on the tool session context.
    pub process_machine_id: &'a str,
    /// Machine display name stamped on the tool session context.
    pub process_machine_name: &'a str,
}

/// Result of one unbound local `orbit.attention` read.
pub struct LocalAttentionRead {
    /// Serialized attention envelope returned by Core.
    pub output: Value,
    /// Workspace checkout whose observational runtime served the read.
    pub selected: ResolvedWorkspaceSelection,
    /// Retired-name forwarding warnings raised while resolving selectors.
    pub forward_warnings: Vec<String>,
}

/// Narrow in-process [`McpHost`] serving local workspace discovery and
/// `orbit.attention` candidate/direct reads for the dashboard's attention
/// aggregator without spawning SSH to this machine.
struct LocalAttentionMcpHost {
    env: Env,
    global_root: PathBuf,
    process_machine_id: String,
    process_machine_name: String,
}

impl LocalAttentionMcpHost {
    fn list_federated_workspaces(&self) -> Result<Value, OrbitError> {
        let registry_path = registry_path_for(&self.global_root);
        let rows = orbit_core::app::workspace::list_host_workspaces(
            &registry_path,
            orbit_core::app::workspace::WorkspaceListSelection::LocallyBound,
        )?
        .rows;
        let host_facts =
            crate::hosts::local_host_facts(&self.global_root, &self.process_machine_id);
        Ok(orbit_mcp::execute_federated_workspace_discovery(
            &rows,
            &host_facts,
        ))
    }

    fn call_attention(
        &self,
        input: Value,
        context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        read_local_attention(
            LocalAttentionHost {
                env: &self.env,
                global_root: &self.global_root,
                process_machine_id: &self.process_machine_id,
                process_machine_name: &self.process_machine_name,
            },
            input,
            context,
            |selected| {
                RegisteredRuntimeFactory::open_registered_checkout_observational(
                    &self.env,
                    &self.global_root,
                    &selected.workspace,
                    &selected.checkout,
                )
                .map(orbit_core::app::workspace::Opening::into_command_core)
            },
            || {
                OrbitError::InvalidInput(
                    "no active local workspace is registered on this host to read attention".into(),
                )
            },
        )
        .map(|read| read.output)
    }
}

impl McpHost for LocalAttentionMcpHost {
    fn list_mcp_tool_definitions(&self) -> Result<Vec<McpToolDefinition>, OrbitError> {
        orbit_mcp::canonical_mcp_tool_definitions()
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))
    }

    fn refuse_internal_drain(
        &self,
        _name: &str,
        _input: Value,
        _context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        Err(OrbitError::PolicyDenied(
            "internal drain operations are not served by the attention reader".into(),
        ))
    }

    fn call_internal_drain(
        &self,
        name: &str,
        input: Value,
        context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        self.refuse_internal_drain(name, input, context)
    }

    fn call_tool(
        &self,
        name: &str,
        input: Value,
        context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        if name == orbit_mcp::FEDERATED_DESTINATION_WORKSPACE_LIST_TOOL {
            return self.list_federated_workspaces();
        }
        if mcp_advertised_tool_name(name) == mcp_advertised_tool_name("orbit.attention") {
            return self.call_attention(input, context);
        }
        Err(OrbitError::PolicyDenied(format!(
            "tool '{name}' is outside the attention reader's read-only surface"
        )))
    }
}

/// Open an observational runtime for an unbound local `orbit.attention` call
/// and execute `orbit.attention` against it.
///
/// `open_core` chooses how each candidate checkout's observational [`Core`] is
/// opened (per call for the dashboard, cached per server for the MCP host).
/// `no_workspace_error` supplies the error when no active local workspace is
/// registered and no earlier selector or open error was recorded.
pub fn read_local_attention<C: Borrow<Core>>(
    host: LocalAttentionHost<'_>,
    mut input: Value,
    mut context: ToolSessionContext,
    mut open_core: impl FnMut(&ResolvedWorkspaceSelection) -> Result<C, OrbitError>,
    no_workspace_error: impl FnOnce() -> OrbitError,
) -> Result<LocalAttentionRead, OrbitError> {
    let selectors =
        orbit_common::protocol::tool_input::optional_string_list_alias(&input, &["workspace"])?
            .unwrap_or_default();
    let candidate_read = input.get("candidate_read") == Some(&Value::Bool(true))
        && context.mcp_client_name.as_deref() == Some(ATTENTION_AGGREGATOR_CLIENT);
    let mut forward_warnings = Vec::new();
    let (selected, core) = if candidate_read && !selectors.is_empty() {
        open_candidate_attention_core(
            host.env,
            host.global_root,
            &selectors,
            &mut forward_warnings,
            &mut open_core,
            no_workspace_error,
        )?
    } else if let Some(selector) = selectors.first() {
        let selected = RegisteredRuntimeFactory::resolve_workspace_selector(
            host.env,
            host.global_root,
            selector,
        )?;
        if let Some(warning) = selected.forward_warning() {
            forward_warnings.push(warning);
        }
        let core = open_core(&selected)?;
        (selected, core)
    } else {
        input["all"] = Value::Bool(true);
        open_any_active_local_core(host.global_root, None, &mut open_core, no_workspace_error)?
    };
    context.workspace_id = None;
    context.workspace = None;
    context.process_machine_id = Some(host.process_machine_id.to_string());
    context.process_machine_name = Some(host.process_machine_name.to_string());
    let output = tool::exec(
        core.borrow(),
        tool::Command::Run {
            name: "orbit.attention".to_string(),
            input,
            agent: None,
            model: None,
            entry_point: ToolEntryPoint::Mcp,
            session: context,
        },
    )?
    .into_value()?;
    Ok(LocalAttentionRead {
        output,
        selected,
        forward_warnings,
    })
}

/// Compose the shared local and SSH federated client for attention and routed reads.
/// The caller supplies its local adapter and trusted session context.
pub fn federated_attention_client(
    global_root: &Path,
    env: &Env,
    local_host: Arc<dyn McpHost>,
    machine: (&str, &str),
    session: ToolSessionContext,
    authority: McpSessionAuthority,
    bound_orchestrator: Option<String>,
) -> Result<(FederatedMcpHost, bool), OrbitError> {
    let remotes = federated::load_destinations(global_root)?;
    let destinations =
        federated::federated_membership(machine.0.to_string(), machine.1.to_string(), remotes);
    let has_remotes = destinations.len() > 1;
    let probe = CompositeDestinationProbe::new(
        Arc::new(InProcessDestinationProbe::new(local_host, session)),
        Arc::new(SshDestinationProbe::new(
            env,
            machine.0.to_string(),
            DEFAULT_PROBE_TIMEOUT,
            DEFAULT_ROUTED_DELIVERY_TIMEOUT,
            bound_orchestrator,
            authority,
        )),
    );
    Ok((
        FederatedMcpHost::new(destinations, Arc::new(probe))
            .with_attention_fanout(federated::AttentionFanout::from_global_root(global_root)),
        has_remotes,
    ))
}

/// Run `orbit.attention` for `workspace` (`None` or `Some("all")` selects
/// every workspace; `Some(id)` selects that workspace) across this machine
/// and any registered remote hosts.
///
/// `operator_session` chooses whether the read runs with the Operator
/// capability (including runtime and host-health sources) or Agent capability.
///
/// `awaits` keeps the items that wait for that party, read up to the largest
/// public page so a reader gets all of them, with a summary of the others.
pub fn attention_read(
    global_root: &Path,
    env: &Env,
    workspace: Option<&str>,
    awaits: Option<&str>,
    operator_session: bool,
) -> Result<Value, OrbitError> {
    let authority = if operator_session {
        McpSessionAuthority::Operator
    } else {
        McpSessionAuthority::Agent
    };
    let identity = orbit_mcp::mcp_server_identity(global_root, None, authority, env)?;
    let local_host = Arc::new(LocalAttentionMcpHost {
        env: env.clone(),
        global_root: global_root.to_path_buf(),
        process_machine_id: identity.process_machine_id.clone(),
        process_machine_name: identity.process_machine_name.clone(),
    });
    let input = attention_input(workspace, awaits);
    let (client, has_remotes) = federated_attention_client(
        global_root,
        env,
        local_host.clone(),
        (&identity.process_machine_id, &identity.process_machine_name),
        identity.session_context.clone(),
        authority,
        None,
    )?;
    if !has_remotes {
        return local_host.call_attention(input, identity.session_context);
    }
    client.call_tool("orbit.attention", input, identity.session_context)
}

fn open_candidate_attention_core<C>(
    env: &Env,
    global_root: &Path,
    selectors: &[String],
    forward_warnings: &mut Vec<String>,
    open_core: &mut impl FnMut(&ResolvedWorkspaceSelection) -> Result<C, OrbitError>,
    no_workspace_error: impl FnOnce() -> OrbitError,
) -> Result<(ResolvedWorkspaceSelection, C), OrbitError> {
    let mut first_error: Option<OrbitError> = None;
    for selector in selectors {
        let selected = match RegisteredRuntimeFactory::resolve_workspace_selector(
            env,
            global_root,
            selector,
        ) {
            Ok(selected) => selected,
            Err(error) => {
                first_error.get_or_insert(error);
                continue;
            }
        };
        match open_core(&selected) {
            Ok(core) => {
                if let Some(warning) = selected.forward_warning() {
                    forward_warnings.push(warning);
                }
                return Ok((selected, core));
            }
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    open_any_active_local_core(global_root, first_error, open_core, no_workspace_error)
}

fn open_any_active_local_core<C>(
    global_root: &Path,
    mut first_error: Option<OrbitError>,
    open_core: &mut impl FnMut(&ResolvedWorkspaceSelection) -> Result<C, OrbitError>,
    no_workspace_error: impl FnOnce() -> OrbitError,
) -> Result<(ResolvedWorkspaceSelection, C), OrbitError> {
    let registry_path = registry_path_for(global_root);
    let registry = load_validated_registry_from(&registry_path, WorkspaceValidationMode::InMemory)?;
    for (workspace, checkout) in local_workspaces(&registry) {
        if workspace.status != WorkspaceStatus::Active {
            continue;
        }
        let selected = ResolvedWorkspaceSelection {
            workspace: workspace.clone(),
            checkout: checkout.clone(),
            local_root: checkout.orbit_dir.clone(),
            forwarded_from: None,
        };
        match open_core(&selected) {
            Ok(core) => return Ok((selected, core)),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    Err(first_error.unwrap_or_else(no_workspace_error))
}

fn attention_input(workspace: Option<&str>, awaits: Option<&str>) -> Value {
    let mut input = match workspace.map(str::trim).filter(|value| !value.is_empty()) {
        None | Some("all") => json!({ "all": true }),
        Some(selector) => json!({ "workspace": [selector] }),
    };
    if let Some(awaits) = awaits {
        input["awaits"] = json!([awaits]);
        input["limit"] = json!(ATTENTION_MAX_LIMIT);
    }
    input
}
