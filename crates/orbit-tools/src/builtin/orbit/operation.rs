//! MCP adapter over the operations-as-data kernel.
//!
//! An operation is declared once in `orbit-common` and each surface derives
//! its wiring. This module turns every [`OperationSpec`] of a noun into one
//! registered [`OperationTool`]: the schema MCP advertises, the workspace scope
//! it is registered at, and its execution kind all come from the spec, so no
//! verb needs a hand-written [`Tool`] implementation.
//!
//! Every call is checked against its spec here, before dispatch: this is the
//! one entry every surface reaches (MCP, `orbit tool run`, the CLI, the
//! dashboard and the deterministic dispatcher), so they all share one
//! validation and the handler receives canonical input.
//!
//! A migrated noun supplies its registry, a `From<Verb> for OrbitBuiltinAction`
//! impl in [`crate::host`], and its [`GuardedModes`] table: guarded modes,
//! input the session supplies, and schema extensions.

use orbit_common::OrbitError;
use orbit_common::governance::friction::FrictionVerb;
use orbit_common::governance::operation::{
    Effect, NounSpec, OperationInput, OperationSpec, OperationVerb, ToolOnlyRegistration,
};
use orbit_common::governance::tool_schema::tool_input_schema;
use orbit_types::tool::{McpIdRouteDeclaration, ToolParam, ToolSchema};
use serde_json::Value;

use crate::{OrbitBuiltinAction, Tool, ToolContext, ToolExecutionKind, ToolRegistry};

/// A noun's MCP surface table: what the tool entry does for a verb beyond
/// what its spec declares.
///
/// A guarded mode is an optional variant of a verb, selected by an input
/// field, that another host action serves under stricter checks (an
/// acknowledged unconditional mint, a compare-and-set toggle). Each noun
/// supplies exhaustive matches for the methods it overrides; every method
/// defaults to no behavior, so a noun with no guarded mode, input shaping or
/// schema extension declares an empty impl.
pub(super) trait GuardedModes: OperationVerb {
    /// Serve or refuse a call before its spec checks the input: a guarded
    /// mode that owns its whole input contract, or a refusal that must
    /// precede every field check. `None` hands the call on.
    fn preempt(self, _ctx: &ToolContext, _input: &Value) -> Option<Result<Value, OrbitError>> {
        None
    }

    /// Whether this verb's preemption runs after its input and family fields
    /// are checked. Some authenticated operations expose their request shape
    /// as useful feedback before refusing an unauthenticated call.
    fn preempt_after_input_check(self) -> bool {
        false
    }

    /// Override the noun's registration for a tool with no MCP scope.
    fn tool_only_registration(self) -> Option<ToolOnlyRegistration> {
        None
    }

    /// Normalize a noun's legacy wire shapes before strict spec parsing.
    /// Guarded modes have already taken ownership of their input contract.
    fn normalize_input(self, _input: &mut Value) {}

    /// Serve a call that selects a guarded mode of this verb; `None` hands it
    /// to the verb's own handler.
    fn guarded_mode(
        self,
        _ctx: &ToolContext,
        _input: &OperationInput,
    ) -> Option<Result<Value, OrbitError>> {
        None
    }

    /// Complete canonical input bound for the verb's own handler with what
    /// the calling session supplies, such as its workspace, or refuse it.
    fn shape_input(self, _ctx: &ToolContext, _input: &mut Value) -> Result<(), OrbitError> {
        Ok(())
    }

    /// Validate input rules that do not depend on a session or perform a write.
    fn validate_tool_input(self, _input: &Value) -> Result<(), OrbitError> {
        Ok(())
    }

    /// One sentence saying what a call of this verb with `input` would do,
    /// for a person deciding whether to approve it. Computing it writes
    /// nothing. `None` for a verb or an input with no preview.
    fn preview(self, _input: &Value) -> Option<String> {
        None
    }

    /// JSON Schema the flat parameter list cannot express, such as a guarded
    /// mode's conditionals, applied to the derived input schema. Only MCP
    /// reads it.
    fn schema_extension(self) -> Option<fn(&mut Value)> {
        None
    }
}

impl GuardedModes for FrictionVerb {}

impl GuardedModes for orbit_common::governance::agents::AgentsVerb {}

impl GuardedModes for orbit_common::governance::automation::AutomationVerb {}

impl GuardedModes for orbit_common::governance::codebase::CodebaseVerb {}

impl GuardedModes for orbit_common::governance::drain::DrainVerb {}

impl GuardedModes for orbit_common::governance::experiment::ExperimentVerb {}

impl GuardedModes for orbit_common::governance::workspace_claim::WorkspaceClaimVerb {}

/// One registry operation, exposed as a tool.
///
/// The spec supplies the schema, the exposure policy and the execution kind;
/// the verb it carries is what the runtime host dispatches on.
pub struct OperationTool<V: 'static>(pub &'static OperationSpec<V>);

impl<V> Tool for OperationTool<V>
where
    V: GuardedModes,
    OrbitBuiltinAction: From<V>,
{
    fn schema(&self) -> ToolSchema {
        operation_tool_schema(self.0)
    }

    fn declared_id_route(&self) -> McpIdRouteDeclaration {
        self.0.id_route
    }

    fn input_aliases(&self) -> Vec<(&'static str, &'static str)> {
        self.0
            .wire_params()
            .flat_map(|param| param.aliases.iter().map(move |alias| (param.name, *alias)))
            .collect()
    }

    fn input_schema(&self) -> Option<Value> {
        let extend = self.0.verb.schema_extension()?;
        let mut schema = Value::Object(tool_input_schema(&self.schema()));
        extend(&mut schema);
        Some(schema)
    }

    fn execution_kind(&self) -> ToolExecutionKind {
        match self.0.effect {
            Effect::Read => ToolExecutionKind::ReadOnly,
            Effect::Write => ToolExecutionKind::Mutating,
        }
    }

    fn check_input(&self, input: &Value) -> Result<Vec<String>, OrbitError> {
        if let Some(fields) = input.as_object() {
            for param in self
                .0
                .params()
                .filter(|param| param.mcp_description.is_none())
            {
                if fields.contains_key(param.name)
                    || param
                        .aliases
                        .iter()
                        .any(|alias| fields.contains_key(*alias))
                {
                    return Err(OrbitError::InvalidInput(format!(
                        "unknown field '{}'",
                        param.name
                    )));
                }
            }
        }
        self.0.verb.validate_tool_input(input)?;
        let mut input = input.clone();
        self.0.verb.normalize_input(&mut input);
        let input = self.0.parse_input(input)?;
        Ok(input.unknown_fields().to_vec())
    }

    fn preview(&self, input: &Value) -> Option<String> {
        let mut input = input.clone();
        self.0.verb.normalize_input(&mut input);
        let input = self.0.parse_input_fields(input).ok()?;
        self.0.verb.preview(input.as_value())
    }

    fn cli_spelling(&self) -> Option<String> {
        (!self.0.cli_path.is_empty())
            .then(|| format!("orbit {} {}", V::noun().cli_name, self.0.cli_path.join(" ")))
    }

    fn execute(&self, ctx: &ToolContext, input: Value) -> Result<Value, OrbitError> {
        self.execute_with_input_check(ctx, input, &|_| Ok(()))
    }

    fn execute_with_input_check(
        &self,
        ctx: &ToolContext,
        mut input: Value,
        check: &dyn Fn(&Value) -> Result<(), OrbitError>,
    ) -> Result<Value, OrbitError> {
        if let Some(host) = ctx.orbit_host.as_deref() {
            host.prepare_operation_input(self.0.verb.into(), &mut input)?;
        }
        let preempt_after_input_check = self.0.verb.preempt_after_input_check();
        if !preempt_after_input_check && let Some(served) = self.0.verb.preempt(ctx, &input) {
            return served;
        }
        self.0.verb.normalize_input(&mut input);
        let input = self.0.parse_input_fields(input)?;
        check(input.as_value())?;
        self.0.require_input_fields(&input)?;
        if preempt_after_input_check
            && let Some(served) = self.0.verb.preempt(ctx, input.as_value())
        {
            return served;
        }
        if let Some(served) = self.0.verb.guarded_mode(ctx, &input) {
            return served;
        }
        let unknown_warnings =
            super::report_unknown_fields(ctx, self.0.tool_name, &input, |field| {
                self.0.suggest_unknown_field(field)
            });
        let mut input = input.into_value();
        self.0.verb.shape_input(ctx, &mut input)?;
        let mut output = super::execute_host_action(ctx, input, self.0.verb.into())?;
        super::attach_unknown_field_warnings(&mut output, unknown_warnings);
        Ok(output)
    }
}

/// Register every operation a noun declares, under the exposure each declares.
/// Each MCP operation's toolset comes from the builtin toolset table.
pub(super) fn register_noun<V>(registry: &mut ToolRegistry, noun: &'static NounSpec<V>)
where
    V: GuardedModes,
    OrbitBuiltinAction: From<V>,
{
    for spec in noun.operations {
        let tool = OperationTool(spec);
        match spec.mcp_scope {
            Some(scope) => registry.register_mcp(tool, scope),
            None => match spec
                .verb
                .tool_only_registration()
                .unwrap_or(noun.tool_only_registration)
            {
                ToolOnlyRegistration::Active => registry.register(tool),
                ToolOnlyRegistration::Inactive => registry.register_inactive(tool),
            },
        }
    }
}

/// Derive the MCP tool schema an operation advertises.
///
/// Parameter order follows the spec's declaration order, which is contract: it
/// is what the shipped `mcp_tools_list` snapshot records.
pub(super) fn operation_tool_schema<V: 'static>(spec: &OperationSpec<V>) -> ToolSchema {
    ToolSchema {
        name: spec.tool_name.to_string(),
        description: spec.tool_description.to_string(),
        parameters: spec
            .mcp_params()
            .map(|(param, description)| ToolParam {
                name: param.name.to_string(),
                description: description.resolve(),
                param_type: param.param_type.as_tool_param_type().to_string(),
                required: param.required,
                enum_values: param.param_type.wire_enum_values(),
            })
            .collect(),
        builtin: true,
        additional_properties: Some(spec.additional_properties),
    }
}

/// Accept a logical identifier as a name in an approval preview.
pub(super) fn preview_identifier(value: &str) -> Option<&str> {
    (value.len() <= 96
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
    .then_some(value)
}
