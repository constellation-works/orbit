//! The task verbs' handler table for a call the generic tool entry admitted.

use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_types::task::TaskStatus;
use serde_json::Value;
use std::str::FromStr;

use super::lifecycle::{block_triage, delete, lint, reject};
use super::listing::{eligible, list};
use super::pilot::PilotRequestMode;
use super::show::show;
use super::write::TaskWriteOutput;
use super::{TaskJobPort, TaskReviewPort, ToolCall};
use crate::OrbitRuntime;
use crate::adapter::tool_host::json::serialize_error;
use crate::app::port::{TaskJob, TaskReview};
use crate::app::task;
use crate::unit::landing;

/// Run one migrated task verb. A write also answers the id it persisted, for
/// the redaction audit. A resident action key comes from the authenticated
/// broker and records that the live cycle held the right this write needs.
pub(super) fn dispatch(
    runtime: &OrbitRuntime,
    call: ToolCall<'_>,
    verb: TaskVerb,
    input: Value,
) -> Result<(Value, Option<String>), OrbitError> {
    // The attachment surface has already authenticated/prepared its path-free
    // payload. Its public source_path parameter is no longer present here.
    if verb == TaskVerb::ArtifactPut {
        let output = super::write::artifact_put(runtime, call.caller, &input, call.operator)?;
        return Ok((output.response, Some(output.persisted_id)));
    }
    // Re-wraps the input the tool entry already parsed; see `parse_input`.
    let input = verb.spec().parse_input(input)?;
    let resident_cycle_admitted = call.resident_action_key.is_some();
    // A managed agent's declared context, read once for the verbs that refuse it.
    let managed_agent = orbit_common::governance::authorization::agent_context_declared(
        runtime.execution_env_policy().process_env(),
    );
    let read = |value: Result<Value, OrbitError>| value.map(|value| (value, None));
    let written = |output: Result<TaskWriteOutput, OrbitError>| {
        output.map(|output| (output.response, Some(output.persisted_id)))
    };
    let job = TaskJob(runtime);
    let review = TaskReview(runtime);
    match verb {
        TaskVerb::Add => written(super::write::add(runtime, call.caller, input.as_value())),
        TaskVerb::Update => written(super::write::update(
            runtime,
            call.caller,
            input.as_value(),
            call.operator,
            call.resident_ticket,
        )),
        TaskVerb::ArtifactPut => Err(OrbitError::Execution(
            "artifact preparation dispatch invariant violated".into(),
        )),
        TaskVerb::ArtifactGet => read(super::read::artifact_get(
            runtime,
            call.caller.session_context,
            &input,
        )),
        TaskVerb::LocksList => read(crate::runtime::stored::locks::list(runtime)),
        TaskVerb::LocksReserve => read(job.reserve_task_locks(
            input.into_value(),
            call.caller.agent,
            call.caller.model,
            call.caller.reservation_owner,
        )),
        TaskVerb::LocksRelease => read(crate::runtime::stored::locks::release(
            runtime,
            input.into_value(),
            call.caller.agent,
            call.caller.model,
        )),
        TaskVerb::List => read(list(runtime, &input)),
        TaskVerb::Eligible => read(eligible(runtime, &input)),
        TaskVerb::Show => read(show(runtime, &input)),
        TaskVerb::Lint => read(lint(runtime, &input)),
        TaskVerb::ReviewReset => reviewed(review.reset_review(input.as_value())),
        TaskVerb::Repilot => {
            if !resident_cycle_admitted {
                runtime
                    .admit_operator_operation("orbit.task.repilot", call.caller.session_context)?;
            }
            let id = input.required_string("id")?;
            let trigger = if call.caller.session_context.transport.is_some() {
                orbit_types::workflow::JobRunTrigger::mcp()
            } else {
                orbit_types::workflow::JobRunTrigger::cli()
            };
            let full = input
                .as_value()
                .get("full")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let force = input
                .as_value()
                .get("force")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let submission = job
                .request_explicit_task_pilot(
                    &id,
                    call.caller.agent.as_deref(),
                    trigger,
                    PilotRequestMode { full, force },
                )
                .map_err(OrbitError::from)?;
            Ok((
                serde_json::to_value(submission)
                    .map_err(serialize_error("serialize pilot submission"))?,
                Some(id),
            ))
        }
        TaskVerb::Requeue => {
            // The tool chokepoint admits only an operator or a resident cycle;
            // any other managed agent is refused here as well, including an
            // accidentally elevated run.
            if !resident_cycle_admitted && managed_agent {
                return Err(OrbitError::CapabilityDenied(
                    "managed agents cannot requeue blocked tasks".into(),
                ));
            }
            if resident_cycle_admitted
                && input
                    .as_value()
                    .get("discard_candidate")
                    .and_then(Value::as_bool)
                    == Some(true)
            {
                return Err(OrbitError::CapabilityDenied(
                    "resident requeues cannot set `discard_candidate`".into(),
                ));
            }
            let id = input.required_string("id")?;
            let reason = input.required_string("reason")?;
            let discard = input
                .as_value()
                .get("discard_candidate")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let response = if resident_cycle_admitted {
                // The trusted identity of the cycle's run, never the host's
                // process actor, which may resolve to a person.
                let family = orbit_types::identity::require_canonical_agent_family(
                    call.caller.agent.as_deref(),
                    call.caller.model.as_deref(),
                )?
                .ok_or_else(|| {
                    OrbitError::CapabilityDenied(
                        "a resident requeue needs the cycle run's agent identity".into(),
                    )
                })?;
                task::requeue_blocked_task_as_resident(runtime, &id, &reason, discard, &family)?
            } else {
                task::requeue_blocked_task(runtime, &id, &reason, discard)?
            };
            Ok((response, Some(id)))
        }
        TaskVerb::ResumeDelivery => {
            job.resume_delivery(call.caller, &input, call.resident_action_key, managed_agent)
        }
        TaskVerb::BlockTriage => block_triage(runtime, call.caller, &input),
        TaskVerb::ReconcileReview => {
            reviewed(review.reconcile_review(call.caller.session_context, input.as_value()))
        }
        TaskVerb::RetryHandoff => {
            if orbit_common::governance::authorization::agent_context_declared(
                runtime.execution_env_policy().process_env(),
            ) {
                return Err(OrbitError::CapabilityDenied(
                    "managed agents cannot retry owner handoffs".into(),
                ));
            }
            let authority = runtime.admit_operator_operation(
                "orbit.task.retry_handoff",
                call.caller.session_context,
            )?;
            let actor = authority
                .remote_caller_machine_id
                .map_or_else(|| runtime.actor().resolve_write_label(None, None), Ok)?;
            let workspace = input.required_string("workspace")?;
            let owner = runtime.workspace_id()?;
            // The host adapter has selected the runtime. Direct runtime tool
            // callers must also explicitly name this partition or checkout.
            if workspace != owner
                && std::path::Path::new(&workspace)
                    .canonicalize()
                    .ok()
                    .as_deref()
                    != Some(runtime.paths().repo_root.as_path())
            {
                return Err(OrbitError::CapabilityDenied(
                    "retry must name this owner workspace explicitly".into(),
                ));
            }
            let mut request = input.into_value();
            if let Some(object) = request.as_object_mut() {
                object.remove("workspace");
            }
            let request = serde_json::from_value(request).map_err(|error| {
                OrbitError::InvalidInput(format!("invalid retry request: {error}"))
            })?;
            let dispatch = landing::retry_handoff_as_operator(runtime, &owner, &request, &actor)?;
            let response = serde_json::to_value(&dispatch)
                .map_err(serialize_error("serialize landing retry"))?;
            Ok((response, Some(dispatch.task_id)))
        }
        TaskVerb::RecoverClaim => review.recover_claim(call, &input),
        TaskVerb::RevokeHandoff => review.revoke_handoff(call.caller, &input),
        TaskVerb::Reject => written(reject(
            runtime,
            &input,
            call.caller.agent,
            call.caller.model,
        )),
        TaskVerb::Delete => read(delete(runtime, &input)),
    }
}

/// A review verb's answer, and the task it names, for the redaction audit.
fn reviewed(value: Result<Value, OrbitError>) -> Result<(Value, Option<String>), OrbitError> {
    let value = value?;
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    Ok((value, id))
}

pub(crate) fn parse_task_status(field: &str, raw: &str) -> Result<TaskStatus, OrbitError> {
    TaskStatus::from_str(raw)
        .map_err(|error| OrbitError::InvalidInput(format!("`{field}` {error}")))
}
