use clap::Args;
use orbit_cmd::registry_runtime::RegisteredRuntimeFactory;
use orbit_cmd::task_owner::WorkspaceIdentity;
use orbit_common::Env;
use orbit_common::OrbitError;
use orbit_common::governance::task::select_fields;
use orbit_common::observability::audit_id::audit_execution_id;
use orbit_common::protocol::tool_input::optional_csv_or_string_list_alias;
use orbit_core::Core;
use orbit_core::app::resident::route_resident_delivery_recovery_to_broker;
use orbit_core::app::task::{TaskListResultPolicy, TaskListResultProfile, artifact_put_result};
use orbit_core::app::tool::{self, CliWorkspaceBinding, Command, ToolEntryPoint};
use orbit_types::task::is_task_show_projection_field;
use orbit_types::tool::{McpTransport, ToolSessionContext, tool_family, tool_operation_name};
use serde_json::{Map, Value};
use std::sync::OnceLock;

use crate::command::{CommandOut, Payload};

const TASK_WRITE_TOOLS: &[&str] = &["orbit.task.add", "orbit.task.update", "orbit.task.reject"];

const WRITE_SIDECAR_FIELDS: &[&str] = &["comments", "history"];

/// Runtime route for one `orbit tool run` invocation, chosen before bootstrap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ToolRunBootstrap {
    /// Explicit `workspace` in otherwise valid JSON. A fail-closed filter.
    SelectedWorkspace(String),
    /// Id-resolved tool with a non-empty `id` and no workspace selector.
    TaskOwner(String),
    /// Valid input that does not select a workspace or a task owner.
    CwdWorkspace,
}

/// The output policy carried from a prepared tool call to any CLI transport's renderer.
pub(crate) struct ToolRunShape {
    operation_name: String,
    full: bool,
    fields: Vec<String>,
    bare_field: bool,
    list_policy: TaskListResultPolicy,
}

impl ToolRunShape {
    /// Apply the call's resolved operation and output flags to its answer.
    pub(crate) fn render_tool_run_output(self, output: Value) -> CommandOut {
        let output = shape_tool_output(
            &self.operation_name,
            output,
            &self.list_policy,
            self.full,
            &self.fields,
            self.bare_field,
        )?;
        Ok(Payload::document(output).into())
    }
}

#[derive(Args)]
pub struct ToolRunArgs {
    /// Tool name
    pub name: String,
    /// JSON input for the tool (use --input-file to avoid shell escaping issues with rich content)
    #[arg(long)]
    pub input: Option<String>,
    /// Path to a JSON file to use as input (bypasses shell escaping; preferred for markdown or multi-line content)
    #[arg(long, conflicts_with = "input")]
    pub input_file: Option<String>,
    /// Deprecated explicit agent family for provenance attribution (prefer --model)
    #[arg(long)]
    pub agent: Option<String>,
    /// Exact agent model for provenance attribution (overrides ORBIT_AGENT_MODEL)
    #[arg(long)]
    pub model: Option<String>,
    /// Check tool admission and required parameters without executing
    #[arg(long)]
    pub dry_run: bool,
    /// Comma-separated top-level fields to keep from object output
    ///
    /// For `orbit.task.list`, fields project each task row inside the
    /// `{tasks, total, truncated}` envelope, and the envelope's own keys stay.
    /// Other object output, such as the `orbit.search` response, keeps the
    /// named top-level keys of the object itself, so `--fields results` keeps
    /// the search records. Task writes (add/update/reject) return the record
    /// without append-heavy `comments` and `history`; naming those fields here
    /// requests them from the tool. A present `audit_warning` is retained
    /// because it reports a committed write whose audit row could not be saved.
    #[arg(long, value_delimiter = ',', conflicts_with = "full")]
    pub fields: Vec<String>,
    /// Return the tool's full unfiltered JSON output
    ///
    /// This still expands compact list and artifact.put output. Task writes still omit
    /// `comments` and `history`; request them with `--input '{"fields":["comments","history"]}'`.
    #[arg(long)]
    pub full: bool,
    /// Host that the workspace selector names, by host name or `machine_id`
    ///
    /// The selector is the input's `workspace` field, or the global `--workspace`
    /// when the input has none. Use a registered host name or `machine_id` (see
    /// `orbit host list`). Orbit reads that host's live workspace list and
    /// delivers the call to the selector it lists.
    #[arg(long, value_name = "HOST")]
    pub host: Option<String>,
    #[arg(skip)]
    pub(crate) parsed_input: OnceLock<Result<Value, String>>,
}

impl ToolRunArgs {
    /// Request write sidecars before workspace binding or dry-run admission.
    pub(crate) fn prepare_tool_run_input(&self) -> Result<Value, OrbitError> {
        let mut input = self.parsed_input()?;
        request_write_sidecars_from_cli_fields(&self.name, &mut input, &self.fields)?;
        Ok(input)
    }

    /// Capture output policy from prepared input, then hint only the execution copy.
    pub(crate) fn prepare_tool_run_shape(
        &self,
        execution_input: &mut Value,
    ) -> Result<ToolRunShape, OrbitError> {
        let shape = ToolRunShape {
            operation_name: tool_operation_name(&self.name, execution_input).to_owned(),
            full: self.full,
            fields: self.fields.clone(),
            bare_field: answers_with_bare_field(&self.name, execution_input)?,
            list_policy: TaskListResultPolicy::for_call(
                &self.name,
                execution_input,
                task_list_result_profile(self.full, &self.fields),
            ),
        };
        shape.list_policy.apply_compact_hint(execution_input);
        Ok(shape)
    }

    /// Choose the runtime from tool input.
    ///
    /// A JSON parse failure or an unreadable `--input-file` is returned to the
    /// caller. Collapsing that error into "no selector" makes `main` open the
    /// cwd workspace — applying pending layout and schema migrations — or exit
    /// with the bootstrap error before `execute` can report the input error.
    pub(crate) fn bootstrap_route(&self, env: &Env) -> Result<ToolRunBootstrap, OrbitError> {
        let value = self.parsed_input()?;
        if route_resident_delivery_recovery_to_broker(env, tool_operation_name(&self.name, &value))
        {
            return Ok(ToolRunBootstrap::CwdWorkspace);
        }
        if let Some(selector) = trimmed_string_field(&value, "workspace") {
            return Ok(ToolRunBootstrap::SelectedWorkspace(selector));
        }
        if crate::command::mcp::ID_RESOLVED_WORKSPACE_TOOLS
            .contains(&tool_operation_name(&self.name, &value))
        {
            if value.get("id").is_some()
                && value
                    .get(orbit_common::governance::task::TASK_ID_WIRE_ALIAS)
                    .is_some()
            {
                return Err(orbit_common::governance::task::task_id_alias_conflict_error());
            }
            if let Some(task_id) = orbit_common::governance::task::task_id_alias_str(&value) {
                return Ok(ToolRunBootstrap::TaskOwner(task_id.to_owned()));
            }
        }
        Ok(ToolRunBootstrap::CwdWorkspace)
    }

    /// Read and parse tool input once for all pre-dispatch and execution paths
    /// in this invocation. An unreadable `--input-file` must not be silently
    /// retried by task-owner bootstrap or audit metadata.
    pub(crate) fn parsed_input(&self) -> Result<Value, OrbitError> {
        self.parsed_input
            .get_or_init(|| self.load_input())
            .clone()
            .map_err(OrbitError::InvalidInput)
    }

    /// Replace the parsed input, as `--host` does when it resolves the
    /// input's `workspace` to the selector that host lists.
    pub(crate) fn replace_input(&mut self, input: Value) {
        self.parsed_input = OnceLock::from(Ok(input));
    }

    fn load_input(&self) -> Result<Value, String> {
        if let Some(path) = &self.input_file {
            let raw = std::fs::read_to_string(path)
                .map_err(|error| format!("cannot read input file '{path}': {error}"))?;
            serde_json::from_str(&raw).map_err(|error| format!("invalid JSON in '{path}': {error}"))
        } else {
            match &self.input {
                Some(raw) => serde_json::from_str(raw)
                    .map_err(|error| format!("invalid JSON input: {error}")),
                None => Ok(Value::Object(Default::default())),
            }
        }
    }

    /// Globally unique task ID from an id-resolved tool's `orbit tool run`
    /// input.
    ///
    /// The CLI bootstraps `command::mcp::ID_RESOLVED_WORKSPACE_TOOLS` through
    /// the host task registry rather than cwd, matching `orbit task show`
    /// [ORB-10961] and `orbit task artifact get` [ORB-12263]. Sharing that
    /// list with the MCP server's own routing keeps the two surfaces from
    /// drifting apart. Other tools keep the ordinary workspace runtime.
    ///
    /// `orbit tool run` must not use this for bootstrap. A parse failure
    /// becomes `None`, which is indistinguishable from a missing id.
    /// [`Self::bootstrap_route`] preserves that error. Plugin command groups
    /// call this only, and their tool names are not on the id-resolved list,
    /// so they return before parsing.
    pub(crate) fn id_resolved_task_id(&self) -> Option<String> {
        // A family names its operation in the input, so parse first.
        if !crate::command::mcp::ID_RESOLVED_WORKSPACE_TOOLS.contains(&self.name.as_str())
            && tool_family(&self.name).is_none()
        {
            return None;
        }
        let value = self.parsed_input().ok()?;
        if !crate::command::mcp::ID_RESOLVED_WORKSPACE_TOOLS
            .contains(&tool_operation_name(&self.name, &value))
        {
            return None;
        }
        orbit_common::governance::task::task_id_alias_str(&value).map(ToOwned::to_owned)
    }
}

impl ToolRunArgs {
    pub(crate) fn execute_with_env(self, core: &Core, env: &Env) -> CommandOut {
        // A tool invocation owns only the ledger key produced by this call.
        orbit_core::app::resident::take_failed_resident_action_key();
        let mut input = self.prepare_tool_run_input()?;

        let initial_binding =
            tool::exec(core, Command::CliWorkspaceBinding)?.into_cli_workspace_binding()?;
        // Resolve `workspace` once above local CLI tools, then bind or fail
        // closed. MCP uses its own server-side selector resolution.
        // `orbit.task.show` is bootstrapped via RuntimeNeed::TaskOwner so an
        // id-only call is not cwd-bound [ORB-10961]. An explicit `workspace`
        // in the tool input is still a fail-closed filter through this bind.
        // A remote claimed worker confirms `workspace` against the immutable
        // worker binding in Core's claimed-owner bridge. Resolving that owner
        // selector as a local checkout here would either fail before the
        // bridge or replace the worker runtime with owner state.
        let claimed_owner_call =
            orbit_types::tool::is_claimed_owner_tool(tool_operation_name(&self.name, &input))
                && initial_binding.is_remote_claimed_owner;
        // The resident broker must verify coverage before the caller opens
        // another workspace. Keep the named selector in the call's input.
        let bound = if claimed_owner_call
            || self.name == "orbit.attention"
            || route_resident_delivery_recovery_to_broker(
                env,
                tool_operation_name(&self.name, &input),
            ) {
            None
        } else {
            RegisteredRuntimeFactory::bind_cli_tool_workspace_for_core(
                &initial_binding.global_root,
                &initial_binding.repo_root,
                initial_binding.composition_snapshot.as_deref(),
                &mut input,
                &self.name,
            )?
        };
        let (core, binding) = match bound.as_ref() {
            Some(bound_core) => (
                bound_core,
                tool::exec(bound_core, Command::CliWorkspaceBinding)?
                    .into_cli_workspace_binding()?,
            ),
            None => (core, initial_binding),
        };

        let owner = binding
            .registered_workspace
            .as_ref()
            .map(|(id, name)| WorkspaceIdentity {
                id: id.clone(),
                name: name.clone(),
            });
        let session_context = local_tool_session_context(&binding, owner.as_ref());

        if self.dry_run {
            let result = tool::exec(
                core,
                Command::DryRun {
                    name: self.name,
                    input,
                    agent: self.agent,
                    model: self.model,
                    session: session_context,
                },
            )?
            .into_dry_run()?;
            let policy = if result.policy_allowed {
                "allowed"
            } else {
                "denied"
            };
            let missing = if result.missing_params.is_empty() {
                "(none)".to_string()
            } else {
                result.missing_params.join(", ")
            };
            let doc = serde_json::json!({
                "tool_name": result.tool_name,
                "policy_allowed": result.policy_allowed,
                "policy_denial_reason": result.policy_denial_reason,
                "missing_params": result.missing_params,
            });
            let mut text = format!(
                "Tool:           {}\nPolicy:         {policy}\nMissing params: {missing}",
                result.tool_name
            );
            if let Some(reason) = result.policy_denial_reason {
                text.push_str(&format!("\nDenial reason:  {reason}"));
            }
            return Ok(Payload::detail(doc, text).into());
        }

        let mut execution_input = input.clone();
        let shape = self.prepare_tool_run_shape(&mut execution_input)?;
        let output = tool::exec(
            core,
            Command::Run {
                name: self.name.clone(),
                input: execution_input,
                agent: self.agent,
                model: self.model,
                entry_point: ToolEntryPoint::Cli,
                session: session_context,
            },
        )?
        .into_value()?;
        orbit_core::app::resident::take_failed_resident_action_key();
        let output = crate::command::task::support::attach_bound_workspace_identity(
            &self.name,
            &input,
            owner.as_ref(),
            output,
        )?;
        shape.render_tool_run_output(output)
    }
}

fn trimmed_string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToOwned::to_owned)
}

fn local_tool_session_context(
    binding: &CliWorkspaceBinding,
    owner: Option<&WorkspaceIdentity>,
) -> ToolSessionContext {
    ToolSessionContext {
        workspace: Some(binding.repo_root.to_string_lossy().into_owned()),
        workspace_id: owner
            .map(|owner| owner.id.clone())
            .or_else(|| binding.workspace_id.as_ref().ok().cloned()),
        caller_machine_id: Some(binding.machine_id.clone()),
        caller_machine_name: binding.machine_name.clone(),
        process_machine_id: Some(binding.machine_id.clone()),
        process_machine_name: binding.machine_name.clone(),
        transport: Some(McpTransport::Local),
        trace_id: Some(audit_execution_id("trace")),
        ..ToolSessionContext::default()
    }
}

fn is_task_write_tool(tool_name: &str) -> bool {
    TASK_WRITE_TOOLS.contains(&tool_name)
}

/// Task writes omit `comments`/`history` unless the tool-side `fields`/`field`
/// projection asks for them. CLI `--fields` is otherwise a post-filter, so a
/// write asked for those sidecars must also request them from the tool.
fn request_write_sidecars_from_cli_fields(
    tool_name: &str,
    input: &mut Value,
    cli_fields: &[String],
) -> Result<(), OrbitError> {
    if !is_task_write_tool(tool_name) || !requests_write_sidecar(cli_fields) {
        return Ok(());
    }
    let mut merged =
        optional_csv_or_string_list_alias(input, &["fields", "field"])?.unwrap_or_default();
    for field in cli_fields {
        if is_task_show_projection_field(field) && !merged.iter().any(|existing| existing == field)
        {
            merged.push(field.clone());
        }
    }
    let object = input.as_object_mut().ok_or_else(|| {
        OrbitError::InvalidInput("tool input must be a JSON object to request fields".to_string())
    })?;
    object.insert(
        "fields".to_string(),
        Value::Array(merged.into_iter().map(Value::String).collect()),
    );
    object.remove("field");
    Ok(())
}

fn requests_write_sidecar(fields: &[String]) -> bool {
    fields
        .iter()
        .any(|field| WRITE_SIDECAR_FIELDS.contains(&field.as_str()))
}

/// Whether the tool answered its request's single-field projection with the bare
/// field value rather than a keyed object. `orbit.task.show` does only for the
/// `field` alias, for every field except `terminal`, which keeps its
/// `{"terminal": …}` key. A `fields` array — which takes precedence over
/// `field` — always answers keyed by field name, even for one field.
fn answers_with_bare_field(tool_name: &str, input: &Value) -> Result<bool, OrbitError> {
    if tool_name != "orbit.task.show" {
        return Ok(false);
    }
    if input.get("fields").is_some() {
        return Ok(false);
    }
    Ok(matches!(
        optional_csv_or_string_list_alias(input, &["field"])?.as_deref(),
        Some([field]) if field != "terminal"
    ))
}

/// The `orbit.task.list` result profile `orbit tool run`'s output flags ask for.
fn task_list_result_profile(full: bool, fields: &[String]) -> TaskListResultProfile<'_> {
    if full {
        TaskListResultProfile::Full
    } else {
        TaskListResultProfile::Fields(fields)
    }
}

/// `bare_field` is [`answers_with_bare_field`] for this request: the tool's own
/// projection already selected one field, so an object output is that field's
/// value, not a record to filter. `list_policy` is Core's result policy for
/// this call: when it owns the result (`orbit.task.list`), its answer is the
/// output and no CLI shaping applies.
fn shape_tool_output(
    tool_name: &str,
    output: Value,
    list_policy: &TaskListResultPolicy,
    full: bool,
    fields: &[String],
    bare_field: bool,
) -> Result<Value, OrbitError> {
    if list_policy.owns_result() {
        return Ok(list_policy.finalize(output));
    }
    if full {
        return Ok(output);
    }

    if !fields.is_empty() {
        // A bare single-field tool projection returns the raw value (a
        // `field`-alias `comments` → the comments array). CLI `--fields` is
        // an object-key filter, so re-wrap that value before selecting.
        let output = wrap_single_field_value(output, fields, bare_field);
        let shaped = filter_top_level_fields(output, fields);
        ensure_write_sidecars_present(tool_name, fields, &shaped)?;
        return Ok(shaped);
    }

    Ok(artifact_put_result::artifact_put_default_result(
        tool_name, output,
    ))
}

fn ensure_write_sidecars_present(
    tool_name: &str,
    fields: &[String],
    output: &Value,
) -> Result<(), OrbitError> {
    if !is_task_write_tool(tool_name) {
        return Ok(());
    }
    let Value::Object(map) = output else {
        return Ok(());
    };
    for sidecar in WRITE_SIDECAR_FIELDS {
        if fields.iter().any(|field| field == sidecar) && !map.contains_key(*sidecar) {
            return Err(OrbitError::InvalidInput(missing_write_sidecar_message(
                sidecar,
            )));
        }
    }
    Ok(())
}

fn missing_write_sidecar_message(field: &str) -> String {
    format!(
        "requested field `{field}` is not in the tool output. Task writes omit `comments` and \
         `history` by default; pass --input '{{\"fields\":[\"{field}\"]}}' (or \"field\":\"{field}\") \
         to request them from the tool."
    )
}

fn wrap_single_field_value(output: Value, fields: &[String], bare_field: bool) -> Value {
    match fields {
        [field] if bare_field || !matches!(output, Value::Object(_)) => {
            let mut map = Map::new();
            map.insert(field.clone(), output);
            Value::Object(map)
        }
        _ => output,
    }
}

fn filter_top_level_fields(value: Value, fields: &[String]) -> Value {
    let mut retained_fields = fields.to_vec();
    if !retained_fields.iter().any(|field| field == "audit_warning") {
        retained_fields.push("audit_warning".to_string());
    }
    match value {
        Value::Object(map) => Value::Object(select_fields(map, &retained_fields)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| match item {
                    Value::Object(map) => Value::Object(select_fields(map, &retained_fields)),
                    other => other,
                })
                .collect(),
        ),
        other => other,
    }
}
