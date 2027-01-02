use orbit_cmd::registry_runtime::{RegisteredRuntimeFactory, ResolvedWorkspaceSelection};
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::workflow::WorkflowVerb;
use orbit_common::{BoundWorkspaceRemedy, OrbitError};
use orbit_core::Core;
use orbit_core::app::{agent, workspace};
use orbit_mcp::federated;
use orbit_types::tool::{McpToolDefinition, ToolSessionContext, tool_family, tool_operation_name};
use serde_json::Value;
use std::sync::Arc;

use super::ServerMcpHost;
use crate::command::mcp::server::dispatch::call_workspace_selector;
use crate::command::mcp::server::runtime_cache::{
    OPENED_WORKSPACE_RUNTIME_LOG, RUNTIME_OPEN_LOG_TARGET,
};
use crate::command::mcp::server::serve::ID_RESOLVED_WORKSPACE_TOOLS;

impl ServerMcpHost {
    /// The selector this call lands in: the call's own, else the session's.
    pub(super) fn workspace_selector<'a>(
        explicit: Option<&'a str>,
        context: &'a ToolSessionContext,
    ) -> Option<&'a str> {
        explicit.or_else(|| {
            context
                .workspace
                .as_deref()
                .map(str::trim)
                .filter(|selector| !selector.is_empty())
        })
    }

    pub(super) fn workspace_required(&self, name: &str) -> OrbitError {
        OrbitError::InvalidInput(format!(
            "tool '{}' requires an explicit workspace selector; first call \
             `orbit_workspace_list` and reuse a returned `ws_*` ID as `workspace`. \
             If no workspace is listed, run `orbit init` and then `orbit workspace init` \
             from the project directory. A selector may also be passed in MCP initialize \
             metadata; Orbit never infers one from the server process cwd",
            orbit_types::tool::mcp_advertised_tool_name(name)
        ))
    }

    pub(super) fn list_workspaces(&self, input: &Value) -> Result<Value, OrbitError> {
        let include_crews = orbit_mcp::workspace_list_includes_crews(input)?;
        let rows = self.locally_bound_workspaces()?;
        let mut listing =
            orbit_mcp::execute_discovery_tool("orbit.workspace.list", &rows, &self.host_facts)?;
        if include_crews {
            self.attach_crews(&mut listing);
        }
        Ok(listing)
    }

    pub(super) fn list_federated_workspaces(&self, input: &Value) -> Result<Value, OrbitError> {
        let include_crews = orbit_mcp::workspace_list_includes_crews(input)?;
        let rows = self.locally_bound_workspaces()?;
        let mut listing = orbit_mcp::execute_federated_workspace_discovery(&rows, &self.host_facts);
        if include_crews {
            self.attach_crews(&mut listing);
        }
        Ok(listing)
    }

    pub(in crate::command::mcp::server) fn resolve_workspace_runtime(
        &self,
        name: &str,
        input: &Value,
        context: &ToolSessionContext,
        definition: Option<&McpToolDefinition>,
    ) -> Result<(Arc<Core>, ResolvedWorkspaceSelection), OrbitError> {
        let selected = self.workspace_selection(name, input, context, definition)?;
        // Canonical dotted name: the MCP adapter maps the advertised
        // underscore form before this host sees the call. Federated workspace
        // discovery without crews does not open a runtime. Crew attachment
        // keeps the writable open below.
        let core = if tool_operation_name(name, input) == WorkflowVerb::RunObserve.tool_name() {
            self.open_observation_runtime(&selected)?
        } else {
            self.open_selected_runtime(&selected)?
        };
        Ok((core, selected))
    }

    /// Stored-record observation. The workspace open that precedes the handler
    /// must not reconcile stale runs or repair tasks, and this core must
    /// not occupy the writable cache: a later ordinary tool, including
    /// `orbit.workflow.run.show`, still reconciles on its own open.
    pub(super) fn open_observation_runtime(
        &self,
        selected: &ResolvedWorkspaceSelection,
    ) -> Result<Arc<Core>, OrbitError> {
        let host_plugins = self
            .plugin_surface
            .host_installed_plugin_rows(&self.global_root)
            .unwrap_or_default();
        self.workspace_runtimes.resolve_observation(
            &self.global_root,
            selected,
            host_plugins,
            || {
                let core = RegisteredRuntimeFactory::open_registered_checkout_observational_core(
                    &self.env,
                    &self.global_root,
                    &selected.workspace,
                    &selected.checkout,
                )?;
                tracing::debug!(
                    target: RUNTIME_OPEN_LOG_TARGET,
                    workspace_id = %selected.workspace.id,
                    "{OPENED_WORKSPACE_RUNTIME_LOG}"
                );
                Ok(core)
            },
        )
    }

    /// A workspace-optional tool called with no selector at all: the
    /// answering host reads every workspace homed on it, which the caller
    /// of [`Self::call_workspace_tool`] requests by stamping `all: true`.
    /// A worker-bound call never aggregates; its binding names its owner.
    pub(super) fn workspace_optional_aggregate(
        &self,
        name: &str,
        input: &Value,
        context: &ToolSessionContext,
        definition: Option<&McpToolDefinition>,
    ) -> bool {
        matches!(name, "orbit.notice.list" | "orbit.attention")
            && context.worker_invocation.is_none()
            && call_workspace_selector(input)
                .ok()
                .flatten()
                .is_none_or(|selector| selector.trim().is_empty())
            && Self::workspace_selector(None, context).is_none()
            && match definition {
                Some(definition) => definition.rules.workspace_optional,
                None => self
                    .definition(name, context)
                    .is_ok_and(|definition| definition.rules.workspace_optional),
            }
    }

    /// This machine's workspaces with a local checkout, read without
    /// persisting any registry maintenance.
    fn locally_bound_workspaces(&self) -> Result<Vec<workspace::WorkspaceListRow>, OrbitError> {
        let registry_path =
            orbit_registry::workspace_registry::registry_path_for(&self.global_root);
        let selection = workspace::WorkspaceListSelection::LocallyBound;
        Ok(workspace::list_host_workspaces(&registry_path, selection)?.rows)
    }

    /// Add each listed workspace's effective crews, read from its own
    /// runtime. A workspace whose runtime cannot open reports `crews_error`
    /// instead, so one broken checkout does not hide the others' crews.
    fn attach_crews(&self, listing: &mut Value) {
        let Some(rows) = listing.get_mut("workspaces").and_then(Value::as_array_mut) else {
            return;
        };
        for row in rows {
            let Some(workspace_id) = row.get("id").and_then(Value::as_str).map(str::to_string)
            else {
                continue;
            };
            match self.workspace_crews(&workspace_id) {
                Ok(crews) => row["crews"] = crews,
                Err(error) => row["crews_error"] = Value::String(error.to_string()),
            }
        }
    }

    fn workspace_crews(&self, workspace_id: &str) -> Result<Value, OrbitError> {
        let selected = RegisteredRuntimeFactory::resolve_workspace_selector(
            &self.env,
            &self.global_root,
            workspace_id,
        )?;
        let core = self.open_selected_runtime(&selected)?;
        agent::exec(
            &core,
            agent::Command::CrewDiscovery {
                workspace_id: selected.workspace.id,
                owner_machine_id: selected.workspace.owner_machine_id,
            },
        )?
        .into_value()
    }

    /// The shared long-lived core for one resolved checkout.
    ///
    /// Ordinary workspace tools and crew attachment use this open, which
    /// reconciles stale runs. Observation does not.
    fn open_selected_runtime(
        &self,
        selected: &ResolvedWorkspaceSelection,
    ) -> Result<Arc<Core>, OrbitError> {
        let host_plugins = self
            .plugin_surface
            .host_installed_plugin_rows(&self.global_root)
            .unwrap_or_default();
        self.workspace_runtimes
            .resolve(&self.global_root, selected, host_plugins, || {
                let core = RegisteredRuntimeFactory::open_mcp_serve_checkout_core_for(
                    &self.env,
                    &self.global_root,
                    &selected.workspace,
                    &selected.checkout,
                )?;
                tracing::debug!(
                    target: RUNTIME_OPEN_LOG_TARGET,
                    workspace_id = %selected.workspace.id,
                    "{OPENED_WORKSPACE_RUNTIME_LOG}"
                );
                Ok(core)
            })
    }

    /// Which registered workspace this call lands in.
    ///
    /// `orbit.task.show` and `orbit.task.artifact.get` follow the globally
    /// unique task ID unless the call itself passes `workspace` [ORB-10797]
    /// [ORB-10961] [ORB-12254]: the session's announced workspace is ambient,
    /// like cwd, and is the right default for authoring but the wrong one for
    /// addressing an ID. Linked-worktree runtime identities are also ambient
    /// and must not become a filter. An explicit per-call `workspace` stays a
    /// filter on every tool, so a task owned elsewhere is not found there.
    /// The other id-routed task tools resolve their id the same way when the
    /// session is unbound, which is how a federated route that carries only
    /// the id lands [ORB-14449].
    fn workspace_selection(
        &self,
        name: &str,
        input: &Value,
        context: &ToolSessionContext,
        definition: Option<&McpToolDefinition>,
    ) -> Result<ResolvedWorkspaceSelection, OrbitError> {
        if name == "orbit.decision" {
            orbit_mcp::validate_family_action(name, input)?;
        }
        let explicit = call_workspace_selector(input)?;
        let operation = tool_operation_name(name, input);
        let operation_routed = tool_family(name).is_none() || operation != name;
        if operation_routed && federated::is_decision_raise_call(name, input) {
            return self.decision_raise_workspace_selection(explicit, input, context);
        }
        if explicit.is_none() && operation_routed && federated::is_id_routed_tool(operation) {
            let task_id = orbit_common::governance::task::resolve_task_id_alias(input)?;
            // A v1 server does not relay [ORB-14449]: an id another
            // registered host writes is refused with where it lives, never
            // answered from a local mirror or reported as not found.
            if let Some(holder) = orbit_cmd::hosts::remote_task_holder(&self.global_root, &task_id)?
            {
                return Err(orbit_cmd::hosts::task_prefix_remote(&task_id, &holder));
            }
            // An unbound session — including a federated route that carried
            // only the id — resolves it through this host's task registry.
            if ID_RESOLVED_WORKSPACE_TOOLS.contains(&operation)
                || Self::workspace_selector(None, context).is_none()
            {
                return self.task_owners.resolve(&self.global_root, &task_id);
            }
        }
        if let Some(selector) = Self::workspace_selector(explicit, context) {
            return RegisteredRuntimeFactory::resolve_workspace_selector(
                &self.env,
                &self.global_root,
                selector,
            )
            .map_err(|error| {
                if error.unknown_workspace_selector_details().is_some()
                    && explicit.is_some()
                    && let Some(bound) = Self::workspace_selector(None, context)
                    && let Ok(workspace) = RegisteredRuntimeFactory::resolve_workspace_selector(
                        &self.env,
                        &self.global_root,
                        bound,
                    )
                {
                    // An ID-resolved tool ignores the binding when `workspace`
                    // is omitted, so its retry keeps the filter only by naming
                    // the bound workspace.
                    let remedy = if ID_RESOLVED_WORKSPACE_TOOLS.contains(&operation) {
                        BoundWorkspaceRemedy::PassBoundSelector
                    } else {
                        BoundWorkspaceRemedy::OmitSelector
                    };
                    return error.with_bound_workspace(workspace.workspace.name, remedy);
                }
                error
            });
        }
        if self.workspace_optional_aggregate(name, input, context, definition) {
            return self.local_aggregate_selection(name, federated::McpToolClass::ControlPlane);
        }
        Err(self.workspace_required(name))
    }

    /// Workspace resolution for `orbit.decision.raise`: validates any explicit
    /// `host`, routes task-targeted raises by task owner, and routes non-task
    /// act raises that name `host`, run in an unbound session, or run from a
    /// replica binding to `decision.host_workspace`.
    fn decision_raise_workspace_selection(
        &self,
        explicit: Option<&str>,
        input: &Value,
        context: &ToolSessionContext,
    ) -> Result<ResolvedWorkspaceSelection, OrbitError> {
        let requested_host = federated::decision_raise_requested_host(input);
        if let Some(host) = requested_host {
            let registry = orbit_registry::hosts::load_host_registry(&self.global_root)?;
            match registry.resolve(host) {
                Ok(orbit_registry::hosts::ResolvedHost::Local(_)) => {}
                Ok(orbit_registry::hosts::ResolvedHost::Entry(holder)) => {
                    return Err(OrbitError::host_registry(
                        orbit_common::HostRegistryCode::TaskPrefixRemote,
                        format!(
                            "host '{}' ({}) is another registered host. This MCP server does not \
                             relay: use the federated server (`orbit mcp serve --mode federated`), \
                             or pass a `workspace` selector that host lists",
                            holder.name, holder.machine_id
                        ),
                    ));
                }
                Err(error)
                    if error.host_registry_code()
                        == Some(orbit_common::HostRegistryCode::UnknownHost)
                        && (host == self.process_machine_id
                            || host.eq_ignore_ascii_case(&self.process_machine_name)) => {}
                Err(error) => return Err(error),
            }
        }
        if let Some(selector) = explicit {
            return RegisteredRuntimeFactory::resolve_workspace_selector(
                &self.env,
                &self.global_root,
                selector,
            )
            .map_err(|error| {
                if error.unknown_workspace_selector_details().is_some()
                    && let Some(bound) = Self::workspace_selector(None, context)
                    && let Ok(workspace) = RegisteredRuntimeFactory::resolve_workspace_selector(
                        &self.env,
                        &self.global_root,
                        bound,
                    )
                {
                    return error.with_bound_workspace(
                        workspace.workspace.name,
                        BoundWorkspaceRemedy::OmitSelector,
                    );
                }
                error
            });
        }
        let targets = federated::decision_raise_task_targets(input);
        if !targets.is_empty() {
            let mut holders = Vec::new();
            let result = federated::decision_raise_owner(
                &targets,
                |task_id| {
                    let holder = orbit_cmd::hosts::remote_task_holder(&self.global_root, task_id)?;
                    let machine = holder.as_ref().map(|entry| entry.machine_id.clone());
                    holders.push(holder);
                    Ok::<_, OrbitError>(machine)
                },
                || Ok(Some(None)),
            );
            match result {
                Ok(_) => {}
                Err(federated::DecisionOwnerError::Resolve(error)) => return Err(error),
                Err(
                    federated::DecisionOwnerError::Mixed { .. }
                    | federated::DecisionOwnerError::Requested { .. },
                ) => {
                    if let Some((index, holder)) = holders
                        .iter()
                        .enumerate()
                        .find_map(|(index, holder)| holder.as_ref().map(|holder| (index, holder)))
                    {
                        return Err(orbit_cmd::hosts::task_prefix_remote(
                            &targets[index],
                            holder,
                        ));
                    }
                }
            }
            match self.task_owners.resolve(&self.global_root, &targets[0]) {
                Ok(selected) => return Ok(selected),
                Err(error)
                    if matches!(error, OrbitError::NotFound { .. })
                        && Self::workspace_selector(None, context).is_some() =>
                {
                    if let Some(bound) = Self::workspace_selector(None, context) {
                        return RegisteredRuntimeFactory::resolve_workspace_selector(
                            &self.env,
                            &self.global_root,
                            bound,
                        );
                    }
                }
                Err(error) => return Err(error),
            }
        }
        if !federated::decision_raise_has_proposed_acts(input) {
            if let Some(bound) = Self::workspace_selector(None, context) {
                return RegisteredRuntimeFactory::resolve_workspace_selector(
                    &self.env,
                    &self.global_root,
                    bound,
                );
            }
            return Err(OrbitError::InvalidInput(
                "`task_id` is required when raising a decision without `acts`".into(),
            ));
        }
        if requested_host.is_none()
            && let Some(bound) = Self::workspace_selector(None, context)
        {
            let selected = RegisteredRuntimeFactory::resolve_workspace_selector(
                &self.env,
                &self.global_root,
                bound,
            )?;
            if orbit_cmd::hosts::checkout_owned_by_local_host(&self.global_root, &selected)? {
                return Ok(selected);
            }
        }
        orbit_cmd::hosts::resolve_decision_host_workspace(&self.env, &self.global_root)
    }

    /// An active local checkout that can lend the aggregate its runtime.
    /// Coordination-store aggregates require an owner; attention can borrow
    /// a replica because its sources enforce authority for each checkout.
    fn local_aggregate_selection(
        &self,
        name: &str,
        class: federated::McpToolClass,
    ) -> Result<ResolvedWorkspaceSelection, OrbitError> {
        let registry_path =
            orbit_registry::workspace_registry::registry_path_for(&self.global_root);
        let registry = orbit_registry::workspace_registry::load_validated_registry_from(
            &registry_path,
            orbit_registry::workspace_registry::WorkspaceValidationMode::InMemory,
        )?;
        let local = orbit_registry::workspace_registry::local_workspaces(&registry)
            .find(|(workspace, checkout)| {
                workspace.status == orbit_types::workspace::WorkspaceStatus::Active
                    && federated::CapabilityClasses::for_checkout(workspace, checkout).holds(class)
            })
            .map(|(workspace, _)| workspace.id.clone());
        let Some(workspace_id) = local else {
            return Err(self.workspace_required(name));
        };
        RegisteredRuntimeFactory::resolve_workspace_selector(
            &self.env,
            &self.global_root,
            &workspace_id,
        )
    }
}
