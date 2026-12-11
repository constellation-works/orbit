//! Machine-bound MCP host state, definitions and workspace calls.

use orbit_cmd::registry_runtime::{RegisteredRuntimeFactory, ResolvedWorkspaceSelection};
use orbit_cmd::task_owner::{TaskOwnerLookup, WorkspaceIdentity};
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::workflow::WorkflowVerb;
use orbit_common::{BoundWorkspaceRemedy, Env, NotFoundKind, OrbitError};
use orbit_core::Core;
use orbit_core::app::plugin::{
    HostPluginMcpCache, HostPluginMcpSurface, execute_global_plugin_tool,
};
use orbit_core::app::resident::route_resident_workspace_write_to_broker;
use orbit_core::app::tool::{
    GlobalAuditStoreCache, GlobalToolCall, ToolEntryPoint,
    execute_global_in_process_tool_dispatch_with_audit_writer,
};
use orbit_core::app::{agent, plugin, tool, workspace};
use orbit_mcp::federated;
use orbit_mcp::{McpHost, McpSessionAuthority};
use orbit_types::tool::{
    McpToolDefinition, ToolSessionContext, tool_family, tool_family_call, tool_operation_name,
};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use super::dispatch::{call_workspace_selector, execute_core_tool};
use super::runtime_cache::{
    OPENED_WORKSPACE_RUNTIME_LOG, RUNTIME_OPEN_LOG_TARGET, WorkspaceRuntimeCache,
};
use super::serve::ID_RESOLVED_WORKSPACE_TOOLS;

/// One MCP server bound to the executing machine.
pub(super) struct ServerMcpHost {
    pub(super) global_root: PathBuf,
    process_machine_id: String,
    process_machine_name: String,
    /// What every discovery envelope says about this host [ORB-14448].
    host_facts: orbit_mcp::HostFacts,
    /// Runtimes this long-lived host has already opened.
    workspace_runtimes: WorkspaceRuntimeCache,
    pub(super) plugin_surface: HostPluginMcpCache,
    definitions: Mutex<Option<CachedMcpDefinitions>>,
    /// Owner-route SSH sessions parked between a claimed worker's calls. The
    /// probe is rebuilt per call, so the pool lives here to outlast it.
    owner_route_sessions: federated::RoutedSessionPool,
    /// One task-registry handle for id-routed owner lookups, so a warm server
    /// does not reopen the registry on every `orbit.task.show`.
    task_owners: TaskOwnerLookup,
    /// One writable audit store for global dispatches, reopened when the
    /// `config.toml` stamp or the database file identity changes.
    audit_store: GlobalAuditStoreCache,
    /// The startup environment this server was composed with. Dispatch reads
    /// it instead of capturing the process environment on each call.
    env: orbit_common::Env,
}

impl ServerMcpHost {
    pub(super) fn new(
        global_root: PathBuf,
        process_machine_id: String,
        process_machine_name: String,
        env: &Env,
    ) -> Self {
        let host_facts = orbit_cmd::hosts::local_host_facts(&global_root, &process_machine_id);
        Self {
            global_root,
            process_machine_id,
            process_machine_name,
            host_facts,
            workspace_runtimes: WorkspaceRuntimeCache::default(),
            plugin_surface: HostPluginMcpCache::new(orbit_core::app::workspace::store_opener()),
            definitions: Mutex::new(None),
            owner_route_sessions: federated::RoutedSessionPool::default(),
            task_owners: TaskOwnerLookup::default(),
            audit_store: GlobalAuditStoreCache::new(orbit_core::app::workspace::store_opener()),
            env: env.clone(),
        }
    }

    pub(super) fn definition(
        &self,
        name: &str,
        context: &ToolSessionContext,
    ) -> Result<McpToolDefinition, OrbitError> {
        let surface = self.advertised_surface()?;
        self.definition_from_advertised(&surface, name, context)
    }

    /// Find `name` in one already-resolved advertised surface, building the
    /// unknown-tool error (with suggestions) from that same snapshot.
    pub(super) fn definition_from_advertised(
        &self,
        surface: &AdvertisedMcpSurface,
        name: &str,
        context: &ToolSessionContext,
    ) -> Result<McpToolDefinition, OrbitError> {
        surface
            .definitions
            .iter()
            .find(|definition| definition.schema.name == name)
            .cloned()
            .ok_or_else(|| {
                let hidden = self.hidden_tool_names_from_surface(
                    context,
                    Some(surface.plugins.as_ref()),
                    Some(&surface.definitions),
                );
                orbit_core::app::tool::unknown_tool_error(
                    name,
                    surface
                        .definitions
                        .iter()
                        .filter(|definition| {
                            definition.schema.builtin && !hidden.contains(&definition.schema.name)
                        })
                        .map(|definition| definition.schema.name.as_str()),
                    &orbit_core::app::tool::tool_suggestion_context(
                        &self.env,
                        ToolEntryPoint::Mcp,
                        context.clone(),
                    ),
                )
            })
    }

    /// Hidden tool names, reusing a resolved plugin snapshot when the
    /// caller already has one. `plugins` is `None` to resolve the snapshot
    /// here, or `Some(snapshot)` to reuse it (`Some(None)` when that
    /// resolution omitted plugin tools, which hides nothing).
    pub(super) fn hidden_tool_names_from_surface(
        &self,
        context: &ToolSessionContext,
        plugins: Option<Option<&Arc<HostPluginMcpSurface>>>,
        definitions: Option<&[McpToolDefinition]>,
    ) -> BTreeSet<String> {
        let owners = match plugins {
            Some(Some(surface)) if !surface.workspace_tool_owners.is_empty() => {
                surface.workspace_tool_owners.clone()
            }
            Some(_) => return BTreeSet::new(),
            None => match self.plugin_surface.resolve(&self.global_root) {
                Ok(surface) if !surface.workspace_tool_owners.is_empty() => {
                    surface.workspace_tool_owners.clone()
                }
                _ => return BTreeSet::new(),
            },
        };
        let switched_off: BTreeSet<String> = if context.workspace.is_some() {
            let Some(probe) = owners.keys().next() else {
                return BTreeSet::new();
            };
            let input = Value::Object(Default::default());
            let probe_definition = definitions.and_then(|definitions| {
                definitions
                    .iter()
                    .find(|definition| &definition.schema.name == probe)
            });
            let Ok((core, _)) =
                self.resolve_workspace_runtime(probe, &input, context, probe_definition)
            else {
                return BTreeSet::new();
            };
            owners
                .values()
                .filter(|plugin_name| {
                    !matches!(
                        plugin::exec(
                            &core,
                            plugin::Command::WorkspaceEnabled((*plugin_name).clone())
                        ),
                        Ok(plugin::Outcome::WorkspaceEnabled(true))
                    )
                })
                .cloned()
                .collect()
        } else {
            self.plugins_off_in_every_workspace(owners.values())
        };
        owners
            .into_iter()
            .filter(|(_, plugin)| switched_off.contains(plugin))
            .map(|(tool, _)| tool)
            .collect()
    }

    /// Reuse the validated combined surface while the plugin snapshot is unchanged.
    /// The plugin cache retains config and its store handle; row and file stamps
    /// pick up lifecycle changes and admission-file edits on the next request.
    pub(super) fn advertised_definitions(&self) -> Result<Arc<Vec<McpToolDefinition>>, OrbitError> {
        Ok(self.advertised_surface()?.definitions)
    }

    /// Resolve the combined surface once: canonical definitions plus the
    /// plugin snapshot they were built from.
    pub(super) fn advertised_surface(&self) -> Result<AdvertisedMcpSurface, OrbitError> {
        let plugins = match self.plugin_surface.resolve(&self.global_root) {
            Ok(plugins) => Some(plugins),
            Err(error) => {
                tracing::warn!(target: "orbit.mcp.plugin", error = %error,
                    "omitting plugin tools from tools/list");
                None
            }
        };
        let mut cached = self
            .definitions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(plugins) = &plugins
            && let Some(previous) = cached.as_ref()
            && Arc::ptr_eq(&previous.plugins, plugins)
        {
            return Ok(AdvertisedMcpSurface {
                definitions: Arc::clone(&previous.value),
                plugins: Some(Arc::clone(plugins)),
            });
        }
        let mut definitions = orbit_mcp::canonical_mcp_tool_definitions()
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        if let Some(plugins) = &plugins {
            definitions.extend(plugins.definitions.iter().cloned());
        }
        definitions.sort_by(|left, right| left.schema.name.cmp(&right.schema.name));
        orbit_types::tool::validate_mcp_tool_definitions(&definitions)
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        let definitions = Arc::new(definitions);
        *cached = plugins.clone().map(|plugins| CachedMcpDefinitions {
            plugins,
            value: Arc::clone(&definitions),
        });
        Ok(AdvertisedMcpSurface {
            definitions,
            plugins,
        })
    }

    /// The plugins every registered checkout on this host has switched off.
    ///
    /// Reads each checkout's `[plugin_enablement]` table only, not a whole
    /// runtime: an unbound `tools/list` should not open every workspace. No
    /// registered checkout means no workspace to be off in, so nothing is.
    pub(super) fn plugins_off_in_every_workspace<'a>(
        &self,
        plugins: impl Iterator<Item = &'a String>,
    ) -> BTreeSet<String> {
        let registry_path =
            orbit_registry::workspace_registry::registry_path_for(&self.global_root);
        let Ok(registry) = orbit_registry::workspace_registry::load_registry_from(&registry_path)
        else {
            return BTreeSet::new();
        };
        if registry.checkouts.is_empty() {
            return BTreeSet::new();
        }
        let mut toggles = Vec::with_capacity(registry.checkouts.len());
        for checkout in &registry.checkouts {
            let roots = orbit_config::ConfigRoots::new(&self.global_root, &checkout.orbit_dir);
            match orbit_config::load_workspace_plugin_enablement(&roots) {
                Ok(checkout_toggles) => toggles.push(checkout_toggles),
                // An unreadable checkout may still serve the plugin.
                Err(_) => return BTreeSet::new(),
            }
        }
        plugins
            .filter(|plugin| {
                toggles
                    .iter()
                    .all(|checkout| checkout.get(plugin.as_str()) == Some(&false))
            })
            .cloned()
            .collect()
    }

    /// The selector this call lands in: the call's own, else the session's.
    fn workspace_selector<'a>(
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

    fn workspace_required(&self, name: &str) -> OrbitError {
        OrbitError::InvalidInput(format!(
            "tool '{}' requires an explicit workspace selector; first call \
             `orbit_workspace_list` and reuse a returned `ws_*` ID as `workspace`. \
             If no workspace is listed, run `orbit init` and then `orbit workspace init` \
             from the project directory. A selector may also be passed in MCP initialize \
             metadata; Orbit never infers one from the server process cwd",
            orbit_types::tool::mcp_advertised_tool_name(name)
        ))
    }

    fn list_workspaces(&self, input: &Value) -> Result<Value, OrbitError> {
        let include_crews = orbit_mcp::workspace_list_includes_crews(input)?;
        let rows = self.locally_bound_workspaces()?;
        let mut listing =
            orbit_mcp::execute_discovery_tool("orbit.workspace.list", &rows, &self.host_facts)?;
        if include_crews {
            self.attach_crews(&mut listing);
        }
        Ok(listing)
    }

    fn list_federated_workspaces(&self, input: &Value) -> Result<Value, OrbitError> {
        let include_crews = orbit_mcp::workspace_list_includes_crews(input)?;
        let rows = self.locally_bound_workspaces()?;
        let mut listing = orbit_mcp::execute_federated_workspace_discovery(&rows, &self.host_facts);
        if include_crews {
            self.attach_crews(&mut listing);
        }
        Ok(listing)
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
        let selected =
            RegisteredRuntimeFactory::resolve_workspace_selector(&self.global_root, workspace_id)?;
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

    pub(super) fn call_global_tool(
        &self,
        name: &str,
        input: Value,
        context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        execute_global_in_process_tool_dispatch_with_audit_writer(
            &self.env,
            GlobalToolCall {
                opener: orbit_core::app::workspace::store_opener(),
                global_root: &self.global_root,
                name,
                input,
                entry_point: ToolEntryPoint::Mcp,
                session_context: context,
            },
            |params, invocation| {
                self.audit_store.insert_audit_event_record(
                    &self.env,
                    &self.global_root,
                    params,
                    invocation,
                )
            },
            |input| match name {
                "orbit.workspace.list" => self.list_workspaces(&input),
                orbit_mcp::FEDERATED_DESTINATION_WORKSPACE_LIST_TOOL => {
                    self.list_federated_workspaces(&input)
                }
                _ => Err(OrbitError::not_found(NotFoundKind::Tool, name.to_string())),
            },
        )
        .map(|outcome| outcome.value)
    }

    /// A `mcp_scope: global` plugin tool: no workspace to open, so it runs
    /// against the host's plugin records inside Core's audited dispatch.
    pub(super) fn call_global_plugin_tool(
        &self,
        name: &str,
        input: Value,
        context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        execute_global_plugin_tool(
            &self.env,
            orbit_core::app::workspace::store_opener(),
            &self.global_root,
            name,
            input,
            ToolEntryPoint::Mcp,
            context,
        )
    }

    pub(super) fn resolve_workspace_runtime(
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
    fn open_observation_runtime(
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
                let core = RegisteredRuntimeFactory::open_registered_checkout_core_for(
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
                &self.global_root,
                selector,
            )
            .map_err(|error| {
                if error.unknown_workspace_selector_details().is_some()
                    && explicit.is_some()
                    && let Some(bound) = Self::workspace_selector(None, context)
                    && let Ok(workspace) = RegisteredRuntimeFactory::resolve_workspace_selector(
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
    /// replica binding to `acts.host_workspace`.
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
                Err(error) => {
                    if !host.eq_ignore_ascii_case(&self.process_machine_id)
                        && !host.eq_ignore_ascii_case(&self.process_machine_name)
                    {
                        return Err(error);
                    }
                }
            }
        }
        if let Some(selector) = explicit {
            return RegisteredRuntimeFactory::resolve_workspace_selector(
                &self.global_root,
                selector,
            )
            .map_err(|error| {
                if error.unknown_workspace_selector_details().is_some()
                    && let Some(bound) = Self::workspace_selector(None, context)
                    && let Ok(workspace) = RegisteredRuntimeFactory::resolve_workspace_selector(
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
            for task_id in &targets {
                if let Some(holder) =
                    orbit_cmd::hosts::remote_task_holder(&self.global_root, task_id)?
                {
                    return Err(orbit_cmd::hosts::task_prefix_remote(task_id, &holder));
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
            let selected =
                RegisteredRuntimeFactory::resolve_workspace_selector(&self.global_root, bound)?;
            if orbit_cmd::hosts::checkout_owned_by_local_host(&self.global_root, &selected)? {
                return Ok(selected);
            }
        }
        orbit_cmd::hosts::resolve_acts_host_workspace(&self.env, &self.global_root)
    }

    /// A workspace-optional tool called with no selector at all: the
    /// answering host reads every workspace homed on it, which the caller
    /// of [`Self::call_workspace_tool`] requests by stamping `all: true`.
    /// A worker-bound call never aggregates; its binding names its owner.
    fn workspace_optional_aggregate(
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
        RegisteredRuntimeFactory::resolve_workspace_selector(&self.global_root, &workspace_id)
    }

    pub(super) fn audit_global_failure(
        &self,
        name: &str,
        input: Value,
        context: ToolSessionContext,
        error: OrbitError,
    ) -> Result<Value, OrbitError> {
        execute_global_in_process_tool_dispatch_with_audit_writer(
            &self.env,
            GlobalToolCall {
                opener: orbit_core::app::workspace::store_opener(),
                global_root: &self.global_root,
                name,
                input,
                entry_point: ToolEntryPoint::Mcp,
                session_context: context,
            },
            |params, invocation| {
                self.audit_store.insert_audit_event_record(
                    &self.env,
                    &self.global_root,
                    params,
                    invocation,
                )
            },
            move |_| Err(error),
        )
        .map(|outcome| outcome.value)
    }

    pub(super) fn call_workspace_tool(
        &self,
        name: &str,
        mut input: Value,
        mut context: ToolSessionContext,
        definition: Option<&McpToolDefinition>,
    ) -> Result<Value, OrbitError> {
        if name == "orbit.attention" {
            return self.call_attention_tool(input, context);
        }
        if let Err(error) = orbit_mcp::validate_family_action(name, &input) {
            return self.audit_global_failure(name, input, context, error);
        }
        // Routing and the capability class key on the operation a family
        // call reaches; the call itself keeps the name the caller gave.
        let operation = tool_operation_name(name, &input).to_string();
        if let Some(binding) = &context.worker_invocation
            && binding.execution.machine_id == self.process_machine_id
            && binding.owner_machine_id != self.process_machine_id
            && (operation.starts_with("orbit.task.")
                || operation.starts_with("orbit.friction.")
                || operation.starts_with("orbit.notice."))
        {
            if operation == "orbit.task.artifact.put" {
                // The put's spec refuses unknown fields, and a family call's
                // `action` names the operation rather than being one of them.
                if tool_family(name).is_some()
                    && let Some(fields) = input.as_object_mut()
                {
                    fields.remove("action");
                }
                let cwd = std::env::current_dir()?;
                input = orbit_cmd::prepare_remote_task_artifact_put(
                    input,
                    Some(&cwd),
                    Some(&cwd),
                    context.transport,
                )?;
                // The prepared payload keeps attachment fields only; a family
                // call still names its action.
                if tool_family(name).is_some() {
                    input = tool_family_call(&operation, input).1;
                }
            }
            if let Some(selector) = call_workspace_selector(&input)?
                && selector != binding.owner_destination
                && selector != binding.owner_workspace_id
                && !std::env::current_dir().ok().is_some_and(|cwd| {
                    std::fs::canonicalize(selector).is_ok_and(|path| path == cwd)
                })
            {
                return Err(OrbitError::PolicyDenied(
                    "worker workspace binding mismatch".into(),
                ));
            }
            if let Some(object) = input.as_object_mut() {
                object.insert(
                    "workspace".into(),
                    Value::String(binding.owner_destination.clone()),
                );
            }
            let remotes = federated::load_destinations(&self.global_root)?;
            let destinations = federated::federated_membership(
                self.process_machine_id.clone(),
                self.process_machine_name.clone(),
                remotes,
            );
            context.workspace = Some(binding.owner_destination.clone());
            let probe = federated::SshDestinationProbe::new(
                &self.env,
                self.process_machine_id.clone(),
                federated::DEFAULT_PROBE_TIMEOUT,
                federated::DEFAULT_ROUTED_DELIVERY_TIMEOUT,
                context.orchestrator.clone(),
                McpSessionAuthority::Agent,
            )
            .with_session_pool(self.owner_route_sessions.clone());
            return federated::FederatedMcpHost::new(destinations, Arc::new(probe))
                .call_tool(name, input, context);
        }
        if self.workspace_optional_aggregate(name, &input, &context, definition)
            && let Some(object) = input.as_object_mut()
        {
            object.insert("all".into(), Value::Bool(true));
        }
        // An authenticated resident broker resolves the target of a scoped write.
        // Resolve only this session's binding before handing it the selector.
        let broker_home = Self::workspace_selector(None, &context)
            .filter(|_| {
                context.worker_invocation.is_none()
                    && route_resident_workspace_write_to_broker(&self.env, &operation)
            })
            .map(|home| serde_json::json!({"workspace": home}));
        let (core, selected) = match self.resolve_workspace_runtime(
            name,
            broker_home.as_ref().unwrap_or(&input),
            &context,
            definition,
        ) {
            Ok(resolved) => resolved,
            Err(error) => {
                return self.audit_global_failure(name, input, context, error);
            }
        };
        let repo_root = selected.checkout.repo_root.to_string_lossy().into_owned();

        context.workspace_id = Some(selected.workspace.id.clone());
        context.workspace = Some(repo_root.clone());
        context.process_machine_id = Some(self.process_machine_id.clone());
        context.process_machine_name = Some(self.process_machine_name.clone());

        if broker_home.is_none()
            && let Some(object) = input.as_object_mut()
            && object.contains_key("workspace")
        {
            object.insert("workspace".to_string(), Value::String(repo_root));
        }

        // Destination catalog-role gate [ORB-11021]: refuse before the tool body
        // runs. Unclassified and execute-class tools pass and keep their own auth.
        if let Err(error) = federated::ensure_tool_class_held(
            &operation,
            federated::CapabilityClasses::for_checkout(&selected.workspace, &selected.checkout),
        ) {
            return tool::exec(
                &core,
                tool::Command::AuditRefusal {
                    name: name.to_string(),
                    input,
                    entry_point: ToolEntryPoint::Mcp,
                    session: context,
                    error,
                },
            )?
            .into_value();
        }

        let forward_warning = selected.forward_warning();
        if let Some(warning) = forward_warning.as_deref() {
            tracing::warn!(
                workspace_id = %selected.workspace.id,
                workspace_name = %selected.workspace.name,
                "{warning}"
            );
        }
        let is_worker_read = input.get("_worker_read").is_some();
        let owner = WorkspaceIdentity {
            id: selected.workspace.id.clone(),
            name: selected.workspace.name.clone(),
        };
        let mut output = execute_core_tool(&core, name, input, context, Some(&owner))?;
        if !is_worker_read && let Some(warning) = forward_warning {
            attach_workspace_forward_warning(&mut output, warning);
        }
        Ok(output)
    }
}

impl ServerMcpHost {
    /// Active local checkouts that can lend an observation runtime, skipping
    /// any checkout whose observational open fails (for example, a pending
    /// rebind) so healthy siblings remain readable.
    fn open_local_aggregate_observation_runtime(
        &self,
        name: &str,
        class: federated::McpToolClass,
        mut first_open_error: Option<OrbitError>,
    ) -> Result<(ResolvedWorkspaceSelection, Arc<Core>), OrbitError> {
        let registry_path =
            orbit_registry::workspace_registry::registry_path_for(&self.global_root);
        let registry = orbit_registry::workspace_registry::load_validated_registry_from(
            &registry_path,
            orbit_registry::workspace_registry::WorkspaceValidationMode::InMemory,
        )?;
        let candidates: Vec<String> =
            orbit_registry::workspace_registry::local_workspaces(&registry)
                .filter(|(workspace, checkout)| {
                    workspace.status == orbit_types::workspace::WorkspaceStatus::Active
                        && federated::CapabilityClasses::for_checkout(workspace, checkout)
                            .holds(class)
                })
                .map(|(workspace, _)| workspace.id.clone())
                .collect();
        for workspace_id in candidates {
            let selected = match RegisteredRuntimeFactory::resolve_workspace_selector(
                &self.global_root,
                &workspace_id,
            ) {
                Ok(selected) => selected,
                Err(error) => {
                    first_open_error.get_or_insert(error);
                    continue;
                }
            };
            match self.open_observation_runtime(&selected) {
                Ok(core) => return Ok((selected, core)),
                Err(error) => {
                    first_open_error.get_or_insert(error);
                }
            }
        }
        Err(first_open_error.unwrap_or_else(|| self.workspace_required(name)))
    }

    /// Resolve and observationally open the first selector in a `candidate_read`
    /// batch that can lend a runtime, falling back to any other openable local
    /// checkout so `orbit.attention` can read healthy siblings and report
    /// checkout-scoped degradation for the failing ones.
    fn open_candidate_attention_runtime(
        &self,
        selectors: &[String],
        forward_warnings: &mut Vec<String>,
    ) -> Result<(ResolvedWorkspaceSelection, Arc<Core>), OrbitError> {
        let mut first_open_error: Option<OrbitError> = None;
        for selector in selectors {
            let Ok(selected) =
                RegisteredRuntimeFactory::resolve_workspace_selector(&self.global_root, selector)
            else {
                continue;
            };
            match self.open_observation_runtime(&selected) {
                Ok(core) => {
                    if let Some(warning) = selected.forward_warning() {
                        forward_warnings.push(warning);
                    }
                    return Ok((selected, core));
                }
                Err(error) => {
                    first_open_error.get_or_insert(error);
                }
            }
        }
        self.open_local_aggregate_observation_runtime(
            "orbit.attention",
            federated::McpToolClass::Unclassified,
            first_open_error,
        )
    }

    // Attention owns a list-valued scope, unlike the ordinary single-selector route.
    // Validate the original binding before opening any other workspace.
    fn call_attention_tool(
        &self,
        mut input: Value,
        mut context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        let bound = Self::workspace_selector(None, &context).map(str::to_owned);
        let selectors =
            orbit_common::protocol::tool_input::optional_string_list_alias(&input, &["workspace"])?
                .unwrap_or_default();
        let mut forward_warnings: Vec<String> = Vec::new();
        let (selected, core) = if let Some(bound) = bound {
            let selected =
                RegisteredRuntimeFactory::resolve_workspace_selector(&self.global_root, &bound)?;
            if let Some(warning) = selected.forward_warning() {
                forward_warnings.push(warning);
            }
            let refused = || orbit_common::governance::attention::attention_scope_refusal();
            if input["all"] == true || input.get("host").is_some() {
                return Err(refused());
            }
            for selector in &selectors {
                let other = RegisteredRuntimeFactory::resolve_workspace_selector(
                    &self.global_root,
                    selector,
                )
                .map_err(|_| refused())?;
                if other.workspace.id != selected.workspace.id {
                    return Err(refused());
                }
                if let Some(warning) = other.forward_warning()
                    && !forward_warnings.contains(&warning)
                {
                    forward_warnings.push(warning);
                }
            }
            if !selectors.is_empty() {
                input["workspace"] = serde_json::json!([selected.workspace.id]);
            }
            context.workspace_id = Some(selected.workspace.id.clone());
            context.workspace = Some(selected.checkout.repo_root.to_string_lossy().into_owned());
            let core = self.open_observation_runtime(&selected)?;
            (selected, core)
        } else {
            context.workspace_id = None;
            context.workspace = None;
            let candidate_read = input.get("candidate_read") == Some(&Value::Bool(true))
                && context.mcp_client_name.as_deref()
                    == Some(orbit_common::governance::attention::ATTENTION_AGGREGATOR_CLIENT);
            if candidate_read && !selectors.is_empty() {
                self.open_candidate_attention_runtime(&selectors, &mut forward_warnings)?
            } else if let Some(selector) = selectors.first() {
                let selected = RegisteredRuntimeFactory::resolve_workspace_selector(
                    &self.global_root,
                    selector,
                )?;
                if let Some(warning) = selected.forward_warning() {
                    forward_warnings.push(warning);
                }
                let core = self.open_observation_runtime(&selected)?;
                (selected, core)
            } else {
                input["all"] = Value::Bool(true);
                self.open_local_aggregate_observation_runtime(
                    "orbit.attention",
                    federated::McpToolClass::Unclassified,
                    None,
                )?
            }
        };
        context.process_machine_id = Some(self.process_machine_id.clone());
        context.process_machine_name = Some(self.process_machine_name.clone());
        let mut output = execute_core_tool(&core, "orbit.attention", input, context, None)?;
        for warning in forward_warnings {
            tracing::warn!(
                workspace_id = %selected.workspace.id,
                workspace_name = %selected.workspace.name,
                "{warning}"
            );
            attach_workspace_forward_warning(&mut output, warning);
        }
        Ok(output)
    }
}

/// The combined tool surface and the plugin snapshot it was built from.
struct CachedMcpDefinitions {
    plugins: Arc<HostPluginMcpSurface>,
    value: Arc<Vec<McpToolDefinition>>,
}

/// One advertised-definitions resolution: the combined definitions and
/// the plugin snapshot they were built from (`None` when the plugin read
/// failed and plugin tools were omitted).
pub(super) struct AdvertisedMcpSurface {
    pub(super) definitions: Arc<Vec<McpToolDefinition>>,
    pub(super) plugins: Option<Arc<HostPluginMcpSurface>>,
}

/// Attach a retired-name forwarding warning to an MCP tool payload without
/// dropping existing fields. Non-object payloads are wrapped using the same
/// `items`/`value` shape `mcp_structured_content` already applies.
fn attach_workspace_forward_warning(output: &mut Value, warning: String) {
    if !output.is_object() {
        let wrapped = match std::mem::replace(output, Value::Null) {
            Value::Array(items) => serde_json::json!({ "items": items }),
            other => serde_json::json!({ "value": other }),
        };
        *output = wrapped;
    }
    if let Some(object) = output.as_object_mut() {
        match object.get_mut("warnings") {
            Some(Value::Array(warnings)) => {
                if !warnings.iter().any(|item| item.as_str() == Some(&warning)) {
                    warnings.push(Value::String(warning));
                }
            }
            _ => {
                object.insert(
                    "warnings".to_string(),
                    Value::Array(vec![Value::String(warning)]),
                );
            }
        }
    }
}
