use orbit_cmd::registry_runtime::RegisteredRuntimeFactory;
use orbit_cmd::task_owner::WorkspaceIdentity;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_core::app::plugin::execute_global_plugin_tool;
use orbit_core::app::resident::route_resident_workspace_write_to_broker;
use orbit_core::app::tool;
use orbit_core::app::tool::{
    GlobalCallEffect, GlobalToolCall, ToolEntryPoint,
    execute_global_in_process_tool_dispatch_with_audit_writer,
};
use orbit_mcp::federated;
use orbit_mcp::{McpHost, McpSessionAuthority};
use orbit_types::tool::{
    McpToolDefinition, ToolSessionContext, tool_family, tool_family_call, tool_operation_name,
};
use serde_json::Value;
use std::sync::Arc;

use super::{ServerMcpHost, attach_workspace_forward_warning};
use crate::command::mcp::server::dispatch::{call_workspace_selector, execute_core_tool};

impl ServerMcpHost {
    pub(in crate::command::mcp::server) fn call_global_tool(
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
            global_tool_effect(name),
            &self.audit_store,
            |input| match name {
                "orbit.workspace.list" => self.list_workspaces(&input),
                orbit_mcp::FEDERATED_DESTINATION_WORKSPACE_LIST_TOOL => {
                    self.list_federated_workspaces(&input)
                }
                orbit_mcp::ACT_SHOW_TOOL => self.show_acts(&input),
                _ => Err(OrbitError::not_found(NotFoundKind::Tool, name.to_string())),
            },
        )
        .map(|outcome| outcome.value)
    }

    /// A `mcp_scope: global` plugin tool: no workspace to open, so it runs
    /// against the host's plugin records inside Core's audited dispatch.
    pub(in crate::command::mcp::server) fn call_global_plugin_tool(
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

    pub(in crate::command::mcp::server) fn audit_global_failure(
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
            GlobalCallEffect::Refusal,
            &self.audit_store,
            move |_| Err(error),
        )
        .map(|outcome| outcome.value)
    }

    pub(in crate::command::mcp::server) fn call_workspace_tool(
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

    // Attention owns a list-valued scope, unlike the ordinary single-selector route.
    // Validate the original binding before opening any other workspace.
    fn call_attention_tool(
        &self,
        mut input: Value,
        mut context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        let bound = Self::workspace_selector(None, &context).map(str::to_owned);
        let (selected, mut output, forward_warnings) = if let Some(bound) = bound {
            let selectors = orbit_common::protocol::tool_input::optional_string_list_alias(
                &input,
                &["workspace"],
            )?
            .unwrap_or_default();
            let mut forward_warnings: Vec<String> = Vec::new();
            let selected = RegisteredRuntimeFactory::resolve_workspace_selector(
                &self.env,
                &self.global_root,
                &bound,
            )?;
            if let Some(warning) = selected.forward_warning() {
                forward_warnings.push(warning);
            }
            let refused = || orbit_common::governance::attention::attention_scope_refusal();
            if input["all"] == true || input.get("host").is_some() {
                return Err(refused());
            }
            for selector in &selectors {
                let other = RegisteredRuntimeFactory::resolve_workspace_selector(
                    &self.env,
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
            context.process_machine_id = Some(self.process_machine_id.clone());
            context.process_machine_name = Some(self.process_machine_name.clone());
            let core = self.open_observation_runtime(&selected)?;
            let output = execute_core_tool(&core, "orbit.attention", input, context, None)?;
            (selected, output, forward_warnings)
        } else {
            let read = orbit_cmd::hosts::read_local_attention(
                orbit_cmd::hosts::LocalAttentionHost {
                    env: &self.env,
                    global_root: &self.global_root,
                    process_machine_id: &self.process_machine_id,
                    process_machine_name: &self.process_machine_name,
                },
                input,
                context,
                |selected| self.open_observation_runtime(selected),
                || self.workspace_required("orbit.attention"),
            )?;
            (read.selected, read.output, read.forward_warnings)
        };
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

    fn show_acts(&self, input: &Value) -> Result<Value, OrbitError> {
        orbit_mcp::validate_act_show_input(input)?;
        let config = orbit_config::ResolvedConfig::load(
            &self.env,
            &orbit_config::ConfigRoots::global_only(&self.global_root),
        )?;
        let mut doc = config.snapshot.acts_policy().to_json();
        if let Some(object) = doc.as_object_mut() {
            object.insert(
                "machine_id".to_string(),
                Value::String(self.host_facts.machine_id.clone()),
            );
            if let Some(name) = &self.host_facts.machine_name {
                object.insert("machine_name".to_string(), Value::String(name.clone()));
            }
        }
        Ok(doc)
    }
}

/// The audited effect of a server-global tool `call_global_tool` serves.
/// `orbit.workspace.list` is registered read-only, and the federated
/// destination listing is the same read over this machine's rows; any other
/// name is not known here.
fn global_tool_effect(name: &str) -> GlobalCallEffect {
    match name {
        "orbit.workspace.list"
        | orbit_mcp::FEDERATED_DESTINATION_WORKSPACE_LIST_TOOL
        | orbit_mcp::ACT_SHOW_TOOL => GlobalCallEffect::ReadOnly,
        _ => GlobalCallEffect::MayChange,
    }
}
