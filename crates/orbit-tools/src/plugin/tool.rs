//! A plugin tool: one `spec.tools[]` entry bound to its plugin's backend.
//!
//! `exec` runs one confined process per call with the versioned JSON
//! envelope on stdin and `{"ok": …}` on stdout; `mcp` proxies the call to
//! the plugin's long-lived stdio server for that caller's context — its
//! workspace and allowed-tools intersection — carrying the same `context`
//! object as `params._meta.orbit` (§4.2). Both validate the output against
//! `output_schema` before the caller sees it.

use orbit_common::OrbitError;
use orbit_exec::{StdinMode, spawn_owned_supervised_cancellable};
use orbit_types::plugin::{PluginExecutionKind, PluginProvenance};
use orbit_types::tool::{ToolParam, ToolSchema};
use serde_json::Value;
use std::cell::Cell;
use std::sync::Arc;

use super::backend::PluginBackendSpec;
use super::envelope::{
    BackendReply, CallSecrets, PluginCallRecord, apply_secret_updates, exec_envelope,
    parse_response_json, response_output, run_recorded, validate_output,
};
use super::lifecycle::broker_backend;
use super::mcp::McpBackend;
use super::schema::{CompiledSchema, InputViolations};
use crate::{Tool, ToolContext, ToolExecutionKind};

/// The most a refusal shows, with the words [`OrbitError::InvalidInput`] puts
/// before its text.
const MAX_INPUT_ERROR_BYTES: usize = 2048;

const MAX_DECLARED_ARG_NAMES: usize = 16;

thread_local! {
    static INPUT_SCHEMA_REFUSED: Cell<bool> = const { Cell::new(false) };
}

/// What the registry knows about a plugin-backed entry beyond its schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginToolBinding {
    pub provenance: PluginProvenance,
    pub execution_kind: PluginExecutionKind,
    /// Manifest declaration, active only after the host verifies consent.
    pub agent_callable: bool,
    /// Set on an inactive entry: why the plugin is not on the active surface
    /// and what would fix it.
    pub diagnostic: Option<String>,
}

/// How a plugin's tools reach their backend.
#[derive(Clone)]
pub enum PluginBackend {
    /// One process per call.
    Exec(Arc<PluginBackendSpec>),
    /// One stdio MCP server per caller context — workspace and allowed-tools
    /// intersection — per runtime, shared by every tool of the plugin.
    Mcp(Arc<McpBackend>),
}

impl PluginBackend {
    pub fn spec(&self) -> &Arc<PluginBackendSpec> {
        match self {
            Self::Exec(spec) => spec,
            Self::Mcp(backend) => backend.spec(),
        }
    }
}

pub struct PluginTool {
    /// Canonical `<ns>.<verb>` (or `orbit.<ns>.<verb>`).
    pub name: String,
    /// The manifest verb, which is also the `mcp` server's tool name.
    pub verb: String,
    pub description: String,
    pub parameters: Vec<ToolParam>,
    /// The manifest's resolved `input_schema`, when it declared one; MCP
    /// advertises it as written.
    pub input_schema: Option<Value>,
    /// Validator for the declared input schema, compiled at load.
    pub compiled_input_schema: Option<CompiledSchema>,
    pub execution_kind: PluginExecutionKind,
    /// The tool's `output_schema`, compiled once when the plugin loaded.
    pub output_schema: Option<CompiledSchema>,
    pub binding: Arc<PluginToolBinding>,
    pub backend: PluginBackend,
}

impl PluginTool {
    /// The declared `input_schema`'s verdict on `input`, before any backend
    /// starts. A conformance run asks it too, so a golden whose input the
    /// schema refuses is refused as a real call is.
    pub fn validate_input(&self, input: &Value) -> Result<(), OrbitError> {
        let Some(schema) = &self.compiled_input_schema else {
            return Ok(());
        };
        let Some(violations) = schema.input_violations(input) else {
            return Ok(());
        };
        INPUT_SCHEMA_REFUSED.with(|cell| cell.set(true));
        let properties = schema.schema().get("properties").and_then(Value::as_object);
        let forbids_additional =
            schema.schema().get("additionalProperties") == Some(&Value::Bool(false));
        Err(OrbitError::InvalidInput(format_input_refusal(
            &self.name,
            &violations,
            properties,
            forbids_additional,
        )))
    }

    // Validate the original answer, then mask it at the common return boundary.
    // A mask must neither make an invalid answer valid nor reject a valid one.
    fn execute_with_secrets(
        &self,
        ctx: &ToolContext,
        input: Value,
        secrets: &CallSecrets,
    ) -> Result<Value, OrbitError> {
        let output = match &self.backend {
            PluginBackend::Exec(spec) => self.execute_process(spec, ctx, input, secrets)?,
            PluginBackend::Mcp(backend) if ctx.brokered_caller.is_some() => {
                let call = ctx.broker_call.as_ref().ok_or_else(|| {
                    OrbitError::PolicyDenied(
                        "brokered MCP calls require a host-owned session lifetime".to_string(),
                    )
                })?;
                broker_backend(&call.sessions, backend).call_with_secrets(
                    ctx,
                    self.record(),
                    &self.verb,
                    input,
                    secrets,
                )?
            }
            PluginBackend::Mcp(backend) => {
                backend.call_with_secrets(ctx, self.record(), &self.verb, input, secrets)?
            }
        };
        validate_output(&self.name, self.output_schema.as_ref(), &output)?;
        Ok(output)
    }
}

impl PluginTool {
    fn record(&self) -> PluginCallRecord<'_> {
        PluginCallRecord {
            tool: &self.name,
            reads: self.execution_kind() == ToolExecutionKind::ReadOnly,
            recorded: self.audited_kind() == ToolExecutionKind::Mutating,
        }
    }

    fn execute_process(
        &self,
        spec: &PluginBackendSpec,
        ctx: &ToolContext,
        input: Value,
        secrets: &CallSecrets,
    ) -> Result<Value, OrbitError> {
        let prepared = spec.prepared_program_spec(ctx)?;
        let spec = prepared.as_ref();
        let cwd = ctx.cwd.clone().ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "plugin tool '{}' requires ToolContext.cwd",
                self.name
            ))
        })?;
        let envelope = exec_envelope(spec, ctx, &self.name, input, secrets);
        let stdin = serde_json::to_vec(&envelope).map_err(|error| {
            OrbitError::Execution(format!("serialize plugin envelope: {error}"))
        })?;
        let timeout_ms = spec.timeout_ms();
        let mut launch = spec.prepare_launch(
            ctx,
            &cwd,
            Some(&self.name),
            Some(timeout_ms),
            StdinMode::Bytes(stdin.clone()),
        )?;
        secrets.record_delivery();
        let (output, response) = run_recorded(ctx, self.record(), || {
            let started = Cell::new(false);
            // Signals are intercepted before the spawn and stay pending through
            // `bind_pid`: a SIGTERM there would otherwise exit the host on its
            // default disposition and orphan the backend's process group.
            let (output, stop_cause) = match spawn_owned_supervised_cancellable(
                &ctx.env,
                || {
                    let child = launch.spawn_bound()?;
                    started.set(true);
                    Ok(child)
                },
                Some(timeout_ms),
                Some(stdin),
                ctx.broker_call.as_ref().map(|call| call.cancelled.as_ref()),
            ) {
                Ok(outcome) => (outcome.result, outcome.stop_cause),
                Err(error) => {
                    let reply = if started.get() {
                        BackendReply::Lost
                    } else {
                        BackendReply::NotStarted(error.to_string())
                    };
                    return (Err(error), reply, Default::default());
                }
            };
            // A backend may report a rotation and then remain alive until a
            // disconnect cancels it. Apply a complete reply even when supervision
            // ended the process; a service-side rotation cannot be rolled back.
            let response = parse_response_json(&self.name, &output.stdout);
            let stored = match &response {
                Ok(response) => {
                    apply_secret_updates(spec, &self.name, secrets, response.get("secret_updates"))
                }
                Err(_) => Default::default(),
            };
            // A stopped backend has no code of its own: a timeout or a cancel
            // reports none, and a signal to this process reports the signal's.
            let reply = match output.exit_code {
                Some(code) if stop_cause.is_none() => {
                    BackendReply::Answered(format!("the backend exited with code {code}"))
                }
                _ => BackendReply::Lost,
            };
            (Ok((output, response)), reply, stored)
        })?;

        // Typed, so a caller that must not read an outcome into a timeout
        // (a decision apply step) tells it apart without parsing the text.
        if output.timed_out {
            return Err(OrbitError::ExecutionTimeout {
                timeout_ms,
                message: format!(
                    "plugin tool '{}' timed out after {timeout_ms} ms",
                    self.name
                ),
            });
        }
        if !output.success {
            return Err(OrbitError::Execution(format!(
                "plugin tool '{}' exited with {}: {}",
                self.name,
                output.exit_code.unwrap_or(1),
                secrets.mask_delivered(output.stderr.trim())
            )));
        }
        response_output(&self.name, &response?)
    }
}

impl Tool for PluginTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.name.clone(),
            description: self.description.clone(),
            parameters: self.parameters.clone(),
            builtin: false,
            additional_properties: None,
        }
    }

    fn input_schema(&self) -> Option<Value> {
        self.input_schema.clone()
    }

    fn refuses_input(&self, input: &Value) -> bool {
        self.compiled_input_schema
            .as_ref()
            .is_some_and(|schema| schema.input_violations(input).is_some())
    }

    fn execution_kind(&self) -> ToolExecutionKind {
        match self.execution_kind {
            PluginExecutionKind::ReadOnly => ToolExecutionKind::ReadOnly,
            PluginExecutionKind::Mutating => ToolExecutionKind::Mutating,
        }
    }

    fn audited_kind(&self) -> ToolExecutionKind {
        if self.backend.spec().secrets.any_rotatable() {
            ToolExecutionKind::Mutating
        } else {
            self.execution_kind()
        }
    }

    fn execute(&self, ctx: &ToolContext, input: Value) -> Result<Value, OrbitError> {
        // The backend program itself is not subject to the caller's program
        // allowlist: it is a fixed program from a manifest the operator
        // installed and enabled, gated by the activity's `allowed_tools` and
        // the governed-operation row before this point. What the backend
        // declares it *spawns* (`requires.programs`) is bounded by that
        // allowlist, through the same gate `proc.spawn` applies — or, for a
        // deterministic step with no agent in the loop, by the operator's
        // grant re-read for this call (`ToolCaller`).
        self.backend.spec().enforce_programs(ctx, &self.name)?;
        self.validate_input(&input)?;
        let secrets = CallSecrets::resolve(self.backend.spec())?;
        self.execute_with_secrets(ctx, input, &secrets)
            .map(|output| secrets.mask_json(output))
            .map_err(|error| secrets.mask_error(error))
    }
}

/// Take whether the last plugin call on this thread was refused by its
/// declared `input_schema`, clearing the flag. The audited dispatch boundary
/// clears it before a call and reads it after, so the refused request's values
/// and keys stay out of the audit row.
pub fn take_plugin_input_refusal() -> bool {
    INPUT_SCHEMA_REFUSED.with(|cell| cell.replace(false))
}

// Bound bytes without splitting UTF-8. This also bounds schema-provided names.
pub(super) fn bounded(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit.saturating_sub(3);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

fn more_errors(count: usize) -> String {
    let noun = if count == 1 { "error" } else { "errors" };
    format!("and {count} more {noun}")
}

/// Format a plugin input-schema refusal within [`MAX_INPUT_ERROR_BYTES`],
/// reserving room so both the omitted-error count and the declared-argument
/// omission count survive when details are long.
fn format_input_refusal(
    tool_name: &str,
    violations: &InputViolations,
    properties: Option<&serde_json::Map<String, Value>>,
    forbids_additional: bool,
) -> String {
    let prefix = format!(
        "plugin tool '{}' input violates its input_schema: ",
        bounded(tool_name, 160)
    );
    let shown_before = OrbitError::InvalidInput(String::new()).to_string().len();
    let body_budget = MAX_INPUT_ERROR_BYTES
        .saturating_sub(shown_before + prefix.len())
        .saturating_sub(1);
    let full_guidance = format_guidance(properties, forbids_additional, usize::MAX);
    let full_details = format_details(&violations.details, violations.omitted, usize::MAX);
    if full_details.len() + full_guidance.len() <= body_budget {
        return format!("{prefix}{full_details}.{full_guidance}");
    }
    let guidance_budget = full_guidance.len().min(body_budget / 2);
    let guidance = format_guidance(properties, forbids_additional, guidance_budget);
    let details_budget = body_budget.saturating_sub(guidance.len());
    let details = format_details(&violations.details, violations.omitted, details_budget);
    format!("{prefix}{details}.{guidance}")
}

fn format_details(details: &[String], extra_omitted: usize, budget: usize) -> String {
    let total = details.len() + extra_omitted;
    let whole = if extra_omitted > 0 {
        format!("{}; {}", details.join("; "), more_errors(extra_omitted))
    } else {
        details.join("; ")
    };
    if whole.len() <= budget {
        return whole;
    }
    // Size the marker for `total`, which has at least as many digits as any
    // actual omitted count, so the marker always fits the reservation.
    let marker_room = 2 + more_errors(total).len();
    let items_budget = budget.saturating_sub(marker_room);
    let mut kept = Vec::new();
    let mut used = 0;
    for detail in details {
        let sep = if kept.is_empty() { 0 } else { 2 };
        if used + sep + detail.len() <= items_budget {
            used += sep + detail.len();
            kept.push(detail.as_str());
        } else {
            break;
        }
    }
    if kept.is_empty() {
        if total == 1 {
            return bounded(&details[0], budget);
        }
        let omitted = total - 1;
        let suffix = format!("; {}", more_errors(omitted));
        if suffix.len() + 4 <= budget {
            return format!("{}{suffix}", bounded(&details[0], budget - suffix.len()));
        }
        return bounded(&more_errors(total), budget);
    }
    let omitted = total - kept.len();
    format!("{}; {}", kept.join("; "), more_errors(omitted))
}

fn format_guidance(
    properties: Option<&serde_json::Map<String, Value>>,
    forbids_additional: bool,
    budget: usize,
) -> String {
    match properties {
        Some(properties) if properties.is_empty() => {
            let msg = " No named arguments are declared.";
            if msg.len() <= budget {
                msg.to_string()
            } else {
                String::new()
            }
        }
        Some(properties) => {
            let total = properties.len();
            let listed = total.min(MAX_DECLARED_ARG_NAMES);
            let names = properties
                .keys()
                .take(listed)
                .map(|name| bounded(name, 80))
                .collect::<Vec<_>>();
            let unlisted = total.saturating_sub(listed);
            let whole = if unlisted > 0 {
                format!(
                    " Declared arguments: {}, and {unlisted} more.",
                    names.join(", ")
                )
            } else {
                format!(" Declared arguments: {}.", names.join(", "))
            };
            if whole.len() <= budget {
                return whole;
            }
            let header = " Declared arguments: ";
            let marker_room = format!(", and {total} more.").len();
            let names_budget = budget.saturating_sub(header.len() + marker_room);
            let mut kept = Vec::new();
            let mut used = 0;
            for name in &names {
                let sep = if kept.is_empty() { 0 } else { 2 };
                if used + sep + name.len() <= names_budget {
                    used += sep + name.len();
                    kept.push(name.as_str());
                } else {
                    break;
                }
            }
            if kept.is_empty() {
                let compact = format!(" Declared arguments: {total} more.");
                return if compact.len() <= budget {
                    compact
                } else {
                    String::new()
                };
            }
            let omitted = total - kept.len();
            format!("{header}{}, and {omitted} more.", kept.join(", "))
        }
        None if forbids_additional => {
            let msg = " No named arguments are declared.";
            if msg.len() <= budget {
                msg.to_string()
            } else {
                String::new()
            }
        }
        None => String::new(),
    }
}
