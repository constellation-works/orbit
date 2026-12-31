use super::{
    CallerCapabilities, CallerEnvelope, Destination, DestinationSnapshot,
    FEDERATED_WORKSPACE_LIST_TOOL, HOST_OWNED_WORKER_PROJECTION_KEYS, MUX_OWNED_ARGUMENTS, Map,
    McpToolAnnotations, McpToolDefinition, McpToolScope, OperationSurface, OrbitError,
    RoutedSession, TOOL_INPUT_TRANSPORT_WRAPPER_KEYS, ToolSchema, ToolSessionContext, Value,
    authorization, mcp_advertised_tool_name, tool_operation_name,
};

/// The federated list definition.
///
/// [`McpToolScope::Global`] is what makes it session-unbound: it takes no
/// workspace selector, and an announced session workspace is neither an input
/// nor a filter. The description is deliberately not v1's — this is a new
/// response shape, not a compatible extension of the machine-local list.
pub(super) fn federated_workspace_list_definition() -> McpToolDefinition {
    McpToolDefinition::new(
        ToolSchema {
            name: FEDERATED_WORKSPACE_LIST_TOOL.to_string(),
            description: "List the accepting machine's workspaces together with every configured \
                          remote destination's workspaces as live descriptors, including remotes \
                          that are unreachable right now. Copy a row's `selector` to address that \
                          workspace; do not parse or construct it. Pass `include: [\"crews\"]` \
                          for each workspace's crews as its own machine configures them."
                .to_string(),
            parameters: vec![crate::remote::workspace_list_include_param()],
            builtin: true,
            additional_properties: None,
        },
        McpToolScope::Global,
    )
    .with_annotations(Some(McpToolAnnotations::READ_ONLY))
}

/// The federated read-only `[acts]` inspection definition.
///
/// [`McpToolScope::Global`] keeps it usable on workspaceless hosts; `host`
/// selects a destination by name or machine ID and omits to this host.
pub(super) fn federated_act_show_definition() -> McpToolDefinition {
    let mut definition = McpToolDefinition::new(
        ToolSchema {
            name: crate::ACT_SHOW_TOOL.to_string(),
            description: "Show the selected host's effective `[acts]` settings and every \
                          admitted `[[acts.allow]]` entry. Read-only; changes nothing."
                .to_string(),
            parameters: vec![orbit_types::tool::ToolParam {
                name: "host".to_string(),
                description: "Host name or machine ID; omit for this host.".to_string(),
                param_type: "string".to_string(),
                required: false,
                enum_values: Vec::new(),
            }],
            builtin: true,
            additional_properties: None,
        },
        McpToolScope::Global,
    )
    .with_annotations(Some(McpToolAnnotations::READ_ONLY));
    definition.rules.toolset = orbit_types::tool::McpToolset::TasksRead;
    definition
}

/// Refuse a tool, or an extension argument, the destination does not serve.
///
/// A tools/list miss is a delivery miss. A tool omitted only because this
/// session cannot authorize it still reaches the destination's call-time
/// chokepoint, preserving its `capability_denied` refusal and audit record.
/// Other tools or arguments the destination does not advertise are
/// `tool_not_on_this_host`.
pub(super) fn ensure_on_public_surface(
    session: &mut dyn RoutedSession,
    destination: &Destination,
    name: &str,
    input: &Value,
    session_context: &ToolSessionContext,
) -> Result<(), OrbitError> {
    let advertised = session
        .advertised_tools()
        .map_err(|error| delivery_unreachable(destination, error))?;
    // A family action's operation is served through its family, whose
    // advertised schema carries the operation's arguments.
    let surface_name =
        orbit_types::tool::tool_family_of_operation(name).map_or(name, |(family, _)| family.name);
    if !tool_on_surface(&advertised, surface_name)
        && !session_cannot_authorize_governed_tool(name, session_context)
    {
        return Err(OrbitError::ToolNotOnThisHost(format!(
            "'{name}' is not advertised on '{}'",
            destination.machine_id
        )));
    }
    // A tool omitted only because this session cannot authorize it has no
    // advertised schema to check; it reaches the destination's own refusal.
    if tool_on_surface(&advertised, surface_name) {
        // Projection markers reach the destination's authentication gate.
        // Only known arguments of the matching read projection are exempt
        // for a host-bound worker; unknown siblings still face the schema.
        let carried = input
            .as_object()
            .into_iter()
            .flat_map(|object| object.keys().map(String::as_str))
            .filter(|argument| {
                !MUX_OWNED_ARGUMENTS.contains(argument)
                    && !TOOL_INPUT_TRANSPORT_WRAPPER_KEYS.contains(argument)
                    && !HOST_OWNED_WORKER_PROJECTION_KEYS.contains(argument)
                    && !worker_projection_argument(name, input, session_context, argument)
            })
            // A spoke broker's path-free payload is undeclared by design; the
            // destination's handler authenticates it.
            .filter(|argument| {
                *argument != "artifacts"
                    || !orbit_tools::is_preloaded_artifact_payload(
                        tool_operation_name(name, input),
                        input,
                    )
            });
        if let Some(argument) = unsupported_arguments(session, surface_name, carried)?
            .first()
            .copied()
        {
            return Err(OrbitError::ToolNotOnThisHost(format!(
                "'{name}' argument '{argument}' is unsupported on '{}'",
                destination.machine_id
            )));
        }
    }
    Ok(())
}

/// Arguments of owner-side task read projections that are not public inputs.
/// Keep this in step with the requests in runtime's stored task access.
fn worker_projection_argument(
    name: &str,
    input: &Value,
    context: &ToolSessionContext,
    argument: &str,
) -> bool {
    if name != "orbit.task.show" || !context.worker_host_call || context.worker_invocation.is_none()
    {
        return false;
    }
    match input.get("_worker_read").and_then(Value::as_str) {
        Some("task_metadata") => argument == "metadata_page",
        Some("comments") => argument == "pilot_artifacts",
        Some("terminal_transitions" | "defect_filings") => argument == "since",
        Some("tags") => argument == "tags",
        Some("call_state") => argument == "key",
        Some("search") => matches!(argument, "query" | "tags"),
        Some("filtered") => matches!(
            argument,
            "status"
                | "priority"
                | "parent_id"
                | "job_run_id"
                | "external_ref"
                | "has_external_ref_system"
        ),
        _ => false,
    }
}

/// The arguments among `arguments` that the destination's advertised schema
/// for `tool` does not declare, in input order.
fn unsupported_arguments<'a>(
    session: &mut dyn RoutedSession,
    tool: &str,
    arguments: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<&'a str>, OrbitError> {
    let mut unsupported = Vec::new();
    for argument in arguments {
        if !session.supports_tool_argument(tool, argument)? {
            unsupported.push(argument);
        }
    }
    Ok(unsupported)
}

/// Whether the public-list filter would omit this governed tool for the caller.
///
/// The federated list is intentionally capability-filtered, while the remote
/// MCP dispatcher still handles direct calls so its existing authorization
/// chokepoint can return and audit the normal refusal.
fn session_cannot_authorize_governed_tool(
    name: &str,
    session_context: &ToolSessionContext,
) -> bool {
    let advertised_name = mcp_advertised_tool_name(name);
    let caller = CallerCapabilities::resolve(&CallerEnvelope::mcp_session(session_context));
    authorization::GOVERNED_OPERATIONS
        .iter()
        .find(|operation| {
            operation.surface == OperationSurface::Tool
                && mcp_advertised_tool_name(operation.id) == advertised_name
        })
        .is_some_and(|operation| authorization::authorize(operation, &caller).is_err())
}

/// The operator's config pin is the identity of record; a live answer only
/// confirms it.
pub(in crate::federated) fn confirm_pinned_identity(
    destination: &Destination,
    snapshot: &DestinationSnapshot,
) -> Result<(), OrbitError> {
    if snapshot.machine_id == destination.machine_id {
        return Ok(());
    }
    Err(OrbitError::UnreachableDestination(format!(
        "'{}' is configured as machine '{}' but answered as '{}'",
        destination.machine_name_display(),
        destination.machine_id,
        snapshot.machine_id
    )))
}

/// `name (ws_*)` for each workspace a destination lists, so a `stale_route`
/// tells the caller what it can address instead.
pub(super) fn listed_workspaces(snapshot: &DestinationSnapshot) -> String {
    if snapshot.workspaces.is_empty() {
        return "no workspaces".to_string();
    }
    snapshot
        .workspaces
        .iter()
        .map(|workspace| format!("{} ({})", workspace.name, workspace.id))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The selector the call itself passed, else the session's announced one.
///
/// An omitted or null `workspace` falls back to the session's. A non-string
/// value is malformed input and is refused rather than silently replaced by
/// the session default.
pub(in crate::federated) fn workspace_selector<'a>(
    input: &'a Value,
    context: &'a ToolSessionContext,
) -> Result<Option<&'a str>, OrbitError> {
    let selector = match input.get("workspace") {
        None | Some(Value::Null) => context.workspace.as_deref(),
        Some(Value::String(selector)) => Some(selector.as_str()),
        Some(other) => {
            return Err(OrbitError::InvalidInput(format!(
                "`workspace` must be a string selector, got {}",
                json_type_name(other)
            )));
        }
    };
    Ok(selector
        .map(str::trim)
        .filter(|selector| !selector.is_empty()))
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// Replace a caller-local `host` alias with the resolved destination's pinned
/// `machine_id`, keeping `host` present so `acts.host_workspace` selection
/// still triggers on the destination.
pub(super) fn rewrite_decision_raise_host(input: &mut Value, machine_id: &str) {
    if let Some(object) = input.as_object_mut() {
        object.insert("host".to_string(), Value::String(machine_id.to_string()));
    }
}

/// v1 destinations address a local `ws_*`, not the host-qualified token.
pub(super) fn destination_arguments(input: Value, workspace_id: &str) -> Value {
    let mut object = match input {
        Value::Object(object) => object,
        _ => Map::new(),
    };
    object.insert(
        "workspace".to_string(),
        Value::String(workspace_id.to_string()),
    );
    Value::Object(object)
}

pub(in crate::federated) fn tool_on_surface(advertised: &[String], name: &str) -> bool {
    let wire = mcp_advertised_tool_name(name);
    advertised
        .iter()
        .any(|tool| tool == name || *tool == wire || mcp_advertised_tool_name(tool) == wire)
}

/// Connect, snapshot, and tools/list failures are delivery misses: capability
/// and stale are undecidable without the host.
///
/// It covers only the classification phases. The routed `tools/call` is not
/// re-labelled here, because once that request is written the call may have
/// run: [`OrbitError::OutcomeUnknown`] is its honest class. A lock-wait
/// failure ([`OrbitError::is_lock_busy`]) is not a delivery miss either and
/// passes through unchanged: a destination whose store stayed locked
/// (`lock_busy`), or this process's own advisory file lock or SQLite store
/// timing out while it opened the route (`FileLockTimeout`,
/// `SqliteContention`). Nothing was decided, and that class is what lets a
/// caller retry briefly rather than treat the host as gone.
pub(super) fn delivery_unreachable(destination: &Destination, error: OrbitError) -> OrbitError {
    match error {
        OrbitError::UnreachableDestination(_) => error,
        error if error.is_lock_busy() => error,
        other => OrbitError::UnreachableDestination(format!("{}: {other}", destination.machine_id)),
    }
}
