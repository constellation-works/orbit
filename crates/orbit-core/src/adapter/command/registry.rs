//! Tool registry CRUD: listing, inspection, add/remove, enable/disable, and
//! the registry health check behind `orbit tool doctor`.

use orbit_common::{NotFoundKind, OrbitError};
use orbit_tools::external::ExternalTool;
use orbit_tools::{Tool, ToolContext, tool_suggestions};
use orbit_types::record::OrbitEvent;
use orbit_types::tool::{McpToolDefinition, StoredTool, ToolParam};
use std::path::Path;

use crate::runtime::Base;
use crate::runtime::Host;

#[derive(Debug, Clone)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub active: bool,
    pub builtin: bool,
    pub parameters: Vec<orbit_types::tool::ToolParam>,
    /// Full declared input schema; flat parameter metadata cannot express conditionals.
    pub input_schema: Option<serde_json::Value>,
    /// The `orbit mcp serve` toolset this tool belongs to (`local` for a
    /// tool MCP never advertises); `None` only for an unclassified builtin.
    pub mcp_toolset: Option<orbit_types::tool::McpToolset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DoctorStatus {
    Ok,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct DoctorResult {
    pub tool_name: String,
    pub status: DoctorStatus,
    pub message: String,
}

/// Return runtime-enabled MCP definitions with their workspace scope.
pub fn list_mcp_tool_definitions(rt: &Host) -> Result<Vec<McpToolDefinition>, OrbitError> {
    let stored_tools = rt
        .stored()
        .stores()
        .host_store()
        .read()
        .and_then(|snapshot| snapshot.tool().list())?;
    let mut definitions = rt
        .tool_registry()
        .mcp_tool_definitions()
        .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
    definitions.retain(|definition| {
        stored_tools
            .iter()
            .find(|stored| stored.name == definition.schema.name)
            .is_none_or(|stored| stored.enabled)
    });
    Ok(definitions)
}

pub fn list_tools(rt: &Host) -> Result<Vec<ToolInfo>, OrbitError> {
    list_tools_with_inactive(rt, false)
}

pub fn list_all_tools(rt: &Host) -> Result<Vec<ToolInfo>, OrbitError> {
    list_tools_with_inactive(rt, true)
}

pub fn add_tool(
    rt: &Host,
    name: &str,
    path: &str,
    description: &str,
    parameters: Vec<ToolParam>,
) -> Result<(), OrbitError> {
    let p = Path::new(path);
    if !p.exists() {
        return Err(OrbitError::InvalidInput(format!(
            "path does not exist: {path}"
        )));
    }

    if let Some(schema) = rt.tool_registry().get_schema(name)
        && schema.builtin
    {
        return Err(OrbitError::InvalidInput(format!(
            "cannot overwrite built-in tool '{name}'"
        )));
    }

    let tool = StoredTool {
        name: name.to_string(),
        path: path.to_string(),
        description: description.to_string(),
        enabled: true,
        builtin: false,
        parameters,
    };

    rt.base().with_mutation(|| {
        rt.stored()
            .stores()
            .host_store()
            .write(|tx| tx.tool().put(&tool))?;
        Ok((
            (),
            OrbitEvent::ToolAdded {
                name: name.to_string(),
            },
        ))
    })
}

pub fn remove_tool(rt: &Host, name: &str) -> Result<(), OrbitError> {
    if let Some(schema) = rt.tool_registry().get_schema(name)
        && schema.builtin
    {
        return Err(OrbitError::InvalidInput(format!(
            "cannot remove built-in tool '{name}'; use 'orbit tool disable {name}' instead"
        )));
    }

    rt.base().with_mutation(|| {
        let deleted = rt
            .stored()
            .stores()
            .host_store()
            .write(|tx| tx.tool().delete(name))?;
        if !deleted {
            return Err(OrbitError::not_found(NotFoundKind::Tool, name.to_string()));
        }
        Ok((
            (),
            OrbitEvent::ToolRemoved {
                name: name.to_string(),
            },
        ))
    })
}

pub fn doctor(rt: &Host) -> Result<Vec<DoctorResult>, OrbitError> {
    let tools = list_tools(rt)?;
    let mut results = Vec::new();

    for tool in &tools {
        if !tool.enabled {
            results.push(DoctorResult {
                tool_name: tool.name.clone(),
                status: DoctorStatus::Warning,
                message: "tool is disabled".to_string(),
            });
            continue;
        }

        if tool.description.is_empty() {
            results.push(DoctorResult {
                tool_name: tool.name.clone(),
                status: DoctorStatus::Warning,
                message: "missing description".to_string(),
            });
            continue;
        }

        if !tool.builtin
            && let Some(stored) = rt
                .stored()
                .stores()
                .host_store()
                .read()
                .and_then(|snapshot| snapshot.tool().get(&tool.name))?
            && !stored.path.is_empty()
        {
            let path = std::path::Path::new(&stored.path);
            if !path.exists() {
                results.push(DoctorResult {
                    tool_name: tool.name.clone(),
                    status: DoctorStatus::Error,
                    message: format!("executable not found: {}", stored.path),
                });
                continue;
            }
        }

        results.push(DoctorResult {
            tool_name: tool.name.clone(),
            status: DoctorStatus::Ok,
            message: String::new(),
        });
    }

    Ok(results)
}

pub fn enable_tool(rt: &Host, name: &str) -> Result<(), OrbitError> {
    set_tool_enabled_state(rt, name, true)
}

pub fn disable_tool(rt: &Host, name: &str) -> Result<(), OrbitError> {
    set_tool_enabled_state(rt, name, false)
}

pub(crate) fn show_tool(rt: &Host, name: &str) -> Result<ToolInfo, OrbitError> {
    rt.tool_registry().refuse_family_operation_name(name)?;
    let schema = rt
        .tool_registry()
        .get_schema(name)
        .filter(|_| !rt.tool_registry().is_run_bound(name));
    let Some(schema) = schema else {
        // Disabled external tools are deliberately absent from the executable
        // registry. Their persisted catalog entry remains inspectable, using
        // the same active/enabled distinction as list_all_tools.
        if let Some(stored) = rt
            .stored()
            .stores()
            .host_store()
            .read()
            .and_then(|snapshot| snapshot.tool().get(name))?
            && !stored.builtin
            && !stored.enabled
            && !stored.path.is_empty()
        {
            return Ok(stored_external_tool_info(&stored));
        }
        return Err(OrbitError::not_found(NotFoundKind::Tool, name.to_string()));
    };

    let stored = rt
        .stored()
        .stores()
        .host_store()
        .read()
        .and_then(|snapshot| snapshot.tool().get(name))?;
    let enabled = stored.is_none_or(|s| s.enabled);
    let active = rt.tool_registry().is_active(&schema.name);
    let input_schema = rt.tool_registry().get_input_schema(&schema.name);
    let mcp_toolset = rt.tool_registry().mcp_toolset(&schema.name);

    Ok(ToolInfo {
        name: schema.name,
        description: schema.description,
        enabled,
        active,
        builtin: schema.builtin,
        parameters: schema.parameters,
        input_schema,
        mcp_toolset,
    })
}

pub(crate) fn ensure_tool_agent_facing(rt: &Host, name: &str) -> Result<(), OrbitError> {
    ensure_tool_agent_facing_with_context(rt, name, &ToolContext::default())
}

pub(crate) fn ensure_tool_agent_facing_with_context(
    rt: &Host,
    name: &str,
    context: &ToolContext,
) -> Result<(), OrbitError> {
    if rt.tool_registry().is_active(name) {
        return Ok(());
    }
    if rt.tool_registry().has(name) {
        // A plugin-backed entry is inactive for a reason the loader
        // recorded — a grant the host has not given, a `requires` this
        // host does not satisfy. Report that instead of the built-in
        // surface's answer, which would be wrong for it.
        if let Some(diagnostic) = rt.tool_registry().inactive_diagnostic(name) {
            return Err(OrbitError::PolicyDenied(diagnostic));
        }
        return Err(OrbitError::PolicyDenied(inactive_agent_refusal(name)));
    }
    // A plugin this workspace switched off registers nothing, so its
    // tools would otherwise read as unknown. Name the toggle instead.
    if let Some(owner) = rt.plugin_load().workspace_disabled_owner(name) {
        return Err(plugin_disabled_in_workspace(rt.base(), &owner.name));
    }
    // A plugin refused before tool registration (for example, an unverified
    // grant witness or install path) keeps no entries in the registry. Report
    // its refusal diagnostic rather than claiming the tool does not exist.
    if let Some(diagnostic) = rt
        .plugin_load()
        .refused_tool_diagnostic(name, rt.tool_registry())
    {
        return Err(OrbitError::PolicyDenied(diagnostic.to_string()));
    }
    // Catalog/read failures suppress guidance rather than changing the refusal.
    let definitions = list_mcp_tool_definitions(rt).unwrap_or_default();
    Err(tool_suggestions::unknown_tool_error(
        name,
        definitions
            .iter()
            .filter(|definition| definition.schema.builtin)
            .map(|definition| definition.schema.name.as_str()),
        context,
    ))
}

/// Refuse an `orbit <ns>` verb, before dispatch, when this workspace has
/// switched the plugin off.
pub(crate) fn ensure_plugin_enabled_in_workspace(
    rt: &Host,
    namespace: &str,
) -> Result<(), OrbitError> {
    if rt.plugin_load().is_disabled_in_workspace(namespace) {
        return Err(plugin_disabled_in_workspace(rt.base(), namespace));
    }
    Ok(())
}

fn list_tools_with_inactive(
    rt: &Host,
    include_inactive: bool,
) -> Result<Vec<ToolInfo>, OrbitError> {
    let registry_schemas = if include_inactive {
        rt.tool_registry().all_schemas()
    } else {
        rt.tool_registry().schemas()
    };
    let stored_tools = rt
        .stored()
        .stores()
        .host_store()
        .read()
        .and_then(|snapshot| snapshot.tool().list())?;

    let mut tools: Vec<ToolInfo> = registry_schemas
        .into_iter()
        // A run-bound tool is served only to the managed runs that may
        // call it; no operator listing shows it.
        .filter(|schema| !rt.tool_registry().is_run_bound(&schema.name))
        .map(|schema| {
            let stored = stored_tools.iter().find(|s| s.name == schema.name);
            let enabled = stored.is_none_or(|s| s.enabled);
            let active = rt.tool_registry().is_active(&schema.name);
            let input_schema = rt.tool_registry().get_input_schema(&schema.name);
            let mcp_toolset = rt.tool_registry().mcp_toolset(&schema.name);
            ToolInfo {
                name: schema.name.clone(),
                description: schema.description.clone(),
                enabled,
                active,
                builtin: schema.builtin,
                parameters: schema.parameters,
                input_schema,
                mcp_toolset,
            }
        })
        .collect();

    // Add external tools that are in the store but not yet in the registry
    for stored in &stored_tools {
        if !stored.builtin && !tools.iter().any(|t| t.name == stored.name) {
            tools.push(stored_external_tool_info(stored));
        }
    }

    tools.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(tools)
}

fn plugin_disabled_in_workspace(rt: &Base, plugin: &str) -> OrbitError {
    OrbitError::PluginDisabledInWorkspace {
        plugin: plugin.to_string(),
        workspace: rt.workspace_label(),
    }
}

fn set_tool_enabled_state(rt: &Host, name: &str, enabled: bool) -> Result<(), OrbitError> {
    rt.tool_registry().refuse_family_operation_name(name)?;
    let existing = rt
        .stored()
        .stores()
        .host_store()
        .read()
        .and_then(|snapshot| snapshot.tool().get(name))?;
    let registered = rt.tool_registry().has(name);
    let disabled_external = existing
        .as_ref()
        .is_some_and(|stored| !stored.builtin && !stored.enabled && !stored.path.is_empty());
    if !registered
        && (!disabled_external || rt.plugin_load().workspace_disabled_owner(name).is_some())
    {
        return Err(OrbitError::not_found(NotFoundKind::Tool, name.to_string()));
    }

    if registered && !rt.tool_registry().is_active(name) {
        let changes_stored_state = existing
            .as_ref()
            .map_or(!enabled, |stored| stored.enabled != enabled);
        if !changes_stored_state {
            let state = if enabled { "enabled" } else { "disabled" };
            let verb = if enabled { "enable" } else { "disable" };
            return Err(OrbitError::PolicyDenied(format!(
                "tool '{name}' is inactive on the agent tool surface and is already {state}; \
                     `orbit tool {verb}` would be a no-op"
            )));
        }
    }

    if existing.is_none() {
        let schema = rt
            .tool_registry()
            .get_schema(name)
            .ok_or_else(|| OrbitError::not_found(NotFoundKind::Tool, name.to_string()))?;
        let tool = StoredTool {
            name: name.to_string(),
            path: String::new(),
            description: schema.description.clone(),
            enabled,
            builtin: schema.builtin,
            parameters: schema.parameters.clone(),
        };
        return rt.base().with_mutation(|| {
            rt.stored()
                .stores()
                .host_store()
                .write(|tx| tx.tool().put(&tool))?;
            let event = if enabled {
                OrbitEvent::ToolEnabled {
                    name: name.to_string(),
                }
            } else {
                OrbitEvent::ToolDisabled {
                    name: name.to_string(),
                }
            };
            Ok(((), event))
        });
    }

    rt.base().with_mutation(|| {
        rt.stored()
            .stores()
            .host_store()
            .write(|tx| tx.tool().set_enabled(name, enabled))?;
        let event = if enabled {
            OrbitEvent::ToolEnabled {
                name: name.to_string(),
            }
        } else {
            OrbitEvent::ToolDisabled {
                name: name.to_string(),
            }
        };
        Ok(((), event))
    })
}

/// The refusal for an inactive built-in on the agent surface. Where a supported
/// agent call does the same job, the refusal names it, so the caller is pointed
/// at that call rather than left at a dead end. It never offers a capability
/// override.
fn inactive_agent_refusal(name: &str) -> String {
    let refusal = format!(
        "tool '{name}' is inactive on the agent tool surface; it is an admin/human-only operation not reachable by agents"
    );
    match agent_alternative(name) {
        Some(alternative) => format!("{refusal}. {alternative}"),
        None => refusal,
    }
}

/// The supported agent call that replaces an inactive tool.
fn agent_alternative(name: &str) -> Option<&'static str> {
    match name {
        "orbit.friction.list" => {
            Some("Agents list friction with orbit.search (kind \"friction\", no query)")
        }
        "orbit.friction.show" => Some(
            "Agents read one friction record with orbit.search {\"kind\":\"friction\",\"query\":\"<friction ID>\",\"all\":true} and take the hit whose id equals the friction ID",
        ),
        _ => None,
    }
}

/// Project catalog metadata without adding a tool to the executable registry.
fn stored_external_tool_info(stored: &StoredTool) -> ToolInfo {
    let schema = ExternalTool {
        name: stored.name.clone(),
        path: stored.path.clone(),
        description: stored.description.clone(),
        parameters: stored.parameters.clone(),
    }
    .schema();
    ToolInfo {
        name: schema.name,
        description: schema.description,
        enabled: stored.enabled,
        active: true,
        builtin: false,
        parameters: schema.parameters,
        input_schema: None,
        // A catalogued external tool is never advertised over MCP.
        mcp_toolset: Some(orbit_types::tool::McpToolset::Local),
    }
}
