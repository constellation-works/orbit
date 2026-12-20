use orbit_common::OrbitError;
use orbit_engine::{CrewConfig, DispatchError};
use orbit_types::task::TaskComplexity;
use orbit_types::workflow::CrewPurpose;
use serde_json::Value;

use crate::app::run::get_job_run_backend;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::engine::crew::BundleCrews;
use crate::runtime::engine::crew::enforce_crew_allowlist;
use crate::runtime::engine::environment_host::typed_crew_config;
use crate::unit::crew_pool::{
    self, complexity_crews_key, complexity_of_crews_key, random_crew_ticket,
};

/// The retired `workflow.system_crew` activity route [ORB-15663]. A run
/// admitted before the lane was retired, or a job or activity a user edited,
/// may still carry it.
const RETIRED_SYSTEM_CREW_KEY: &str = "workflow.system_crew";

/// The pool a retired `system` route draws from: medium, the tier an
/// unassessed task is verified on, because the work that used the route
/// (recovery, the pilot) is not known to be low.
const RETIRED_SYSTEM_CREW_COMPLEXITY: TaskComplexity = TaskComplexity::Medium;

/// Activity input key carrying the provider the caller requires the resolved
/// crew to run on [ORB-37945].
///
/// Scribe's provider-only mode binds only crew names, and a crew renamed or
/// remapped to another provider still resolves by name. The name is not
/// enough: the resolved `assignment.provider` must match before launch.
const REQUIRED_PROVIDER_INPUT_KEY: &str = "required_provider";

pub(super) fn agent_crew_config_for_input(
    runtime: &Run,
    input: &serde_json::Value,
) -> Result<Option<CrewConfig>, DispatchError> {
    let required_provider = required_provider_from_input(input)?;
    // An explicit empty `crew` alongside `required_provider` refuses instead
    // of falling back to the run's crew: the caller scoped this activity to
    // one provider, and a silent fallback could spend another.
    if let Some(required) = required_provider.as_deref()
        && input
            .get("crew")
            .and_then(Value::as_str)
            .is_some_and(|value| value.trim().is_empty())
    {
        return Err(DispatchError::JobValidation(format!(
            "activity requires provider `{required}` but names an empty `crew`; \
             refusing to fall back to the run's crew"
        )));
    }
    let named = input
        .get("crew")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let names_retired = named.is_some_and(|crew| {
        orbit_config::names_retired_system_crew(crew, runtime.base().settings().crews())
    });
    // An explicit crew is used as it is: no purpose or pool draw overrides it
    // [ORB-16511]. A retired `system` name this host does not define is not
    // one.
    let explicit = named.filter(|_| !names_retired);
    let mut config_key = input
        .get("crew_config_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    // [ORB-15663] The retired system route, and an explicit `crew: system`
    // this host does not define, draw from a complexity pool instead.
    let retired_route = explicit.is_none()
        && (config_key.as_deref() == Some(RETIRED_SYSTEM_CREW_KEY)
            || (config_key.is_none() && names_retired));
    if retired_route {
        tracing::warn!(
            pool = %complexity_crews_key(RETIRED_SYSTEM_CREW_COMPLEXITY),
            "{}",
            orbit_config::RETIRED_SYSTEM_CREW_WARNING
        );
        config_key = Some(complexity_crews_key(RETIRED_SYSTEM_CREW_COMPLEXITY));
    }
    let config_key = config_key.as_deref().filter(|_| explicit.is_none());
    let crew = match (explicit, config_key) {
        (Some(crew_name), _) => runtime
            .host()
            .resolve_crew_for_task(Some(crew_name), None)
            .map_err(|error| {
                DispatchError::JobValidation(format!(
                    "explicit activity crew `{crew_name}` cannot be resolved or used: {error}"
                ))
            })?,
        (None, Some(orbit_types::workflow::FINAL_RECOVERY_CREWS_KEY)) => {
            crew_pool::final_recovery_crew(runtime, input, &mut random_crew_ticket).map_err(
                |error| {
                    crew_unresolved(
                        "activity crew drawn from `workflow.purpose_crews.final_recovery` cannot \
                         be resolved or used",
                        error,
                    )
                },
            )?
        }
        (None, Some(key)) => match CrewPurpose::from_purpose_key(key) {
            Some(purpose) => {
                crew_pool::purpose_activity_crew(runtime, input, purpose, &mut random_crew_ticket)
                    .map_err(|error| {
                    crew_unresolved(
                        format!("activity crew drawn from `{key}` cannot be resolved or used"),
                        error,
                    )
                })?
            }
            None => {
                let complexity = complexity_of_crews_key(key).ok_or_else(|| {
                    DispatchError::JobValidation(format!(
                        "activity crew names unsupported configuration key `{key}`"
                    ))
                })?;
                crew_pool::complexity_pool_activity_crew(
                    runtime,
                    input,
                    complexity,
                    &mut random_crew_ticket,
                )
                .map_err(|error| {
                    crew_unresolved(
                        format!("activity crew drawn from `{key}` cannot be resolved or used"),
                        error,
                    )
                })?
            }
        },
        // An activity's input is step-shaped, never an authenticated
        // preparation run, so a mixed bundle here always fails closed.
        (None, None) => {
            crew_pool::resolve_crew_for_run_input(runtime, input, BundleCrews::Unanimous).map_err(
                |error| {
                    DispatchError::JobValidation(format!(
                        "run crew cannot be resolved or used for activity dispatch: {error}"
                    ))
                },
            )?
        }
    };
    // [ORB-11242] The last gate before a provider process is launched, and
    // the only one that sees the crew *after* alias and default resolution.
    // A pool draw, an explicit activity crew, and the run's own crew
    // all arrive here, so one check covers every route into a provider.
    let allowlist = runtime
        .host()
        .crew_allowlist_from_input(input)
        .map_err(|error| {
            DispatchError::JobValidation(format!(
                "run crew allowlist cannot be resolved for activity dispatch: {error}"
            ))
        })?;
    let origin = match (explicit, config_key) {
        (Some(_), _) => "an explicit activity crew".to_string(),
        (None, Some(key)) => format!("`{key}`"),
        (None, None) => "this run's crew".to_string(),
    };
    enforce_crew_allowlist(allowlist.as_ref(), &crew, &origin)
        .map_err(|error| DispatchError::JobValidation(error.to_string()))?;
    if let Some(required) = required_provider.as_deref() {
        enforce_required_provider(required, &crew, &origin)?;
    }
    Ok(Some(typed_crew_config(&crew)))
}

/// Read the caller's required provider off an activity input.
///
/// Absent, null, or blank means the caller placed no restriction, so behavior
/// is unchanged. Any other non-string shape refuses: silently ignoring a
/// provider scope would spend a provider the caller excluded.
fn required_provider_from_input(input: &Value) -> Result<Option<String>, DispatchError> {
    let Some(raw) = input.get(REQUIRED_PROVIDER_INPUT_KEY) else {
        return Ok(None);
    };
    match raw {
        Value::Null => Ok(None),
        Value::String(value) => {
            let trimmed = value.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        }
        other => Err(DispatchError::JobValidation(format!(
            "`{REQUIRED_PROVIDER_INPUT_KEY}` must be a provider name, got {other}"
        ))),
    }
}

/// Refuse a resolved crew that runs on another provider than the caller
/// requires [ORB-37945].
///
/// Runs next to `enforce_crew_allowlist`: an explicit activity crew, a pool
/// draw, and the run's own crew all arrive here after alias and default
/// resolution, so one check covers a crew renamed or remapped to another
/// provider. There is deliberately no fallback: quietly re-routing would
/// spend a provider the caller excluded.
fn enforce_required_provider(
    required: &str,
    crew: &orbit_types::identity::Crew,
    origin: &str,
) -> Result<(), DispatchError> {
    if crew
        .assignment
        .provider
        .trim()
        .eq_ignore_ascii_case(required.trim())
    {
        return Ok(());
    }
    Err(DispatchError::JobValidation(format!(
        "activity requires provider `{}` but {origin} resolved to crew `{}` on provider `{}`; \
         refusing to launch on another provider",
        required.trim(),
        crew.name,
        crew.assignment.provider,
    )))
}

/// The dispatch error for an activity crew `context` could not resolve.
///
/// An inspection-crew refusal stays typed across this boundary as
/// [`DispatchError::InspectionCrewUnavailable`], so its step records the
/// `inspection_crew_unavailable` code; every other failure is a plain
/// [`DispatchError::JobValidation`]. Both display `context: error`.
fn crew_unresolved(context: impl std::fmt::Display, error: OrbitError) -> DispatchError {
    let message = format!("{context}: {error}");
    match error {
        OrbitError::InspectionCrewUnavailable(_) => {
            DispatchError::InspectionCrewUnavailable(message)
        }
        _ => DispatchError::JobValidation(message),
    }
}

pub(super) fn resolved_crew_model(
    runtime: &Stored,
    run_id: &str,
) -> Result<Option<String>, OrbitError> {
    Ok(get_job_run_backend(runtime, run_id)?
        .and_then(|run| run.crew_model)
        .and_then(|model| {
            let model = model.trim();
            (!model.is_empty()).then(|| model.to_string())
        }))
}
