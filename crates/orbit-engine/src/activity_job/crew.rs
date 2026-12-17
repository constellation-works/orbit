//! Crew settings resolver (ADR-0330).
//!
//! A rendered activity input that carries `crew` or `crew_config_key` selects
//! an activity-specific crew. Otherwise the run input is used, so dispatch
//! inherits the run's already-resolved crew.
//! The host returns the selected assignment and this module applies it over the
//! inline activity baseline field by field.

use orbit_types::identity::{CrewEnvVar, ReasoningEffort};
use orbit_types::workflow::activity_job::{AgentLoopSpec, Provider};
use serde_json::Value;

use super::dispatcher::DispatchError;
use crate::context::CrewConfig;
use crate::context::Recovery;

/// A run-scoped restriction on the crews this run may launch [ORB-11242]. The
/// key travels on the *run* input, so the restriction survives whichever input
/// selects the crew for a given activity.
const ALLOWED_CREWS_KEY: &str = "allowed_crews";

/// Activity input naming the configuration the host resolves the crew from
/// (a `workflow.purpose_crews.<purpose>` or `workflow.<tier>_complexity_crews`
/// pool, or the final-recovery binding `workflow.final_recovery_crews`).
const CREW_CONFIG_KEY: &str = "crew_config_key";

/// Activity input naming the provider the resolved crew must run on
/// [ORB-37945]; the host enforces it.
const REQUIRED_PROVIDER_KEY: &str = "required_provider";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAgentSettings {
    pub crew_name: Option<String>,
    pub provider: Provider,
    pub model: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    /// The crew's `env` entries. A crew without any keeps the inline
    /// activity's (always empty: assets cannot set them).
    pub env: Vec<CrewEnvVar>,
    /// The crew's own provider account, when it sets `env`.
    pub account: Option<String>,
    /// The crew sets `vision = false`.
    pub vision_disabled: bool,
}

/// Resolve one crew assignment for an activity. Explicit activity input wins —
/// a named `crew`, which the host uses as it is, else a `crew_config_key` the
/// host resolves from configuration; absent both, the run input preserves the
/// run's resolved crew selection.
pub fn resolve_crew_settings(
    host: &(impl Recovery + ?Sized),
    inline: &AgentLoopSpec,
    activity_input: &Value,
    run_input: &Value,
) -> Result<Option<ResolvedAgentSettings>, DispatchError> {
    let selected = if explicit_crew(activity_input).is_some()
        || non_empty_str(activity_input, CREW_CONFIG_KEY).is_some()
    {
        activity_input
    } else {
        run_input
    };
    let input = with_run_crew_allowlist(selected, run_input);
    let input = with_activity_provider_requirement(input, activity_input);
    let config = host.agent_crew_config_for_input(&input)?;
    Ok(config
        .as_ref()
        .map(|config| resolve_from_config(config, inline)))
}

/// Carry the run's crew allowlist onto whichever input selects the crew.
///
/// [ORB-11242] An activity that names its own crew or pool would otherwise be
/// resolved from an input that never saw the run's restriction, which is
/// exactly how an activity override reaches a provider the operator excluded. The run input is
/// the authority and always overwrites, so an activity input cannot widen it.
fn with_run_crew_allowlist(selected: &Value, run_input: &Value) -> Value {
    let Some(allowed) = run_input.get(ALLOWED_CREWS_KEY) else {
        return selected.clone();
    };
    let mut input = selected.clone();
    if let Some(object) = input.as_object_mut() {
        object.insert(ALLOWED_CREWS_KEY.to_string(), allowed.clone());
    }
    input
}

/// Carry the activity's provider requirement onto the input that selects the
/// crew [ORB-37945].
///
/// An activity that only restricts the provider inherits the run's crew, so the
/// run input is the one the host resolves. Without this the requirement is lost
/// before the host reads it and the work can launch on a provider the caller
/// excluded. A blank or null requirement places no restriction and never
/// replaces one already on the selected input. An explicitly empty `crew`
/// travels with a requirement so the host refuses it rather than falling back
/// to the inherited crew.
fn with_activity_provider_requirement(input: Value, activity_input: &Value) -> Value {
    let Some(required) = activity_input
        .get(REQUIRED_PROVIDER_KEY)
        .filter(|value| match value {
            Value::Null => false,
            Value::String(text) => !text.trim().is_empty(),
            _ => true,
        })
    else {
        return input;
    };
    let empty_crew = activity_input
        .get("crew")
        .filter(|value| value.as_str().is_some_and(|text| text.trim().is_empty()));
    // The inherited run input can be any JSON value, but the host reads crew
    // selection fields from an object. Preserve an object unchanged and
    // normalize other values so the activity's requirement reaches the host.
    let mut object = input.as_object().cloned().unwrap_or_default();
    object.insert(REQUIRED_PROVIDER_KEY.to_string(), required.clone());
    if let Some(crew) = empty_crew {
        object.insert("crew".to_string(), crew.clone());
    }
    Value::Object(object)
}

fn explicit_crew(input: &Value) -> Option<&str> {
    non_empty_str(input, "crew")
}

fn non_empty_str<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn resolve_from_config(config: &CrewConfig, inline: &AgentLoopSpec) -> ResolvedAgentSettings {
    ResolvedAgentSettings {
        crew_name: config.name.clone(),
        provider: config.provider.unwrap_or(inline.provider),
        model: config.model.clone().or_else(|| inline.model.clone()),
        reasoning_effort: config.reasoning_effort.or(inline.reasoning_effort),
        env: config.env.clone(),
        account: config.account.clone(),
        vision_disabled: config.vision_disabled,
    }
}

pub fn apply_resolved_settings(spec: &mut AgentLoopSpec, resolved: &ResolvedAgentSettings) {
    spec.crew_name = resolved.crew_name.clone();
    spec.provider = resolved.provider;
    spec.model = resolved.model.clone();
    spec.reasoning_effort = resolved.reasoning_effort;
    spec.crew_env.clone_from(&resolved.env);
    spec.crew_account.clone_from(&resolved.account);
    spec.crew_vision_disabled = resolved.vision_disabled;
}
