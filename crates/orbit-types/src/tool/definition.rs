use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::{Display, Formatter};
use std::str::FromStr;

/// Attribution captured when a native command or MCP session starts.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentSessionMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formation_room: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl AgentSessionMetadata {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolSessionContext {
    /// Attribution only. This metadata does not alter the session's grants.
    #[serde(default, skip_serializing_if = "AgentSessionMetadata::is_empty")]
    pub agent_session: AgentSessionMetadata,
    /// Runtime-owned attempt binding. Ordinary JSON session metadata cannot
    /// create authority; transport adapters propagate it explicitly.
    #[serde(skip)]
    pub worker_invocation: Option<super::WorkerInvocation>,
    /// Internal worker projections are host calls, independent of the worker
    /// binding. Set only by the runtime or the host's SSH server launch path;
    /// JSON arguments and initialize metadata cannot grant this provenance.
    #[serde(skip)]
    pub worker_host_call: bool,
    /// The key the caller gave a call its run's broker carries, forwarded
    /// with a claimed worker's call to its owner, which claims it in its own
    /// store. Set only by the runtime from a broker request, and by an
    /// owner's server from a worker-bound call's metadata.
    #[serde(skip)]
    pub call_key: Option<String>,
    /// Legacy caller-supplied workspace address. This value is deliberately
    /// untrusted until an adapter/runtime resolves it to [`Self::workspace_id`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Stable logical workspace identity after trusted local resolution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    /// Stable machine label claimed by the caller for audit correlation and
    /// remote drain receipt/claim ownership checks. It is self-declared
    /// metadata, not an authenticated principal; see [`Self::remote_caller_machine_id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_machine_id: Option<String>,
    /// Permanent read alias [ORB-12725, ORB-18313]: `caller_host_id` stays
    /// readable for session envelopes written before v0.24.
    #[serde(
        default,
        alias = "caller_host_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub caller_machine_name: Option<String>,
    /// Stable identity of the accepting machine, derived by the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_machine_id: Option<String>,
    /// Permanent read alias [ORB-12725, ORB-18313]: `process_host_id`; see
    /// [`Self::caller_machine_name`].
    #[serde(
        default,
        alias = "process_host_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub process_machine_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<McpTransport>,
    /// Per-invocation correlation ID created by the accepting process. This is
    /// independent of the legacy MCP session/call identifiers below so local
    /// and remote entry points share one trace field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    /// Best-effort caller network address observed by the accepting process.
    /// It is audit metadata only and is never an authenticated identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_ip: Option<String>,
    /// Complete effective session grants. This is a set, never a scalar
    /// ceiling; callers authorize by membership.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub effective_capabilities: BTreeSet<McpCapability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_call_id: Option<String>,
    /// Identity the client claimed for itself at session initialize, already
    /// reduced by `orbit_types::telemetry::normalize_self_reported_actor`
    /// [ORB-10890].
    ///
    /// Session-scoped rather than per-call: `initialize` is the one point in
    /// the MCP protocol where the client describes itself, and a per-call
    /// claim would let the same session present a different identity on every
    /// tool call. It reaches the audit row and nothing else — it is not an
    /// authenticated principal and never contributes to `role`, agent/model
    /// resolution, or any authorization decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_reported_actor: Option<String>,
    /// Orchestrator crew this session attributes newly created tasks to,
    /// configured by `orbit mcp serve --orchestrator` [ORB-11313].
    ///
    /// Session-scoped like [`Self::workspace`] and, like it, purely a
    /// default: an explicit per-call `orchestrator` wins, and the value is
    /// resolved against the target workspace's crews on every call rather
    /// than trusted as written. It is attribution only — it grants no
    /// capability, never contributes to [`Self::effective_capabilities`] or
    /// any authorization decision, and never selects the execution crew or
    /// the model a task runs under.
    ///
    /// It is a configured default, not authenticated evidence of the model
    /// answering a given call: a persistent MCP connection outlives a model
    /// switch on the client side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator: Option<String>,
    /// `clientInfo.name` the MCP client sent at initialize, verbatim.
    ///
    /// Self-reported like [`Self::self_reported_actor`], so it grants no
    /// capability and never enters authorization. It only lets a destination
    /// keep a reserved input, such as attention's `candidate_read`, to the
    /// Orbit client that is documented to send it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_client_name: Option<String>,
    /// Surface that originated this call when forwarded across a hop (`cli`,
    /// `mcp`, `web`). Attribution only; never enters authorization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_surface: Option<crate::task::TaskWriteSurface>,
    /// Caller identifier forwarded across a federated hop when one exists.
    /// Attribution only; never enters authorization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_caller: Option<String>,
}

impl ToolSessionContext {
    /// Construct the trusted defaults for the local standalone MCP adapter.
    pub fn trusted_local(
        workspace_id: Option<String>,
        machine_id: Option<String>,
        machine_name: Option<String>,
    ) -> Self {
        Self {
            agent_session: AgentSessionMetadata::default(),
            worker_invocation: None,
            worker_host_call: false,
            call_key: None,
            workspace: None,
            workspace_id,
            caller_machine_id: machine_id.clone(),
            caller_machine_name: machine_name.clone(),
            process_machine_id: machine_id,
            process_machine_name: machine_name,
            transport: Some(McpTransport::Local),
            trace_id: None,
            caller_ip: None,
            effective_capabilities: BTreeSet::from([McpCapability::Agent]),
            origin_session_id: None,
            mcp_call_id: None,
            // Trusted defaults describe the accepting machine; a claim only
            // ever arrives from the client, at initialize.
            self_reported_actor: None,
            // The standalone adapter is launched per call, not configured as
            // a session, so it carries no attribution default.
            orchestrator: None,
            mcp_client_name: None,
            write_surface: None,
            write_caller: None,
        }
    }

    /// Best-effort caller label for a tool session when one exists: an explicit
    /// forwarded caller, else the MCP client name and/or session id, else the
    /// remote SSH caller machine id.
    pub fn resolved_session_caller(&self) -> Option<String> {
        if let Some(caller) = self
            .write_caller
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return Some(caller.to_string());
        }
        let client = self
            .mcp_client_name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty() && *value != "orbit-federated-mux");
        let session = self
            .origin_session_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        match (client, session) {
            (Some(client), Some(session)) => Some(format!("{client}:{session}")),
            (None, Some(session)) => Some(session.to_string()),
            (Some(client), None) => Some(client.to_string()),
            (None, None) => self.remote_caller_machine_id().map(ToOwned::to_owned),
        }
    }

    /// The caller label a session marked as SSH MCP forwarded.
    ///
    /// Absent on a local session, whose [`Self::caller_machine_id`] is the
    /// accepting machine's own identity and therefore says nothing about a
    /// caller elsewhere. The caller chooses this label: it names the machine
    /// in the audit trail, selects the remote drain's receipt namespace, and
    /// fences claim bind/settle against the journal's execution machine. An
    /// SSH worker binding must name the same execution machine.
    ///
    /// It grants no capability and authenticates no machine. Orbit trusts
    /// local account access and SSH login as owner access; a caller able to
    /// start the server can choose another label. This fence prevents mixed
    /// attempts within that trust boundary, not impersonation by that caller.
    pub fn remote_caller_machine_id(&self) -> Option<&str> {
        if self.transport != Some(McpTransport::SshMcp) {
            return None;
        }
        self.caller_machine_id.as_deref()
    }
}

/// Transport that delivered an MCP call to the executing process.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum McpTransport {
    Local,
    SshMcp,
}

impl Display for McpTransport {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Local => "local",
            Self::SshMcp => "ssh-mcp",
        })
    }
}

impl FromStr for McpTransport {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "local" => Ok(Self::Local),
            "ssh-mcp" => Ok(Self::SshMcp),
            other => Err(format!("unknown MCP transport: {other}")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolParam {
    pub name: String,
    pub description: String,
    pub param_type: String,
    pub required: bool,
    #[serde(rename = "enum", default, skip_serializing_if = "Vec::is_empty")]
    pub enum_values: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolSchema {
    /// Advertised extra-key policy; absent metadata retains the permissive default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_properties: Option<bool>,
    pub name: String,
    pub description: String,
    pub parameters: Vec<ToolParam>,
    pub builtin: bool,
}

/// Whether an MCP tool requires a logical workspace in its trusted session.
///
/// Existing tools are workspace-scoped by default. Registry-wide discovery is
/// the narrow exception: a global tool operates without selecting or inferring
/// a workspace.
#[derive(
    Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
#[serde(rename_all = "kebab-case")]
pub enum McpToolScope {
    #[default]
    WorkspaceRequired,
    Global,
}

/// A capability granted to an invocation context.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "lowercase")]
pub enum McpCapability {
    Agent,
    Operator,
    /// In-process grant stamped by a managed run so it can perform the
    /// destructive operation it exists to perform.
    Runner,
}

impl Display for McpCapability {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Agent => "agent",
            Self::Operator => "operator",
            Self::Runner => "runner",
        })
    }
}

impl FromStr for McpCapability {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "agent" => Ok(Self::Agent),
            "operator" => Ok(Self::Operator),
            "runner" => Ok(Self::Runner),
            other => Err(format!("unknown MCP capability: {other}")),
        }
    }
}

/// A schema paired with host-declared MCP exposure and transport behavior.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpToolDefinition {
    pub schema: ToolSchema,
    pub scope: McpToolScope,
    /// Internal behavior consumed by the adapter, not MCP client annotations.
    #[serde(default)]
    pub rules: super::McpToolRules,
    /// The tool's own JSON Schema for its input, when it declares one — a
    /// plugin tool's manifest `input_schema`. MCP advertises it as written
    /// instead of the schema derived from the flat `schema.parameters`, which
    /// cannot express conditionals, bounds, `default` or nested shapes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    /// Behavior hints MCP advertises as the tool's `annotations`, so a client
    /// can decide what to auto-approve. `None` advertises none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<McpToolAnnotations>,
}

impl McpToolDefinition {
    pub fn new(schema: ToolSchema, scope: McpToolScope) -> Self {
        Self {
            schema,
            scope,
            rules: super::McpToolRules::default(),
            input_schema: None,
            annotations: None,
        }
    }

    pub fn with_annotations(mut self, annotations: Option<McpToolAnnotations>) -> Self {
        self.annotations = annotations;
        self
    }

    /// Attach the owning tool's internal transport rules.
    pub fn with_rules(mut self, rules: super::McpToolRules) -> Self {
        self.rules = rules;
        self
    }

    pub fn with_input_schema(mut self, input_schema: Option<Value>) -> Self {
        self.input_schema = input_schema;
        self
    }
}

/// The MCP tool behavior hints (`readOnlyHint`, `destructiveHint`,
/// `idempotentHint`, `openWorldHint`).
///
/// A field left `None` is not advertised, so the client applies the MCP
/// default for it (which assumes the worst: destructive and open-world).
/// These are hints for client UX, never an authorization decision.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpToolAnnotations {
    /// The tool changes nothing in its environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    /// The tool may delete or overwrite existing data rather than only add to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive: Option<bool>,
    /// Repeating a call with the same arguments has no further effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotent: Option<bool>,
    /// The tool reaches beyond Orbit's own state (processes, networks, agents).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_world: Option<bool>,
}

impl McpToolAnnotations {
    /// A tool that only observes Orbit's own state.
    pub const READ_ONLY: Self = Self {
        read_only: Some(true),
        destructive: None,
        idempotent: None,
        open_world: Some(false),
    };

    /// A mutating tool that only adds or updates Orbit's own state.
    pub const fn additive(idempotent: bool) -> Self {
        Self {
            read_only: Some(false),
            destructive: Some(false),
            idempotent: Some(idempotent),
            open_world: Some(false),
        }
    }

    /// A mutating tool that can delete or overwrite Orbit's own state.
    pub const fn destructive(idempotent: bool) -> Self {
        Self {
            read_only: Some(false),
            destructive: Some(true),
            idempotent: Some(idempotent),
            open_world: Some(false),
        }
    }

    /// A tool that starts work outside Orbit's own state.
    pub const OPEN_WORLD: Self = Self {
        read_only: Some(false),
        destructive: Some(true),
        idempotent: Some(false),
        open_world: Some(true),
    };
}

/// Why a canonical MCP definition set is invalid.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum McpToolDefinitionError {
    #[error("canonical MCP tool name must not be empty")]
    EmptyCanonicalName,
    #[error("duplicate canonical MCP tool name: {0}")]
    DuplicateCanonicalName(String),
    #[error("duplicate advertised MCP tool name: {0}")]
    DuplicateAdvertisedName(String),
    #[error("MCP tool {0} belongs to no toolset; classify it in the builtin toolset table")]
    UnclassifiedToolset(String),
    #[error(
        "MCP tool {0} addresses one id with an optional workspace but declares no id route; \
         declare its McpIdRoute at its definition site"
    )]
    UnclassifiedIdRoute(String),
    #[error(
        "MCP tool {0} declares an id route but does not address one id with an optional workspace"
    )]
    MisdeclaredIdRoute(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredTool {
    pub name: String,
    pub path: String,
    pub description: String,
    pub enabled: bool,
    pub builtin: bool,
    #[serde(default)]
    pub parameters: Vec<ToolParam>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExecutionResult {
    pub success: bool,
    /// Whether the process supervisor terminated the child after its deadline.
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub output: Option<Value>,
}

/// Keep record metadata bounded and safe for line-oriented output.
pub fn record_session_field(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty() && value.len() <= 160 && !value.chars().any(char::is_control))
        .then(|| value.to_owned())
}

/// Convert a canonical Orbit tool name to its MCP-advertised form.
pub fn mcp_advertised_tool_name(canonical_name: &str) -> String {
    canonical_name.replace('.', "_")
}

/// Whether a task requirement is an exact canonical tool name rather than a
/// wildcard, prefix, or transport spelling.
pub fn is_exact_canonical_tool_name(name: &str) -> bool {
    if name.is_empty() || name.trim() != name || name.contains('*') || name.contains(',') {
        return false;
    }
    let mut segments = name.split('.');
    let valid_segment = |segment: &str| {
        !segment.is_empty()
            && segment.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
            })
    };
    segments.next().is_some_and(valid_segment)
        && segments.next().is_some_and(valid_segment)
        && segments.all(valid_segment)
}

/// Validate schema-adjacent MCP definitions, including both canonical and advertised names.
pub fn validate_mcp_tool_definitions(
    definitions: &[McpToolDefinition],
) -> Result<(), McpToolDefinitionError> {
    let mut canonical_names = BTreeSet::new();
    let mut advertised_names = BTreeSet::new();
    for definition in definitions {
        let canonical_name = definition.schema.name.as_str();
        if canonical_name.trim().is_empty() {
            return Err(McpToolDefinitionError::EmptyCanonicalName);
        }
        if !canonical_names.insert(canonical_name) {
            return Err(McpToolDefinitionError::DuplicateCanonicalName(
                canonical_name.to_string(),
            ));
        }
        let advertised_name = mcp_advertised_tool_name(canonical_name);
        if !advertised_names.insert(advertised_name.clone()) {
            return Err(McpToolDefinitionError::DuplicateAdvertisedName(
                advertised_name,
            ));
        }
    }
    Ok(())
}
