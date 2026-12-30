use clap::Args;
use orbit_cmd::registry_runtime::{CliToolWorkspaceBinding, RegisteredRuntimeFactory};
use orbit_cmd::task_owner::WorkspaceIdentity;
use orbit_common::Env;
use orbit_common::OrbitError;
use orbit_common::governance::task::select_fields;
use orbit_common::observability::audit_id::audit_execution_id;
use orbit_core::Core;
use orbit_core::app::resident::route_resident_workspace_write_to_broker;
use orbit_core::app::task::{
    TaskFieldsResultPolicy, TaskListResultPolicy, TaskListResultProfile, artifact_put_result,
};
use orbit_core::app::tool::{self, CliWorkspaceBinding, Command, ToolEntryPoint};
use orbit_types::tool::{McpTransport, ToolSessionContext, tool_operation_name};
use serde_json::{Map, Value};
use std::sync::OnceLock;

use crate::command::mcp::ID_RESOLVED_WORKSPACE_TOOLS;
use crate::command::task::support;
use crate::command::{CommandOut, Payload};
use crate::output::common::render::detail_text;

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
    fields_policy: TaskFieldsResultPolicy,
    list_policy: TaskListResultPolicy,
}

impl ToolRunShape {
    /// Apply the call's resolved operation and output flags to its answer.
    pub(crate) fn render_tool_run_output(self, output: Value) -> CommandOut {
        let output = shape_tool_output(
            &self.operation_name,
            output,
            &self.list_policy,
            &self.fields_policy,
            self.full,
            &self.fields,
        )?;
        Ok(Payload::document(output).into())
    }
}

#[derive(Args)]
pub struct ToolRunArgs {
    /// Tool name
    pub name: String,
    /// JSON input for the tool; prefer --input-file for rich content
    #[arg(long)]
    pub input: Option<String>,
    /// JSON file to use as input; best for markdown or multi-line text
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
    #[arg(long, value_delimiter = ',', conflicts_with = "full")]
    pub fields: Vec<String>,
    /// Return the tool's full unfiltered JSON output
    #[arg(long)]
    pub full: bool,
    /// Host that the workspace selector names, by host name or `machine_id`
    #[arg(long, value_name = "HOST")]
    pub host: Option<String>,
    #[arg(skip)]
    pub(crate) parsed_input: OnceLock<Result<Value, String>>,
}

impl ToolRunArgs {
    /// Request write sidecars before workspace binding or dry-run admission.
    pub(crate) fn prepare_tool_run_input(&self) -> Result<Value, OrbitError> {
        let mut input = self.parsed_input()?;
        TaskFieldsResultPolicy::request_selected_fields(&self.name, &mut input, &self.fields)?;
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
            fields_policy: TaskFieldsResultPolicy::for_call(&self.name, execution_input),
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
        if self.name == "orbit.attention"
            || route_resident_workspace_write_to_broker(
                env,
                tool_operation_name(&self.name, &value),
            )
        {
            return Ok(ToolRunBootstrap::CwdWorkspace);
        }
        if let Some(selector) = trimmed_string_field(&value, "workspace") {
            return Ok(ToolRunBootstrap::SelectedWorkspace(selector));
        }
        if ID_RESOLVED_WORKSPACE_TOOLS.contains(&tool_operation_name(&self.name, &value)) {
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
        let workspace_binding = if claimed_owner_call
            || self.name == "orbit.attention"
            || route_resident_workspace_write_to_broker(
                env,
                tool_operation_name(&self.name, &input),
            ) {
            CliToolWorkspaceBinding::default()
        } else {
            RegisteredRuntimeFactory::bind_cli_tool_workspace_for_core(
                env,
                &initial_binding.global_root,
                &initial_binding.repo_root,
                initial_binding.composition_snapshot.as_deref(),
                &mut input,
                &self.name,
            )?
        };
        // The entry already raised the warning of the selector that opened
        // this runtime, and holds it in a machine mode until success.
        if let Some(warning) = workspace_binding.forward_warning.as_deref()
            && orbit_core::app::workspace::workspace_forward_warning(core) != Some(warning)
        {
            eprintln!("warning: {}", detail_text(warning));
        }
        let (core, binding) = match workspace_binding.core.as_ref() {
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
        let output =
            support::attach_bound_workspace_identity(&self.name, &input, owner.as_ref(), output)?;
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

/// The `orbit.task.list` result profile `orbit tool run`'s output flags ask for.
fn task_list_result_profile(full: bool, fields: &[String]) -> TaskListResultProfile<'_> {
    if full {
        TaskListResultProfile::Full
    } else {
        TaskListResultProfile::Fields(fields)
    }
}

/// `list_policy` and `fields_policy` are Core's result policies for this call.
/// When `list_policy` owns the result (`orbit.task.list`), its answer is the
/// output and no CLI shaping applies. `fields_policy` says whether the tool
/// already answered one field's bare value and refuses a selected field the
/// answer omits.
fn shape_tool_output(
    tool_name: &str,
    output: Value,
    list_policy: &TaskListResultPolicy,
    fields_policy: &TaskFieldsResultPolicy,
    full: bool,
    fields: &[String],
) -> Result<Value, OrbitError> {
    if list_policy.owns_result() {
        return Ok(list_policy.finalize(output));
    }
    if full {
        return Ok(output);
    }

    if fields_policy.is_guarded_outcome(&output) {
        return Ok(output);
    }

    if !fields.is_empty() {
        // A bare single-field tool projection returns the raw value (a
        // `field`-alias `comments` → the comments array). CLI `--fields` is
        // an object-key filter, so re-wrap that value before selecting.
        let output = wrap_single_field_value(output, fields_policy.bare_field_name());
        let shaped = filter_top_level_fields(output, fields);
        fields_policy.ensure_selected_fields(fields, &shaped)?;
        return Ok(shaped);
    }

    Ok(artifact_put_result::artifact_put_default_result(
        tool_name, output,
    ))
}

/// Key a bare field answer by its name. A committed write's `audit_warning`
/// describes the call, not the field, so it stays beside that key.
fn wrap_single_field_value(output: Value, bare_field: Option<&str>) -> Value {
    match bare_field {
        Some(field) => {
            let (value, audit_warning) = split_audit_warning(output);
            let mut map = Map::new();
            map.insert(field.to_string(), value);
            if let Some(warning) = audit_warning {
                map.insert("audit_warning".to_string(), warning);
            }
            Value::Object(map)
        }
        None => output,
    }
}

/// Undo how Core attaches `audit_warning` to a bare field value: an object
/// gains the key, and any other JSON type moves under `value` beside it. No
/// task field is an object whose only key is `value`.
fn split_audit_warning(output: Value) -> (Value, Option<Value>) {
    let Value::Object(mut map) = output else {
        return (output, None);
    };
    let warning = map.remove("audit_warning");
    if warning.is_some()
        && map.len() == 1
        && let Some(value) = map.remove("value")
    {
        return (value, warning);
    }
    (Value::Object(map), warning)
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
