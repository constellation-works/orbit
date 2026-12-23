use orbit_common::OrbitError;
use orbit_common::protocol::tool_input::{
    optional_string, reject_unknown_tool_fields, required_string,
};
use orbit_tools::{OrbitBuiltinAction, ReservationOwnerContext};
use orbit_types::identity::normalize_optional_attribution_label;
use orbit_types::workflow::{JobRunTrigger, RESIDENT_CYCLE_JOB, is_drain_job};
use serde_json::{Value, json};

use super::fields::{
    parse_optional_poll_interval_seconds, parse_optional_timeout_seconds, parse_string_array_field,
    require_object_field,
};
use super::{Command, Operation};
use crate::app::run::normalize_pipeline_wait_poll_interval;
use crate::app::run::normalize_pipeline_wait_timeout;
use crate::app::run::submit_catalog_job_run_with_priority;
use crate::app::run::submit_child_pipeline_run;
use crate::app::run::wait_pipeline_runs;
use crate::app::run::{
    ChildPipelineAdmission, ChildSubmission, JobCatalogEntry, JobRunCancelOptions,
    JobRunCancelRequest, JobRunCancelResultProfile, PipelineSubmissionProfile,
};
use crate::app::tool_fields::{parse_task_priority, serialize_error};
use crate::runtime::Host;
use crate::runtime::Run;

impl<'a> Command<'a, Value> {
    pub(crate) fn pipeline_invoke(
        input: Value,
        agent: Option<String>,
        model: Option<String>,
        reservation_owner: Option<ReservationOwnerContext>,
        trigger: JobRunTrigger,
    ) -> Self {
        Self::new(Operation::command("pipeline", "invoke"), move |core| {
            invoke(core.run()?, input, agent, model, reservation_owner, trigger)
        })
    }
}

impl<'a> Command<'a, Value> {
    pub(crate) fn pipeline_wait(
        input: Value,
        agent: Option<String>,
        model: Option<String>,
    ) -> Self {
        Self::new(Operation::command("pipeline", "wait"), move |core| {
            let runtime = core.run()?;
            reject_unknown_tool_fields(
                &input,
                &[
                    "run_ids",
                    "timeout_seconds",
                    "poll_interval_seconds",
                    "model",
                ],
            )?;
            let run_ids = parse_string_array_field(&input, "run_ids")?;
            let timeout_seconds =
                normalize_pipeline_wait_timeout(parse_optional_timeout_seconds(&input)?)?;
            let poll_interval_seconds = normalize_pipeline_wait_poll_interval(
                parse_optional_poll_interval_seconds(&input)?,
            );
            // Inside an agent's run the host owns run state: it makes every
            // status check, and this process only sleeps between them.
            #[cfg(unix)]
            if let Some(socket) = runtime.base().env().orbit_plugin_broker() {
                return serde_json::to_value(super::pipeline::wait_pipeline_runs_through_broker(
                    runtime,
                    std::path::Path::new(socket),
                    &run_ids,
                    timeout_seconds,
                    poll_interval_seconds,
                )?)
                .map_err(serialize_error("serialize pipeline wait"));
            }
            let actor = Some(
                normalize_optional_attribution_label(
                    model.as_deref().or(agent.as_deref()),
                    model.as_deref(),
                )
                .unwrap_or_else(|| runtime.base().actor_label().to_string()),
            )
            .filter(|value| !value.trim().is_empty());
            serde_json::to_value(wait_pipeline_runs(
                runtime,
                &run_ids,
                timeout_seconds,
                poll_interval_seconds,
                actor.as_deref(),
            )?)
            .map_err(serialize_error("serialize pipeline wait"))
        })
    }

    pub(crate) fn resident_catalog_invoke_default(
        input: Value,
        actor: Option<String>,
        trigger: JobRunTrigger,
    ) -> Self {
        Self::new(Operation::command("pipeline", "invoke"), move |core| {
            let job_name = required_string(&input, &["job_name"], "job_name")?;
            let result = super::submit_pipeline_run_with_trigger(
                core.run()?,
                &job_name,
                json!({}),
                None,
                actor.as_deref(),
                trigger,
            )?;
            Ok(Value::Object(
                result.receipt(PipelineSubmissionProfile::Tool).fields(),
            ))
        })
    }

    pub(crate) fn pipeline_cancel(input: Value, actor: Option<String>) -> Self {
        Self::new(Operation::command("pipeline", "cancel"), move |core| {
            let run_id = confirmed_cancel_run_id(&input)?;
            let runtime = core.run()?;
            let result = JobRunCancelRequest::new(JobRunCancelOptions::default())?.run(
                runtime,
                &run_id,
                actor
                    .as_deref()
                    .unwrap_or_else(|| runtime.base().actor_label()),
                "orbit.pipeline.cancel",
            )?;
            Ok(result.to_json(JobRunCancelResultProfile::Http))
        })
    }
}

/// Validate a jobs-right call against the actual target before the cycle
/// ledgers an action. A resident's rights cover the workspaces this host owns,
/// so both calls are refused in a replica checkout.
pub(crate) fn validate_resident_job_call(
    runtime: &Host,
    tool: &str,
    input: &Value,
) -> Result<(), OrbitError> {
    if tool == OrbitBuiltinAction::PipelineCancel.tool_name() {
        let run_id = confirmed_cancel_run_id(input)?;
        let run = super::show_job_run_observed(runtime.stored(), &run_id)?;
        require_resident_job(&run.job_id)?;
    } else {
        validate_resident_invoke(runtime, input)?;
    }
    runtime.stored().ensure_coordination_task_write_permitted()
}

fn validate_resident_invoke(runtime: &Host, input: &Value) -> Result<(), OrbitError> {
    let job_name = required_string(input, &["job_name"], "job_name")?;
    require_resident_job(&job_name)?;
    match input.get("default_input") {
        Some(Value::Bool(true)) => {
            reject_unknown_tool_fields(
                input,
                &["job_name", "default_input", "workspace", "model"],
            )?;
            required_string(input, &["workspace"], "workspace")?;
        }
        None | Some(Value::Bool(false)) => {
            reject_unknown_tool_fields(
                input,
                &[
                    "job_name",
                    "input",
                    "default_input",
                    "workspace",
                    "priority",
                    "model",
                ],
            )?;
            require_object_field(input, "input")?;
            if let Some(priority) = optional_string(input, "priority")? {
                parse_task_priority("priority", &priority)?;
            }
        }
        Some(_) => {
            return Err(OrbitError::InvalidInput(
                "default_input must be a boolean".into(),
            ));
        }
    }
    let (path, spec) = super::load_v2_job_asset_by_name(runtime, &job_name)?;
    let job = JobCatalogEntry {
        job_id: job_name,
        path,
        spec,
    };
    if !job.supports_no_input_submission() {
        return Err(OrbitError::PolicyDenied(format!(
            "resident_tool_refused: job '{}' requires its own admission route",
            job.job_id
        )));
    }
    Ok(())
}

fn require_resident_job(job: &str) -> Result<(), OrbitError> {
    if job == RESIDENT_CYCLE_JOB || is_drain_job(job) {
        return Err(OrbitError::PolicyDenied(format!(
            "resident_tool_refused: a resident cycle may not invoke or cancel '{job}'"
        )));
    }
    Ok(())
}

fn confirmed_cancel_run_id(input: &Value) -> Result<String, OrbitError> {
    reject_unknown_tool_fields(input, &["run_id", "confirm", "workspace", "model"])?;
    if input["confirm"] != true {
        return Err(OrbitError::InvalidInput(
            "set confirm to true to cancel the run".into(),
        ));
    }
    required_string(input, &["run_id"], "run_id")
}

fn invoke(
    runtime: &Run,
    input: Value,
    agent: Option<String>,
    model: Option<String>,
    reservation_owner: Option<ReservationOwnerContext>,
    trigger: JobRunTrigger,
) -> Result<Value, OrbitError> {
    let job_name = required_string(&input, &["job_name"], "job_name")?;
    let payload = require_object_field(&input, "input")?.clone();
    let priority = optional_string(&input, "priority")?
        .map(|value| parse_task_priority("priority", &value))
        .transpose()?
        .map(|value| value.to_string());
    let actor = Some(
        normalize_optional_attribution_label(
            model.as_deref().or(agent.as_deref()),
            model.as_deref(),
        )
        .unwrap_or_else(|| runtime.base().actor_label().to_string()),
    )
    .filter(|value| !value.trim().is_empty());
    let result = match child_admission(reservation_owner) {
        Some(admission) => submit_child_pipeline_run(
            runtime,
            &job_name,
            payload,
            priority.as_deref(),
            actor.as_deref(),
            &admission,
        )?,
        None => ChildSubmission::Submitted(submit_catalog_job_run_with_priority(
            runtime,
            &job_name,
            payload,
            priority.as_deref(),
            actor.as_deref(),
            trigger,
        )?),
    };
    match result {
        ChildSubmission::Submitted(result) | ChildSubmission::Resolved(result) => Ok(
            Value::Object(result.receipt(PipelineSubmissionProfile::Tool).fields()),
        ),
        ChildSubmission::Skipped(reason) => Ok(serde_json::json!({
            "skipped": true,
            "reason": reason,
            "job_name": job_name,
        })),
    }
}

fn child_admission(
    reservation_owner: Option<ReservationOwnerContext>,
) -> Option<ChildPipelineAdmission> {
    let owner = reservation_owner?;
    let admission = owner.owner_metadata.as_ref()?.child_admission()?;
    Some(ChildPipelineAdmission {
        parent_run_id: owner.owner_run_id,
        parent_step_id: admission.parent_step_id.clone(),
        action: admission.action.clone(),
        blocking: admission.blocking,
    })
}

/// The host's answer to one status check of a wait whose loop runs in a
/// sandboxed caller: `{"settled": false}`, or `{"settled": true, "result": …}`
/// with the wait's answer. `actor` is the run's identity, never the caller's.
/// The whole request is checked before anything is written. The first check
/// writes the wait's `pipeline.wait.started` record, and a settled one its
/// `pipeline.wait.finished` record; the answer comes from the stored run
/// state. While an awaited run is unsettled, `finalize_stale` is handed each
/// run a stale-run pass would finalize, for the host to settle as its own
/// maintenance; what it does changes nothing about this check but the state
/// the answer reads.
pub(crate) fn answer_pipeline_wait_check(
    runtime: &Run,
    input: &Value,
    actor: Option<&str>,
    mut finalize_stale: impl FnMut(&str),
) -> Result<Value, OrbitError> {
    reject_unknown_tool_fields(
        input,
        &["run_ids", "timeout_seconds", "first", "deadline_passed"],
    )?;
    let run_ids = parse_string_array_field(input, "run_ids")?;
    let timeout_seconds = normalize_pipeline_wait_timeout(parse_optional_timeout_seconds(input)?)?;
    let flag = |name: &str| match input.get(name) {
        None => Ok(false),
        Some(value) => value
            .as_bool()
            .ok_or_else(|| OrbitError::InvalidInput(format!("`{name}` must be a boolean"))),
    };
    let first = flag("first")?;
    let deadline_passed = flag("deadline_passed")?;
    let stored = runtime.stored();
    if first {
        super::pipeline::record_pipeline_wait_started(stored, actor, &run_ids, timeout_seconds)?;
    }
    if !super::pipeline::pipeline_wait_runs_settled(stored, &run_ids)? {
        for run_id in super::stale_job_run_candidates(stored)? {
            finalize_stale(&run_id);
        }
    }
    Ok(
        match super::pipeline::settle_pipeline_wait(stored, &run_ids, deadline_passed, actor)? {
            Some(readout) => json!({
                "settled": true,
                "result": super::pipeline::PipelineWaitResult::from(readout),
            }),
            None => json!({"settled": false}),
        },
    )
}
