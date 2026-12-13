//! Owner-issued run bindings on the owner side: issue one at an authorized
//! dispatch, and re-validate it for each call a bound run makes to the
//! binding's plugin (design `docs/design/plugins/2_design.md` §4.2, "Run
//! bindings").
//!
//! Orbit interprets no office semantics. It resolves the binding's opaque
//! strings and revision from the owner's global config, records the issued
//! binding beside the run in the run's insert transaction, and delivers it as
//! `context.binding` only to calls of the binding's own plugin namespace that
//! reach it through an authenticated path: a dispatcher's `plugin.tool_call`
//! step or a run broker's nested call, both of which carry a host-attested
//! [`ActivityBinding`]. A call it can no longer admit is refused with
//! [`OrbitError::RunBindingRefused`]; it never proceeds unbound.

use chrono::{DateTime, Utc};
use orbit_common::governance::authorization::{CallerCapabilities, CallerEnvelope};
use orbit_common::{OrbitError, RunBindingRefusalCode};
use orbit_config::RunBindings;
use orbit_runtime::Run;
use orbit_tools::ActivityBinding;
use orbit_types::tool::McpCapability;
use orbit_types::workflow::{
    JobRunTrigger, JobRunTriggerKind, RUN_BINDING_INPUT_KEY, RunBinding, RunBindingDefinition,
    RunBindingDispatcher, RunBindingState,
};
use serde_json::Value;

/// A run's binding and whether it still admits its plugin's calls, as
/// `orbit run show` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunBindingView {
    /// The record the run was issued.
    pub binding: RunBinding,
    /// Its state against the owner config and the clock now.
    pub state: RunBindingState,
}

impl RunBindingView {
    /// The `binding` object of `orbit run show --json`: the record plus its
    /// `state`.
    pub fn to_json(&self) -> Value {
        let mut value = serde_json::to_value(&self.binding).unwrap_or(Value::Null);
        if let Some(fields) = value.as_object_mut() {
            fields.insert(
                "state".to_string(),
                Value::String(self.state.as_str().to_string()),
            );
        }
        value
    }
}

/// Refuse `orbit run job --binding` unless the native operator runs it: a
/// command-line caller whose process declares no agent and holds operator
/// capability. An agent's nested `orbit`, an MCP session and the dashboard
/// are refused.
pub(crate) fn require_operator_dispatch(core: &crate::Core) -> Result<(), OrbitError> {
    let process = CallerEnvelope::from_process_env(
        core.runtime().base().env(),
        &orbit_types::tool::ToolSessionContext::default(),
    );
    let operator = core.caller() == crate::app::exec::Caller::CommandLine
        && !process.agent_declared
        && CallerCapabilities::resolve(&process)
            .grants()
            .contains(&McpCapability::Operator);
    if operator {
        Ok(())
    } else {
        Err(unauthorized(
            "only the operator's own terminal may start a run with --binding",
        ))
    }
}

/// The owner's declared bindings, read from the global config alone.
fn owner_run_bindings(rt: &Run) -> Result<RunBindings, OrbitError> {
    orbit_config::load_run_bindings(&rt.base().global_root())
}

/// Resolve and authorize the binding a submission asks for, removing the
/// [`RUN_BINDING_INPUT_KEY`] from `input` so it is never stored or inherited.
///
/// `operator_binding` is the operator's `orbit run job --binding`, whose
/// command already required the native operator. A binding in job input is
/// admitted only from a routine's run or a parent job's child dispatch the
/// owner config names; every other surface, and a `binding` in input beside
/// the operator flag, is refused.
pub(crate) fn admit_submission_binding(
    rt: &Run,
    input: &mut Value,
    operator_binding: Option<&str>,
    trigger: &JobRunTrigger,
    parent_run_id: Option<&str>,
) -> Result<Option<RunBinding>, OrbitError> {
    let requested = input
        .as_object_mut()
        .and_then(|fields| fields.remove(RUN_BINDING_INPUT_KEY));
    let (id, dispatcher) = match (operator_binding, requested) {
        (None, None) => return Ok(None),
        (Some(_), Some(_)) => {
            return Err(unauthorized(
                "a run binding is named once: pass `--binding` or a routine's `binding` input, \
                 not both",
            ));
        }
        (Some(id), None) => (id.to_string(), RunBindingDispatcher::Operator),
        (None, Some(requested)) => {
            let id = requested
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| unauthorized("job input `binding` must name a run binding"))?
                .to_string();
            let dispatcher = input_dispatcher(rt, trigger, parent_run_id)?;
            (id, dispatcher)
        }
    };
    let workspace = rt.base().workspace_id()?;
    let binding = issue(
        &owner_run_bindings(rt)?,
        &id,
        &dispatcher,
        &workspace,
        Utc::now(),
    )?;
    if let Some(tools) = &binding.tools {
        if rt.base().replica_owner_machine().is_some() || rt.base().role().is_worker() {
            return Err(unauthorized("only the workspace owner issues scoped runs"));
        }
        for tool in tools {
            let registered = orbit_types::tool::tool_family_action(tool)
                .map_or(tool.as_str(), |(family, _)| family.name);
            if !rt.host().tool_registry().has(registered) {
                return Err(unauthorized("the run binding names an unregistered tool"));
            }
        }
    }
    Ok(Some(binding))
}

/// Who dispatched a submission whose job input names a binding: the routine
/// that fired it, or the job of the parent run that dispatched it.
fn input_dispatcher(
    rt: &Run,
    trigger: &JobRunTrigger,
    parent_run_id: Option<&str>,
) -> Result<RunBindingDispatcher, OrbitError> {
    match (trigger.kind, parent_run_id) {
        (_, Some(parent_run_id)) => {
            let parent = rt
                .stored()
                .stores()
                .jobs()
                .get_job_run(parent_run_id)?
                .ok_or_else(|| {
                    unauthorized(format!(
                        "the parent run '{parent_run_id}' of this child dispatch is not recorded"
                    ))
                })?;
            Ok(RunBindingDispatcher::Job(parent.job_id))
        }
        (JobRunTriggerKind::Routine, None) => trigger
            .routine
            .as_deref()
            .map(str::trim)
            .filter(|routine| !routine.is_empty())
            .map(|routine| RunBindingDispatcher::Routine(routine.to_string()))
            .ok_or_else(|| unauthorized("the routine that fired this run is not recorded")),
        _ => Err(unauthorized(format!(
            "a {} submission cannot issue a run binding; the operator issues one with \
             `orbit run job --binding`, and a routine or parent job through its `binding` input \
             when the owner config names it",
            trigger.kind
        ))),
    }
}

/// Issue `id` to a run `dispatcher` starts in `workspace` at `now`.
fn issue(
    bindings: &RunBindings,
    id: &str,
    dispatcher: &RunBindingDispatcher,
    workspace: &str,
    now: DateTime<Utc>,
) -> Result<RunBinding, OrbitError> {
    let definition = bindings.resolve(id)?;
    if !definition.admits(dispatcher) {
        return Err(unauthorized(format!(
            "run binding '{id}' may not be issued by {dispatcher}"
        )));
    }
    if definition.declaration().workspace != workspace {
        return Err(OrbitError::run_binding_refused(
            RunBindingRefusalCode::WorkspaceMismatch,
            format!(
                "run binding '{id}' is declared for workspace '{}', not '{workspace}'",
                definition.declaration().workspace
            ),
        ));
    }
    Ok(definition.issue(now))
}

/// The binding a plugin call of `plugin` receives, re-validated now.
///
/// Only a host-attested [`ActivityBinding`] names the run: an interactive
/// call, or one whose run identity came from the environment, has none and
/// receives `None`. So does an unbound run, and a call to any plugin but the
/// binding's own. A bound run's call to its binding's plugin returns the
/// record, or a typed refusal when the run ended or the binding expired,
/// changed or went missing.
pub(crate) fn plugin_call_binding(
    rt: &Run,
    activity: Option<&ActivityBinding>,
    plugin: Option<&str>,
    operation: &str,
    audit: impl FnOnce(orbit_types::workflow::PluginCallBinding),
) -> Result<Option<(RunBinding, orbit_types::workflow::RoleSnapshot)>, OrbitError> {
    let Some(activity) = activity else {
        return Ok(None);
    };
    let jobs = rt.stored().stores().jobs();
    let Some(binding) = jobs.get_run_binding(&activity.job_run_id)? else {
        return Ok(None);
    };
    let intended = Some(binding.plugin.as_str()) == plugin;
    if binding.tools.is_none() && !intended {
        return Ok(None);
    }
    audit(binding.audit());
    let run_live = jobs
        .get_job_run_state(&activity.job_run_id)?
        .is_some_and(|state| !state.is_terminal());
    let bindings = owner_run_bindings(rt)?;
    let current = bindings.current(&binding.id).cloned();
    let binding = admit_plugin_call(binding, current.as_ref(), run_live, Utc::now())?;
    let current = current.ok_or_else(|| unauthorized("run binding lost its role"))?;
    if current.declaration().tools != binding.tools
        || rt.base().replica_owner_machine().is_some()
        || rt.base().role().is_worker()
    {
        return Err(unauthorized(
            "bound tools must execute on their issuing owner",
        ));
    }
    if let Some(tools) = &binding.tools {
        if binding.actor.is_none() {
            return Err(unauthorized("scoped calls require a resolved run actor"));
        }
        if !orbit_types::workflow::tool_allowed(operation, tools) {
            return Err(unauthorized("the run binding does not allow this tool"));
        }
    }
    Ok(intended.then(|| (binding, current.snapshot().clone())))
}

/// Decide a bound run's call to its binding's plugin: the record when it
/// still admits calls, else the typed refusal its state names.
fn admit_plugin_call(
    binding: RunBinding,
    current: Option<&RunBindingDefinition>,
    run_live: bool,
    now: DateTime<Utc>,
) -> Result<RunBinding, OrbitError> {
    let (code, reason) = match binding.state(current, run_live, now) {
        RunBindingState::Active => return Ok(binding),
        RunBindingState::Expired => (RunBindingRefusalCode::Expired, "expired"),
        RunBindingState::RevisionChanged => (
            RunBindingRefusalCode::RevisionChanged,
            "changed in the owner config since the run was issued it",
        ),
        RunBindingState::Missing => (
            RunBindingRefusalCode::Missing,
            "is no longer declared, or its role definition is gone",
        ),
        RunBindingState::RunEnded => (
            RunBindingRefusalCode::RunEnded,
            "belongs to a run that has ended",
        ),
    };
    Err(OrbitError::run_binding_refused(
        code,
        format!(
            "run binding '{}' {reason}; the call to plugin '{}' was refused",
            binding.id, binding.plugin
        ),
    ))
}

/// The binding `run` was issued and its state now, for `orbit run show`.
pub fn run_binding_view(
    rt: &Run,
    run: &orbit_types::workflow::JobRun,
) -> Result<Option<RunBindingView>, OrbitError> {
    let Some(binding) = rt.stored().stores().jobs().get_run_binding(&run.run_id)? else {
        return Ok(None);
    };
    let bindings = owner_run_bindings(rt)?;
    let state = binding.state(
        bindings.current(&binding.id),
        !run.state.is_terminal(),
        Utc::now(),
    );
    Ok(Some(RunBindingView { binding, state }))
}

fn unauthorized(message: impl Into<String>) -> OrbitError {
    OrbitError::run_binding_refused(RunBindingRefusalCode::DispatchUnauthorized, message)
}
