//! Host routing: task ids to the host their prefix names, and `--host` to the
//! selector that host lists [ORB-14449].
//!
//! The prefix table and the routes are both the host file. Delivery is the
//! federated client the pull drains already use for their owner, opened with
//! the caller's own authority and never more.

use orbit_common::{HostRegistryCode, OrbitError};
use orbit_core::app::host::require_local;
use orbit_mcp::McpSessionAuthority;
use orbit_mcp::federated::{
    self, DEFAULT_PROBE_TIMEOUT, DEFAULT_ROUTED_DELIVERY_TIMEOUT, FederatedMcpHost,
    SshDestinationProbe,
};
use orbit_registry::hosts::{
    HostEntry, HostRegistry, ResolvedHost, TaskPrefixRoute, load_host_registry,
};
use orbit_registry::workspace_registry::{load_registry_from_read_only, registry_path_for};
use std::path::Path;
use std::sync::Arc;

use crate::registry_runtime::RegisteredRuntimeFactory;

/// Where a call that addresses one task by id goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskIdRoute {
    /// This host's prefix, or an id with no parseable prefix: run in-process.
    Local,
    /// A registered remote host writes this id.
    Remote(HostEntry),
}

/// What `--host <host>` with a workspace value resolved to.
///
/// `forward_warning` is the standard retired-name forwarding warning when the
/// workspace value matched a retired name, for the surface to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostWorkspaceRoute {
    /// This host: the workspace's own `ws_*` id, resolved locally.
    Local {
        workspace_id: String,
        forward_warning: Option<String>,
    },
    /// A registered host: the selector it lists, and the entry.
    Remote {
        selector: String,
        holder: HostEntry,
        forward_warning: Option<String>,
    },
}

impl HostWorkspaceRoute {
    /// The retired-name forwarding warning, when the value forwarded.
    pub fn forward_warning(&self) -> Option<&str> {
        match self {
            Self::Local {
                forward_warning, ..
            }
            | Self::Remote {
                forward_warning, ..
            } => forward_warning.as_deref(),
        }
    }
}

/// Route `task_id` by its prefix, or refuse a prefix no host claims.
pub fn route_task_id(global_root: &Path, task_id: &str) -> Result<TaskIdRoute, OrbitError> {
    let registry = load_host_registry(global_root)?;
    route_in(&registry, task_id)
}

fn route_in(registry: &HostRegistry, task_id: &str) -> Result<TaskIdRoute, OrbitError> {
    let table = registry.task_prefix_table();
    match table.route(task_id) {
        TaskPrefixRoute::Local => Ok(TaskIdRoute::Local),
        TaskPrefixRoute::Host(entry) => Ok(TaskIdRoute::Remote(entry)),
        TaskPrefixRoute::Unregistered { prefix } => {
            Err(orbit_registry::hosts::unknown_task_prefix(task_id, &prefix))
        }
    }
}

/// Select the owner of a workspace-less decision raise before delivery.
/// An unregistered primary keeps the CLI's local fallback.
pub fn decision_raise_route(
    global_root: &Path,
    targets: &[String],
    requested_host: Option<&str>,
) -> Result<Option<TaskIdRoute>, OrbitError> {
    use orbit_mcp::federated::{DecisionOwnerError, decision_raise_owner};
    let mut primary_local = None;
    let mut unknown_primary = false;
    let owner = |task: &str| {
        // An unknown primary historically falls back to the ambient workspace;
        // it supplies no owner fact against which later targets can be compared.
        if unknown_primary {
            return Ok(TaskIdRoute::Local);
        }
        let result = match route_task_id(global_root, task) {
            Err(error)
                if error.host_registry_code() == Some(HostRegistryCode::UnknownTaskPrefix)
                    && primary_local != Some(false) =>
            {
                unknown_primary = primary_local.is_none();
                Ok(TaskIdRoute::Local)
            }
            result => result,
        };
        if primary_local.is_none() {
            primary_local = result
                .as_ref()
                .ok()
                .map(|route| matches!(route, TaskIdRoute::Local));
        }
        result
    };
    let requested = || {
        requested_host
            .map(|host| {
                let registry = load_host_registry(global_root)?;
                Ok(match registry.resolve(host)? {
                    ResolvedHost::Local(_) => TaskIdRoute::Local,
                    ResolvedHost::Entry(entry) => TaskIdRoute::Remote(entry.clone()),
                })
            })
            .transpose()
    };
    // Compare machine IDs, not aliases or SSH configuration.
    let mut routes = Vec::new();
    let mut owner = owner;
    let lookup = |task: &str| {
        let route = owner(task)?;
        let id = match &route {
            TaskIdRoute::Local => None,
            TaskIdRoute::Remote(entry) => Some(entry.machine_id.clone()),
        };
        routes.push(route);
        Ok::<_, OrbitError>(id)
    };
    let requested_id = || {
        requested().map(|route| {
            route.map(|route| match route {
                TaskIdRoute::Local => None,
                TaskIdRoute::Remote(entry) => Some(entry.machine_id),
            })
        })
    };
    match decision_raise_owner(targets, lookup, requested_id) {
        Ok(None) => Ok(None),
        Ok(Some(_)) => Ok(routes.into_iter().next()),
        Err(DecisionOwnerError::Resolve(error)) => Err(error),
        Err(DecisionOwnerError::Mixed { .. }) => {
            let host = match &routes[0] {
                TaskIdRoute::Local => "this machine",
                TaskIdRoute::Remote(entry) => &entry.name,
            };
            Err(OrbitError::InvalidInput(format!(
                "an act request runs on one host, and its tasks do not all live on '{host}'"
            )))
        }
        Err(DecisionOwnerError::Requested { .. }) => {
            let host = requested_host.unwrap_or_default();
            let message = match &routes[0] {
                TaskIdRoute::Local => {
                    let registry = load_host_registry(global_root)?;
                    let name = match registry.resolve(host)? {
                        ResolvedHost::Entry(entry) => &entry.name,
                        ResolvedHost::Local(_) => host,
                    };
                    format!(
                        "task {} is held by this machine, not host '{name}'",
                        targets[0]
                    )
                }
                TaskIdRoute::Remote(entry) => format!(
                    "task {} is held by host '{}', not '{host}'",
                    targets[0], entry.name
                ),
            };
            Err(OrbitError::InvalidInput(message))
        }
    }
}

/// The v1 MCP refusal for an id-only call whose prefix is another host's.
/// v1 servers do not relay, so the caller is told where the task lives.
pub fn task_prefix_remote(task_id: &str, holder: &HostEntry) -> OrbitError {
    OrbitError::host_registry(
        HostRegistryCode::TaskPrefixRemote,
        format!(
            "task {task_id} is held by host '{}' ({}). This MCP server does not relay: use the \
             federated server (`orbit mcp serve --mode federated`), which routes the id there, \
             or pass a `workspace` selector that host lists (`orbit host show {}`)",
            holder.name, holder.machine_id, holder.name
        ),
    )
}

/// The registered remote host that holds `task_id`, if one does. An id whose
/// prefix is this host's, unparseable or unregistered is not remote.
pub fn remote_task_holder(
    global_root: &Path,
    task_id: &str,
) -> Result<Option<HostEntry>, OrbitError> {
    Ok(match route_task_id(global_root, task_id) {
        Ok(TaskIdRoute::Remote(entry)) => Some(entry),
        Ok(TaskIdRoute::Local) => None,
        Err(error) if error.host_registry_code() == Some(HostRegistryCode::UnknownTaskPrefix) => {
            None
        }
        Err(error) => return Err(error),
    })
}

/// The federated client a CLI call or a replica GC lookup routes through.
///
/// Only remote destinations are delivered over it: a local id runs
/// in-process before this is ever composed, and the SSH probe cannot open
/// the implicit local destination (it has no SSH target). Keeping it would
/// make every federated `orbit.attention` read report this host as
/// unreachable [ORB-28012]. `authority` is the caller's own; the SSH argv
/// downgrades an operator request from an agent process again.
pub fn routed_client(
    env: &orbit_common::Env,
    global_root: &Path,
    caller_machine_id: &str,
    authority: McpSessionAuthority,
) -> Result<FederatedMcpHost, OrbitError> {
    let registry = load_host_registry(global_root)?;
    let destinations = federated::federated_membership(
        caller_machine_id,
        caller_machine_id,
        registry.hosts().routes(),
    )
    .into_iter()
    .filter(|destination| !destination.is_local())
    .collect::<Vec<_>>();
    let probe = SshDestinationProbe::new(
        env,
        caller_machine_id.to_string(),
        DEFAULT_PROBE_TIMEOUT,
        DEFAULT_ROUTED_DELIVERY_TIMEOUT,
        None,
        authority,
    );
    let root = global_root.to_path_buf();
    Ok(FederatedMcpHost::new(destinations, Arc::new(probe))
        .with_task_prefix_routing(registry.task_prefix_table())
        .with_attention_fanout(federated::AttentionFanout::from_host_registry(
            global_root,
            &registry,
        ))
        .with_local_mirror_hint(Arc::new(move |task_id| {
            local_mirror_workspace(&root, task_id)
        })))
}

/// The local workspace whose store holds a copy of `task_id`, by name.
pub fn local_mirror_workspace(global_root: &Path, task_id: &str) -> Option<String> {
    crate::task_owner::resolve_task_owner(global_root, task_id)
        .ok()
        .map(|selected| selected.workspace.name)
}

/// Resolve `--host <host> --workspace <workspace>` (or `--pull`).
///
/// The host resolves like `orbit host show`. A remote host's live list is
/// read and the matching descriptor's `selector` copied; it is never built by
/// concatenation. Both hosts match with the catalog's selector grammar, and a
/// retired name forwards with its warning on the route.
pub fn resolve_host_workspace(
    env: &orbit_common::Env,
    global_root: &Path,
    host: &str,
    workspace: &str,
) -> Result<HostWorkspaceRoute, OrbitError> {
    let registry = load_host_registry(global_root)?;
    let local = require_local(&registry)?;
    let entry = match registry.resolve(host)? {
        ResolvedHost::Local(_) => {
            return local_workspace(global_root, &local.name, workspace);
        }
        ResolvedHost::Entry(entry) => entry.clone(),
    };
    // Discovery only: the probe that reads the list asks for no authority.
    let client = routed_client(env, global_root, &local.id, McpSessionAuthority::Agent)?;
    let resolved = client.host_workspace_selector(&entry.machine_id, workspace)?;
    Ok(HostWorkspaceRoute::Remote {
        selector: resolved.selector,
        holder: entry,
        forward_warning: resolved.forward_warning,
    })
}

/// The owner selector `orbit run auto --pull <workspace> [--host <host>]`
/// pulls from. Orbit never picks the owner host itself: without `--host`, the
/// value must already be host-qualified, and a `--host` naming this machine is
/// refused because a local backlog drains with plain `orbit run auto`.
pub fn pull_selector(
    env: &orbit_common::Env,
    global_root: &Path,
    host: Option<&str>,
    pull: &str,
) -> Result<String, OrbitError> {
    let Some(host) = host.map(str::trim).filter(|host| !host.is_empty()) else {
        if pull
            .trim()
            .parse::<federated::MachineQualifiedSelector>()
            .is_err()
        {
            return Err(OrbitError::UnknownSelector(format!(
                "'{pull}' is not a host-qualified selector; name the owner with `--host <host>` \
                 (see `orbit host list`), or pass the full selector federated discovery lists \
                 (`orbit_workspace_list`)"
            )));
        }
        return Ok(pull.trim().to_string());
    };
    match resolve_host_workspace(env, global_root, host, pull)? {
        HostWorkspaceRoute::Remote {
            selector,
            forward_warning,
            ..
        } => {
            if let Some(warning) = forward_warning {
                tracing::warn!("{warning}");
            }
            Ok(selector)
        }
        HostWorkspaceRoute::Local { .. } => Err(OrbitError::CapabilityRefused(format!(
            "`--pull` pulls from another host's workspace, and '{host}' is this machine; run \
             plain `orbit run auto` to drain a local backlog"
        ))),
    }
}

/// `--host` naming this machine: the workspace must be one it registers.
fn local_workspace(
    global_root: &Path,
    machine_name: &str,
    workspace: &str,
) -> Result<HostWorkspaceRoute, OrbitError> {
    let registry = load_registry_from_read_only(&registry_path_for(global_root))?.registry;
    let wanted = workspace.trim();
    match orbit_registry::workspace_registry::find_workspace_with_forward(&registry, wanted) {
        Ok(Some(resolved)) => Ok(HostWorkspaceRoute::Local {
            workspace_id: resolved.workspace.id.clone(),
            forward_warning: resolved.forwarded_from.map(|retired| {
                orbit_registry::workspace_registry::workspace_forward_warning(
                    retired,
                    resolved.workspace,
                )
            }),
        }),
        Ok(None) => {
            let listed = registry
                .workspaces
                .iter()
                .map(|workspace| format!("{} ({})", workspace.name, workspace.id))
                .collect::<Vec<_>>();
            Err(OrbitError::StaleRoute(format!(
                "host '{machine_name}' does not list workspace '{wanted}'; it lists: {}",
                if listed.is_empty() {
                    "no workspaces".to_string()
                } else {
                    listed.join(", ")
                }
            )))
        }
        Err(_) => Err(OrbitError::UnknownSelector(format!(
            "'{wanted}' names more than one workspace on host '{machine_name}'; pass the `ws_*` \
             id instead"
        ))),
    }
}

/// The SSH target to run a host-local command on, for the hint a command
/// that rejects `--host` gives. `None` names this machine.
pub fn host_ssh_target(global_root: &Path, host: &str) -> Result<Option<String>, OrbitError> {
    let registry = load_host_registry(global_root)?;
    Ok(match registry.resolve(host)? {
        ResolvedHost::Local(_) => None,
        ResolvedHost::Entry(entry) => Some(entry.ssh.clone()),
    })
}

/// Whether `selection` is owned by this machine (not a replica checkout).
pub fn checkout_owned_by_local_host(
    global_root: &Path,
    selection: &crate::registry_runtime::ResolvedWorkspaceSelection,
) -> Result<bool, OrbitError> {
    if selection.checkout.role == Some(orbit_types::workspace::WorkspaceCheckoutRole::Replica) {
        return Ok(false);
    }
    if let Some(owner) = selection.workspace.owner_machine_id.as_deref()
        && let orbit_registry::MachineIdentityState::Present(identity) =
            orbit_registry::inspect_machine_identity(global_root)?
    {
        return Ok(owner == identity.id);
    }
    Ok(true)
}

/// Resolve `decision.host_workspace` from this host's global configuration and
/// confirm this machine owns the workspace it names.
pub fn resolve_decision_host_workspace(
    env: &orbit_common::Env,
    global_root: &Path,
) -> Result<crate::registry_runtime::ResolvedWorkspaceSelection, OrbitError> {
    configured_decision_host_workspace(env, global_root)?.ok_or_else(|| {
        OrbitError::InvalidInput(
            "this act request needs `decision.host_workspace` in the host's global config.toml \
             (`orbit config set --global decision.host_workspace <workspace>`), naming a \
             workspace this machine owns"
                .into(),
        )
    })
}

/// [`resolve_decision_host_workspace`], or `None` when the key is unset.
pub fn configured_decision_host_workspace(
    env: &orbit_common::Env,
    global_root: &Path,
) -> Result<Option<crate::registry_runtime::ResolvedWorkspaceSelection>, OrbitError> {
    let config = orbit_config::ResolvedConfig::load(
        env,
        &orbit_config::ConfigRoots::global_only(global_root),
    )?;
    let Some(selector) = config.snapshot.decision_host_workspace.as_deref() else {
        return Ok(None);
    };
    let selected = RegisteredRuntimeFactory::resolve_workspace_selector(env, global_root, selector)
        .map_err(|error| {
            OrbitError::InvalidInput(format!(
                "`decision.host_workspace` ('{selector}') does not resolve to an active local \
                 workspace on this host: {error}"
            ))
        })?;
    if !checkout_owned_by_local_host(global_root, &selected)? {
        return Err(OrbitError::InvalidInput(format!(
            "`decision.host_workspace` ('{selector}') must name a workspace this machine owns, not a \
             replica checkout"
        )));
    }
    Ok(Some(selected))
}

/// The registered host a host-qualified selector names, when it is a remote
/// host-file entry. A selector for this machine, or for no entry, is `None`.
pub fn selector_remote_host(
    global_root: &Path,
    selector: &str,
) -> Result<Option<HostEntry>, OrbitError> {
    let Ok(parsed) = selector.parse::<federated::MachineQualifiedSelector>() else {
        return Ok(None);
    };
    let registry = load_host_registry(global_root)?;
    if registry
        .local()
        .is_some_and(|local| local.id == parsed.machine_id())
    {
        return Ok(None);
    }
    Ok(registry
        .hosts()
        .entries()
        .iter()
        .find(|entry| entry.machine_id == parsed.machine_id())
        .cloned())
}
