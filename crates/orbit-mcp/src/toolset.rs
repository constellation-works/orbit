//! `orbit mcp serve` toolsets and roles over any [`McpHost`].
//!
//! A server advertises the definitions of its enabled toolsets (its role's,
//! plus any `--toolset` adds) and refuses a call to any other definition with
//! a structured `toolset_not_enabled` refusal naming the toolset, the serving
//! role and the roles and flag that would allow it, never "unknown tool". A
//! role grants no authority: operator-only tools keep their capability check
//! under every role. The
//! tools stay registered: only this server's listing and dispatch change, so
//! `orbit tool run`, activities and plugin callback sessions are unaffected.
//! Each definition's toolset comes from its registry rules; nothing here names
//! a tool.

use orbit_common::{OrbitError, RemoteToolCode};
use orbit_types::tool::{
    McpRole, McpToolDefinition, McpToolRules, McpToolset, McpToolsetSelection, TOOL_ACTION_FIELD,
    ToolSessionContext, mcp_advertised_tool_name,
};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use crate::McpHost;

/// The host config key that selects a server's toolsets.
pub const MCP_TOOLSETS_CONFIG_KEY: &str = "machine.mcp.toolsets";

/// The host config key that selects a server's default role.
pub const MCP_ROLE_CONFIG_KEY: &str = "machine.mcp.role";

/// The refusal code of a call to a tool outside the server's toolsets.
pub const TOOLSET_NOT_ENABLED_CODE: &str = "toolset_not_enabled";

struct ToolsetFilteredHost {
    inner: Arc<dyn McpHost>,
    selection: McpToolsetSelection,
    surface: Mutex<Option<Arc<FilteredSurface>>>,
    take_audit_warning: fn() -> Option<String>,
}

impl ToolsetFilteredHost {
    fn surface(&self) -> Result<Arc<FilteredSurface>, OrbitError> {
        Ok(self.resolved_surface()?.0)
    }

    /// The filtered surface plus whether the inner host supplied a dynamic
    /// (live) surface, from a single inner resolution.
    fn resolved_surface(&self) -> Result<(Arc<FilteredSurface>, bool), OrbitError> {
        let dynamic = self.inner.dynamic_mcp_tool_definitions()?;
        let is_dynamic = dynamic.is_some();
        let mut cached = self.surface.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(surface) = cached.as_ref()
            && dynamic
                .as_ref()
                .is_none_or(|source| Arc::ptr_eq(source, &surface.source))
        {
            return Ok((Arc::clone(surface), is_dynamic));
        }
        let source = match dynamic {
            Some(source) => source,
            None => Arc::new(self.inner.list_mcp_tool_definitions()?),
        };
        let mut advertised = Vec::with_capacity(source.len());
        let mut withheld = HashMap::new();
        let mut per_action = HashMap::new();
        for definition in source.iter() {
            let toolset = definition.rules.toolset;
            if self
                .selection
                .enables_definition(&definition.rules, &definition.schema.name)
            {
                if !definition.rules.action_toolsets.is_empty() {
                    let canonical = definition.schema.name.clone();
                    let gate = (canonical.clone(), definition.rules.clone());
                    per_action.insert(mcp_advertised_tool_name(&canonical), gate.clone());
                    per_action.insert(canonical, gate);
                }
                advertised.push(definition.clone());
            } else {
                let canonical = definition.schema.name.clone();
                withheld.insert(
                    mcp_advertised_tool_name(&canonical),
                    (canonical.clone(), toolset),
                );
                withheld.insert(canonical.clone(), (canonical, toolset));
            }
        }
        let surface = Arc::new(FilteredSurface {
            source,
            advertised: Arc::new(advertised),
            withheld,
            per_action,
        });
        *cached = Some(Arc::clone(&surface));
        Ok((surface, is_dynamic))
    }
}

impl McpHost for ToolsetFilteredHost {
    fn presentation_enabled(&self) -> bool {
        self.selection.enables(McpToolset::Ui) && self.inner.presentation_enabled()
    }

    fn presentation_disabled_error(&self) -> OrbitError {
        if !self.selection.enables(McpToolset::Ui) {
            return presentation_toolset_not_enabled(self.selection.role());
        }
        self.inner.presentation_disabled_error()
    }

    fn serves_tool_call(&self, name: &str, action: Option<&str>) -> bool {
        let Ok(surface) = self.surface() else {
            return false;
        };
        if surface.withheld.contains_key(name) {
            return false;
        }
        match surface.per_action.get(name) {
            Some((canonical, rules)) => {
                self.selection.enables_call(rules, canonical, action)
                    && self.inner.serves_tool_call(name, action)
            }
            None => self.inner.serves_tool_call(name, action),
        }
    }

    fn list_mcp_tool_definitions(&self) -> Result<Vec<McpToolDefinition>, OrbitError> {
        self.surface()
            .map(|surface| surface.advertised.as_ref().clone())
    }

    fn dynamic_mcp_tool_definitions(
        &self,
    ) -> Result<Option<Arc<Vec<McpToolDefinition>>>, OrbitError> {
        let (surface, is_dynamic) = self.resolved_surface()?;
        if !is_dynamic {
            return Ok(None);
        }
        Ok(Some(Arc::clone(&surface.advertised)))
    }

    fn friction_tag_taxonomy(
        &self,
        session_context: &ToolSessionContext,
    ) -> Result<Option<Vec<(String, String)>>, OrbitError> {
        self.inner.friction_tag_taxonomy(session_context)
    }

    fn hidden_tool_names(&self, session_context: &ToolSessionContext) -> BTreeSet<String> {
        self.inner.hidden_tool_names(session_context)
    }

    fn call_tool(
        &self,
        name: &str,
        input: Value,
        session_context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        let surface = self.surface()?;
        if let Some((canonical, toolset)) = surface.withheld.get(name) {
            return Err(toolset_not_enabled(
                canonical,
                None,
                *toolset,
                self.selection.role(),
            ));
        }
        if let Some((canonical, rules)) = surface.per_action.get(name) {
            let action = input
                .get(TOOL_ACTION_FIELD)
                .and_then(Value::as_str)
                .map(str::trim);
            if !self.selection.enables_call(rules, canonical, action) {
                return Err(toolset_not_enabled(
                    canonical,
                    action,
                    rules.toolset_for_action(action),
                    self.selection.role(),
                ));
            }
        }
        self.inner.call_tool(name, input, session_context)
    }

    fn call_tool_with_audit_warning(
        &self,
        name: &str,
        input: Value,
        context: ToolSessionContext,
    ) -> Result<(Value, Option<String>), OrbitError> {
        // Bracket the whole call on its blocking thread. An inner host may
        // sit behind a claimed-owner bridge or a local federated route.
        let _ = (self.take_audit_warning)();
        let result = self.call_tool(name, input, context);
        let warning = (self.take_audit_warning)();
        result.map(|value| (value, warning))
    }

    fn call_internal_drain(
        &self,
        name: &str,
        input: Value,
        context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        self.inner.call_internal_drain(name, input, context)
    }

    fn refuse_internal_drain(
        &self,
        name: &str,
        input: Value,
        context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        self.inner.refuse_internal_drain(name, input, context)
    }

    fn federated_workspace_selectors(&self) -> bool {
        self.inner.federated_workspace_selectors()
    }
}

/// One inner surface split into what this server advertises and what it
/// withholds, keyed by both canonical and advertised names.
struct FilteredSurface {
    source: Arc<Vec<McpToolDefinition>>,
    advertised: Arc<Vec<McpToolDefinition>>,
    withheld: HashMap<String, (String, McpToolset)>,
    /// Advertised families whose actions span toolsets, gated per action at
    /// call time, by canonical and advertised name.
    per_action: HashMap<String, (String, McpToolRules)>,
}

/// The size of the surface one selection advertises over the canonical
/// definitions (builtins and discovery; plugin tools vary per workspace and
/// are not counted).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct McpSurfaceReport {
    /// The serving role, when one is configured.
    pub role: Option<McpRole>,
    /// The enabled toolsets.
    pub toolsets: Vec<McpToolset>,
    /// How many tools are advertised.
    pub tools: usize,
    /// Approximate tokens of the advertised name, description and input
    /// schema: their serialized bytes divided by four, rounded up.
    pub approx_tokens: usize,
    /// The advertised canonical names, sorted.
    pub tool_names: Vec<String>,
}

/// Serve `inner` with only the definitions of `selection`'s toolsets.
///
/// Even a selection of every toolset is filtered: a [`McpToolset::RunBound`]
/// definition is advertised only when the selection names it as a tool.
pub fn with_mcp_toolsets(
    inner: Arc<dyn McpHost>,
    selection: McpToolsetSelection,
) -> Arc<dyn McpHost> {
    with_mcp_toolsets_and_audit(inner, selection, || None)
}

/// Serve the selected tools and collect the local dispatch's audit warning
/// on the worker that ran the call. The reader takes and clears the warning.
pub fn with_mcp_toolsets_and_audit(
    inner: Arc<dyn McpHost>,
    selection: McpToolsetSelection,
    take_audit_warning: fn() -> Option<String>,
) -> Arc<dyn McpHost> {
    Arc::new(ToolsetFilteredHost {
        inner,
        selection,
        surface: Mutex::new(None),
        take_audit_warning,
    })
}

/// The refusal a long-lived client gets for a tool this server withholds.
fn toolset_not_enabled(
    tool: &str,
    action: Option<&str>,
    toolset: McpToolset,
    role: Option<McpRole>,
) -> OrbitError {
    build_toolset_not_enabled(tool, action, toolset, role, true)
}

/// The refusal for a call to the adapter-owned presentation tool (`orbit_ui`)
/// when the `ui` toolset is not enabled on this server.
pub(crate) fn presentation_toolset_not_enabled(role: Option<McpRole>) -> OrbitError {
    build_toolset_not_enabled(
        crate::presentation_definition::PRESENTATION_TOOL_ALIAS,
        None,
        McpToolset::Ui,
        role,
        false,
    )
}

fn build_toolset_not_enabled(
    tool: &str,
    action: Option<&str>,
    toolset: McpToolset,
    role: Option<McpRole>,
    cli_reachable: bool,
) -> OrbitError {
    if toolset == McpToolset::RunBound {
        return run_bound_not_served(tool);
    }
    let flag = format!("--toolset {toolset}");
    let roles = toolset.roles();
    let role_names = roles
        .iter()
        .map(|role| role.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let served = match role {
        Some(role) => format!("this server's '{role}' MCP role does not enable it"),
        None => "this server does not enable it".to_string(),
    };
    // The prose names the tool as `tools/call` takes it; the structured
    // `tool` field and the CLI example keep the canonical spelling.
    let advertised = mcp_advertised_tool_name(tool);
    let subject = match action {
        Some(action) => format!("action '{action}' of tool '{advertised}'"),
        None => format!("tool '{advertised}'"),
    };
    let enable_clause = if role_names.is_empty() {
        format!(
            "restart `orbit mcp serve` with `{flag}` or add '{toolset}' to `{MCP_TOOLSETS_CONFIG_KEY}`"
        )
    } else {
        format!(
            "restart `orbit mcp serve` with `{flag}`, add '{toolset}' to `{MCP_TOOLSETS_CONFIG_KEY}`, \
             or serve a role that includes it ({role_names})"
        )
    };
    let cli_suffix = if cli_reachable {
        format!(". `orbit tool run {tool}` reaches it without MCP")
    } else {
        String::new()
    };
    let message = format!(
        "{subject} is in the '{toolset}' MCP toolset, and {served}; {enable_clause}{cli_suffix}"
    );
    OrbitError::RemoteTool {
        code: RemoteToolCode::Other(TOOLSET_NOT_ENABLED_CODE.into()),
        payload: json!({
            "code": TOOLSET_NOT_ENABLED_CODE,
            "message": message,
            "tool": tool,
            "action": action,
            "toolset": toolset,
            "role": role,
            "enable": {
                "flag": flag,
                "config_key": MCP_TOOLSETS_CONFIG_KEY,
                "roles": roles,
            },
        }),
        message,
    }
}

/// The refusal for a run-bound tool on a server whose dispatch stamp does not
/// name it: no flag, config or role enables it, so none is suggested.
fn run_bound_not_served(tool: &str) -> OrbitError {
    let advertised = mcp_advertised_tool_name(tool);
    let message = format!(
        "tool '{advertised}' is served only to the managed runs that may call it, and this server was not started for one"
    );
    OrbitError::RemoteTool {
        code: RemoteToolCode::Other(TOOLSET_NOT_ENABLED_CODE.into()),
        payload: json!({
            "code": TOOLSET_NOT_ENABLED_CODE,
            "message": message,
            "tool": tool,
            "toolset": McpToolset::RunBound,
        }),
        message,
    }
}

/// Measure what `selection` advertises over the canonical definitions.
pub fn mcp_surface_report(selection: &McpToolsetSelection) -> Result<McpSurfaceReport, OrbitError> {
    let definitions = crate::canonical_mcp_tool_definitions()
        .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
    let mut tool_names = Vec::new();
    let mut bytes = 0usize;
    for definition in definitions.iter().filter(|definition| {
        selection.enables_definition(&definition.rules, &definition.schema.name)
    }) {
        let input_schema = definition.input_schema.clone().unwrap_or_else(|| {
            Value::Object(orbit_common::governance::tool_schema::tool_input_schema(
                &definition.schema,
            ))
        });
        let advertised = json!({
            "name": mcp_advertised_tool_name(&definition.schema.name),
            "description": definition.schema.description,
            "inputSchema": input_schema,
        });
        bytes += advertised.to_string().len();
        tool_names.push(definition.schema.name.clone());
    }
    tool_names.sort();
    Ok(McpSurfaceReport {
        role: selection.role(),
        toolsets: selection.toolsets().collect(),
        tools: tool_names.len(),
        approx_tokens: bytes.div_ceil(4),
        tool_names,
    })
}
