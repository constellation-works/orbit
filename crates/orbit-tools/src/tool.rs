//! Tool contract and the input helpers shared by builtin tools.

use orbit_common::OrbitError;
use orbit_types::tool::{McpIdRouteDeclaration, ToolParam, ToolSchema};
use serde_json::Value;

use super::context::ToolContext;

pub trait Tool: Send + Sync {
    fn schema(&self) -> ToolSchema;
    /// The tool's own JSON Schema for its input, when it declares one richer
    /// than [`ToolSchema::parameters`]; MCP advertises it as written.
    fn input_schema(&self) -> Option<Value> {
        None
    }
    /// The id-routing classification this tool declares at its definition
    /// site. The registry resolves it into the definition's
    /// `McpToolRules::id_route`; a builtin that addresses one id with an
    /// optional workspace and leaves this unspecified fails closed.
    fn declared_id_route(&self) -> McpIdRouteDeclaration {
        McpIdRouteDeclaration::Unspecified
    }
    /// The input spellings this tool accepts besides its canonical parameter
    /// names, as `(canonical, alias)`. Execution renames an alias before any
    /// field check, while the advertised schema lists canonical names only, so
    /// a preview that checks required fields must consult these as well.
    fn input_aliases(&self) -> Vec<(&'static str, &'static str)> {
        Vec::new()
    }
    /// Whether a successful invocation can have externally visible side effects.
    ///
    /// The conservative default keeps audit persistence fail-closed for every
    /// tool that has not explicitly proved it is observational only.
    fn execution_kind(&self) -> ToolExecutionKind {
        ToolExecutionKind::Mutating
    }
    /// The kind a call of this tool is audited as. It differs from
    /// [`Self::execution_kind`] only for a tool that reads but may store
    /// something for itself, such as a plugin tool that may rotate a secret.
    fn audited_kind(&self) -> ToolExecutionKind {
        self.execution_kind()
    }
    /// Check `input` against this tool's own input contract without running
    /// it, and return the fields the contract does not declare. The default
    /// reads the advertised parameters: a tool that parses its own input
    /// runs that parse instead.
    fn check_input(&self, input: &Value) -> Result<Vec<String>, OrbitError> {
        let schema = self.schema();
        let Some(fields) = input.as_object() else {
            return Err(OrbitError::InvalidInput(format!(
                "{} input must be a JSON object",
                schema.name
            )));
        };
        let aliases = self.input_aliases();
        let supplied = |name: &str| {
            fields.contains_key(name)
                || aliases
                    .iter()
                    .any(|(canonical, alias)| *canonical == name && fields.contains_key(*alias))
        };
        if let Some(missing) = schema
            .parameters
            .iter()
            .find(|param| param.required && !supplied(&param.name))
        {
            return Err(OrbitError::InvalidInput(format!(
                "`{}` requires `{}`",
                schema.name, missing.name
            )));
        }
        Ok(fields
            .keys()
            .filter(|field| {
                !schema.parameters.iter().any(|param| &param.name == *field)
                    && !aliases.iter().any(|(_, alias)| alias == field)
            })
            .cloned()
            .collect())
    }
    /// One sentence saying what a call with `input` would do, for a person
    /// deciding whether to approve it. Computing it writes nothing. `None`
    /// for a tool that cannot say.
    fn preview(&self, _input: &Value) -> Option<String> {
        None
    }
    /// The command line that reaches the same operation, without its
    /// arguments (`orbit task update`). `None` for a tool with no command.
    fn cli_spelling(&self) -> Option<String> {
        None
    }
    /// Execute with an additional surface check before dispatch. Tools that
    /// own input parsing run the check after field shapes are validated and
    /// before requiring fields; other tools check the original input.
    fn execute_with_input_check(
        &self,
        ctx: &ToolContext,
        input: Value,
        check: &dyn Fn(&Value) -> Result<(), OrbitError>,
    ) -> Result<Value, OrbitError> {
        check(&input)?;
        self.execute(ctx, input)
    }

    fn execute(&self, ctx: &ToolContext, input: Value) -> Result<Value, OrbitError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolExecutionKind {
    ReadOnly,
    Mutating,
}

/// Set `key` to `value` in a child's cleared-and-set environment pair list,
/// replacing an existing entry rather than appending a second one. Shared by
/// every surface that stamps `ORBIT_*` variables into a spawned child:
/// external tools, plugin backends, and the plugin callback session.
pub(crate) fn upsert_env(env_pairs: &mut Vec<(String, String)>, key: &str, value: String) {
    if let Some(existing) = env_pairs.iter_mut().find(|(name, _)| name == key) {
        existing.1 = value;
    } else {
        env_pairs.push((key.to_string(), value));
    }
}

pub(crate) fn tool_param(
    name: &str,
    description: &str,
    param_type: &str,
    required: bool,
) -> ToolParam {
    ToolParam {
        name: name.to_string(),
        description: description.to_string(),
        param_type: param_type.to_string(),
        required,
        enum_values: Vec::new(),
    }
}

/// Extract a non-empty string field from a tool input value.
///
/// Returns `Err(OrbitError::InvalidInput)` if the key is absent, not a string,
/// or contains only whitespace. The returned string is trimmed.
pub fn require_str(input: &Value, key: &str) -> Result<String, OrbitError> {
    let value = input
        .get(key)
        .ok_or_else(|| OrbitError::InvalidInput(format!("missing `{key}`")))?;
    // Accept both strings and numbers (agents often pass numeric IDs without quotes).
    let raw = match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return Err(OrbitError::InvalidInput(format!("missing `{key}`"))),
    };
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        return Err(OrbitError::InvalidInput(format!("missing `{key}`")));
    }
    Ok(trimmed)
}

/// Assert that a process result succeeded, returning a descriptive error if not.
///
/// Use this instead of the repeated `if !result.success { return Err(...) }` pattern.
/// The `label` should be the command name (e.g. `"gh pr comment"`) and is included
/// in the error message for diagnostics.
pub fn check_exec_result(
    result: &orbit_types::tool::ExecutionResult,
    label: &str,
) -> Result<(), OrbitError> {
    if result.success {
        Ok(())
    } else {
        Err(OrbitError::Execution(format!(
            "{label} failed: {}",
            result.stderr.trim()
        )))
    }
}
