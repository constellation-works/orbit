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
use orbit_registry::hosts::load_host_registry;
use orbit_registry::workspace_registry::{
    WorkspaceValidationMode, load_validated_registry_from, local_workspaces, registry_path_for,
};
use orbit_types::tool::{McpToolDefinition, ToolSessionContext, mcp_advertised_tool_name};
use orbit_types::workspace::WorkspaceStatus;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::registry_runtime::RegisteredRuntimeFactory;

/// Narrow in-process [`McpHost`] serving local workspace discovery and
/// `orbit.attention` candidate/direct reads for the dashboard's attention
/// aggregator without spawning SSH to this machine.
struct LocalAttentionMcpHost {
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

    fn open_observational(&self, selector: &str) -> Result<Core, OrbitError> {
        let selected =
            RegisteredRuntimeFactory::resolve_workspace_selector(&self.global_root, selector)?;
        RegisteredRuntimeFactory::open_registered_checkout_observational(
            &self.global_root,
            &selected.workspace,
            &selected.checkout,
        )
        .map(orbit_core::app::workspace::Opening::into_command_core)
    }

    fn open_any_active_local(&self, prior_error: Option<OrbitError>) -> Result<Core, OrbitError> {
        let registry_path = registry_path_for(&self.global_root);
        let registry =
            load_validated_registry_from(&registry_path, WorkspaceValidationMode::InMemory)?;
        let mut first_error = prior_error;
        for (workspace, checkout) in local_workspaces(&registry) {
            if workspace.status != WorkspaceStatus::Active {
                continue;
            }
            match RegisteredRuntimeFactory::open_registered_checkout_observational(
                &self.global_root,
                workspace,
                checkout,
            ) {
                Ok(opening) => return Ok(opening.into_command_core()),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        Err(first_error.unwrap_or_else(|| {
            OrbitError::InvalidInput(
                "no active local workspace is registered on this host to read attention".into(),
            )
        }))
    }

    fn open_attention_core(
        &self,
        selectors: &[String],
        candidate_read: bool,
    ) -> Result<Core, OrbitError> {
        if candidate_read && !selectors.is_empty() {
            let mut first_error = None;
            for selector in selectors {
                match self.open_observational(selector) {
                    Ok(core) => return Ok(core),
                    Err(error) => {
                        first_error.get_or_insert(error);
                    }
                }
            }
            return self.open_any_active_local(first_error);
        }
        if let Some(selector) = selectors.first() {
            return self.open_observational(selector);
        }
        self.open_any_active_local(None)
    }

    fn call_attention(
        &self,
        mut input: Value,
        mut context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        let selectors =
            orbit_common::protocol::tool_input::optional_string_list_alias(&input, &["workspace"])?
                .unwrap_or_default();
        let candidate_read = input.get("candidate_read") == Some(&Value::Bool(true))
            && context.mcp_client_name.as_deref() == Some(ATTENTION_AGGREGATOR_CLIENT);
        if selectors.is_empty() && !candidate_read {
            input["all"] = Value::Bool(true);
        }
        let core = self.open_attention_core(&selectors, candidate_read)?;
        context.workspace_id = None;
        context.workspace = None;
        context.process_machine_id = Some(self.process_machine_id.clone());
        context.process_machine_name = Some(self.process_machine_name.clone());
        tool::exec(
            &core,
            tool::Command::Run {
                name: "orbit.attention".to_string(),
                input,
                agent: None,
                model: None,
                entry_point: ToolEntryPoint::Mcp,
                session: context,
            },
        )?
        .into_value()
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

/// Run `orbit.attention` for `workspace` (`None` or `Some("all")` selects
/// every workspace; `Some(id)` selects that workspace) across this machine
/// and any registered remote hosts.
///
/// `operator_session` chooses whether the read runs with the Operator
/// capability (including runtime and host-health sources) or Agent capability.
pub fn attention_read(
    global_root: &Path,
    env: &Env,
    workspace: Option<&str>,
    operator_session: bool,
) -> Result<Value, OrbitError> {
    let authority = if operator_session {
        McpSessionAuthority::Operator
    } else {
        McpSessionAuthority::Agent
    };
    let identity = orbit_mcp::mcp_server_identity(global_root, None, authority, env)?;
    let local_host = Arc::new(LocalAttentionMcpHost {
        global_root: global_root.to_path_buf(),
        process_machine_id: identity.process_machine_id.clone(),
        process_machine_name: identity.process_machine_name.clone(),
    });
    let input = attention_input(workspace);
    let remotes = federated::load_destinations(global_root)?;
    let destinations = federated::federated_membership(
        identity.process_machine_id.clone(),
        identity.process_machine_name,
        remotes,
    );
    if destinations.len() <= 1 {
        return local_host.call_attention(input, identity.session_context);
    }
    let probe = CompositeDestinationProbe::new(
        Arc::new(InProcessDestinationProbe::new(
            local_host,
            identity.session_context.clone(),
        )),
        Arc::new(SshDestinationProbe::new(
            env,
            identity.process_machine_id,
            DEFAULT_PROBE_TIMEOUT,
            DEFAULT_ROUTED_DELIVERY_TIMEOUT,
            None,
            authority,
        )),
    );
    let client = FederatedMcpHost::new(destinations, Arc::new(probe))
        .with_attention_fanout(attention_fanout(global_root));
    client.call_tool("orbit.attention", input, identity.session_context)
}

fn attention_input(workspace: Option<&str>) -> Value {
    match workspace.map(str::trim).filter(|value| !value.is_empty()) {
        None | Some("all") => json!({ "all": true }),
        Some(selector) => json!({ "workspace": [selector] }),
    }
}

fn attention_fanout(global_root: &Path) -> federated::AttentionFanout {
    let mut fanout = federated::AttentionFanout {
        host_registry_root: Some(global_root.to_path_buf()),
        ..Default::default()
    };
    if let Ok(registry) = load_host_registry(global_root) {
        fanout.host_names = registry
            .hosts()
            .entries()
            .iter()
            .map(|host| (host.machine_id.clone(), host.name.clone()))
            .collect();
        if let Some(local) = registry.local() {
            fanout
                .host_names
                .insert(local.id.clone(), local.name.clone());
        }
    }
    fanout
}
