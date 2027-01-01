//! MCP machine-local discovery definitions and execution.

use orbit_common::protocol::tool_input::{
    TOOL_INPUT_IDENTITY_KEYS, optional_csv_or_string_list_alias,
    reject_unknown_tool_fields_with_schema,
};
use orbit_common::{NotFoundKind, OrbitError};
use orbit_registry::workspace_registry::WorkspaceListRow;
use orbit_types::tool::{
    McpToolAnnotations, McpToolDefinition, McpToolDefinitionError, McpToolScope, McpToolset,
    ToolParam, ToolSchema, validate_mcp_tool_definitions,
};
use orbit_types::workspace::WorkspaceStatus;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Private wire name used by the federated mux to inspect every local checkout.
///
/// This is deliberately absent from `discovery_tool_definitions`: direct v1
/// clients continue to see and call only `orbit.workspace.list`, whose Active
/// filter is part of that surface. The destination server recognizes this
/// exact private request without adding it to the advertised tool surface.
pub const FEDERATED_DESTINATION_WORKSPACE_LIST_TOOL: &str =
    "orbit_federated_destination_workspace_list";

/// `include` value that attaches each workspace's effective crews to its row.
pub const WORKSPACE_LIST_INCLUDE_CREWS: &str = "crews";

/// Read-only host-global tool showing effective `[acts]` settings and admitted
/// `[[acts.allow]]` entries.
pub const ACT_SHOW_TOOL: &str = "orbit.act.show";

/// What a destination says about itself on every discovery envelope.
///
/// `machine_id` is the v1 key. The other four are additive [ORB-14448]: a
/// destination built before them omits them, and a reader treats each as
/// unknown rather than guessing. They let `orbit host` read a host's identity
/// and skew from the host itself instead of from operator-maintained config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostFacts {
    pub machine_id: String,
    /// The destination's `[machine] name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_name: Option<String>,
    /// The destination's `[machine] task_prefix`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_prefix: Option<String>,
    /// The destination's running binary version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_version: Option<String>,
    /// The commit the destination's binary was built from. Omitted when the
    /// build had no Git checkout, or by a destination built before it;
    /// readers treat both as unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_commit: Option<String>,
    /// Whether that build had uncommitted changes, so its commit does not
    /// prove which fixes it holds. Omitted by a destination built before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_dirty: Option<bool>,
    /// The destination's distributed-drain pull-protocol fingerprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_fingerprint: Option<String>,
    /// The destination's host operating system. Additive like the fields
    /// above: a destination built before it omits it and readers treat the
    /// OS as unknown, never guessed. An owner records it at registration
    /// so creation-time crew draws know which OS a host that serves its
    /// workspace runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_os: Option<orbit_types::task::HostOs>,
}

impl HostFacts {
    /// Read the facts a discovery envelope carries. Only `machine_id` is
    /// required; a non-string optional field reads as unknown.
    pub fn from_envelope(content: &Value) -> Option<Self> {
        let text = |key: &str| content[key].as_str().map(ToOwned::to_owned);
        Some(Self {
            machine_id: text("machine_id")?,
            machine_name: text("machine_name"),
            task_prefix: text("task_prefix"),
            binary_version: text("binary_version"),
            source_commit: text("source_commit"),
            build_dirty: content["build_dirty"].as_bool(),
            protocol_fingerprint: text("protocol_fingerprint"),
            host_os: text("host_os").and_then(|value| orbit_types::task::HostOs::parse(&value)),
        })
    }

    fn envelope<'a>(&self, rows: impl Iterator<Item = &'a WorkspaceListRow>) -> Value {
        let mut envelope = serde_json::to_value(self).unwrap_or_else(|_| json!({}));
        envelope["machine_id"] = json!(self.machine_id);
        envelope["workspaces"] = json!(
            rows.map(WorkspaceListRow::discovery_workspace)
                .collect::<Vec<_>>()
        );
        envelope
    }
}

pub(super) fn discovery_tool_definitions() -> Result<Vec<McpToolDefinition>, McpToolDefinitionError>
{
    let definitions = vec![act_show_definition(), workspace_list_definition()];
    validate_mcp_tool_definitions(&definitions)?;
    Ok(definitions)
}

/// Validate arguments passed to direct `orbit.act.show`. Only identity
/// transport keys (such as `model`) and the `workspace` selector an
/// unbound session advertises on this tool are accepted (the host-global
/// read ignores the selector); unknown fields are refused.
pub fn validate_act_show_input(input: &Value) -> Result<(), OrbitError> {
    let mut allowed: Vec<&str> = TOOL_INPUT_IDENTITY_KEYS.to_vec();
    allowed.push("workspace");
    reject_unknown_tool_fields_with_schema(input, &allowed, &["workspace"])
}

/// Host-global read-only `[acts]` inspection accepts no workspace selector.
fn act_show_definition() -> McpToolDefinition {
    let mut definition = McpToolDefinition::new(
        ToolSchema {
            name: ACT_SHOW_TOOL.to_string(),
            description: "Show this host's effective `[acts]` settings and every admitted \
                          `[[acts.allow]]` entry. Read-only; changes nothing."
                .to_string(),
            parameters: Vec::new(),
            builtin: true,
            additional_properties: None,
        },
        McpToolScope::Global,
    )
    .with_annotations(Some(McpToolAnnotations::READ_ONLY));
    definition.rules.toolset = McpToolset::TasksRead;
    definition
}

/// The `include` parameter shared by the machine-local and federated lists.
pub fn workspace_list_include_param() -> ToolParam {
    ToolParam {
        name: "include".to_string(),
        description: "`[\"crews\"]` adds each workspace's crews.".to_string(),
        param_type: "string_list".to_string(),
        required: false,
        enum_values: Vec::new(),
    }
}

/// Whether a workspace-list call asked for crews. Unknown fields and unknown
/// `include` values are refused rather than ignored, so a typo does not read
/// as an unfiltered listing or "no crews". The unadvertised `model`
/// attribution key is allowed like every other builtin's input and does not
/// affect the answer.
pub fn workspace_list_includes_crews(input: &Value) -> Result<bool, OrbitError> {
    let mut allowed = vec!["include"];
    allowed.extend(TOOL_INPUT_IDENTITY_KEYS.iter().copied());
    reject_unknown_tool_fields_with_schema(input, &allowed, &["include"])?;
    let include = optional_csv_or_string_list_alias(input, &["include"])?.unwrap_or_default();
    let mut crews = false;
    for value in include {
        if value == WORKSPACE_LIST_INCLUDE_CREWS {
            crews = true;
        } else {
            return Err(OrbitError::InvalidInput(format!(
                "unknown `include` value '{value}'; expected `{WORKSPACE_LIST_INCLUDE_CREWS}`"
            )));
        }
    }
    Ok(crews)
}

/// Registry-wide discovery accepts no workspace selector.
fn workspace_list_definition() -> McpToolDefinition {
    McpToolDefinition::new(
        ToolSchema {
            name: "orbit.workspace.list".to_string(),
            description: "List active workspaces with a checkout registered on this machine, \
                          optionally with each one's configured crews."
                .to_string(),
            parameters: vec![workspace_list_include_param()],
            builtin: true,
            additional_properties: None,
        },
        McpToolScope::Global,
    )
    .with_annotations(Some(McpToolAnnotations::READ_ONLY))
}

/// Run a machine-local discovery tool over the rows of this machine's
/// locally bound workspaces.
pub fn execute_discovery_tool(
    name: &str,
    rows: &[WorkspaceListRow],
    host: &HostFacts,
) -> Result<Value, OrbitError> {
    match name {
        "orbit.workspace.list" => Ok(host.envelope(
            rows.iter()
                .filter(|row| row.workspace.status == WorkspaceStatus::Active),
        )),
        _ => Err(OrbitError::not_found(NotFoundKind::Tool, name.to_string())),
    }
}

/// Project every workspace with a checkout registered on this destination.
///
/// Unlike the public v1 discovery tool, this internal federated path retains
/// Invalid rows so the mux can report their checkout health instead of
/// silently dropping them.
pub fn execute_federated_workspace_discovery(rows: &[WorkspaceListRow], host: &HostFacts) -> Value {
    host.envelope(rows.iter())
}
