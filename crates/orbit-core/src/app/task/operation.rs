//! The task verbs' handler table for a call the generic tool entry admitted.

use super::ToolCall;
use super::lifecycle::{block_triage, delete, lint, reject};
use super::listing::{eligible, list};
use super::show::show;
use super::write::TaskWriteOutput;
use crate::OrbitRuntime;
use crate::adapter::tool_host::input::parse_task_status;
use crate::adapter::tool_host::json::serialize_error;
use crate::app::review;
use crate::app::run::DeliveryRecoveryAuthority;
use crate::app::task;
use crate::unit::landing;
use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::TaskVerb;
use serde_json::Value;

/// Why a managed run cannot resume a delivery, and what can.
const RESUME_DELIVERY_REFUSAL: &str = concat!(
    "managed runs cannot resume deliveries; an operator runs ",
    "`orbit tool run orbit.task.resume_delivery`, or a resident cycle holding `recover` calls it",
);

/// Run one migrated task verb. A write also answers the id it persisted, for
/// the redaction audit. A resident action key comes from the authenticated
/// broker and records that the live cycle held the right this write needs.
pub(super) fn dispatch(
    runtime: &OrbitRuntime,
    call: ToolCall<'_>,
    verb: TaskVerb,
    input: Value,
) -> Result<(Value, Option<String>), OrbitError> {
    let ToolCall {
        caller,
        operator,
        resident_action_key,
        resident_ticket,
    } = call;
    // The attachment surface has already authenticated/prepared its path-free
    // payload. Its public source_path parameter is no longer present here.
    if verb == TaskVerb::ArtifactPut {
        let output = super::write::artifact_put(runtime, caller, &input, operator)?;
        return Ok((output.response, Some(output.persisted_id)));
    }
    // Re-wraps the input the tool entry already parsed; see `parse_input`.
    let input = verb.spec().parse_input(input)?;
    let resident_cycle_admitted = resident_action_key.is_some();
    // A managed agent's declared context, read once for the verbs that refuse it.
    let managed_agent = orbit_common::governance::authorization::agent_context_declared(
        runtime.execution_env_policy().process_env(),
    );
    let read = |value: Result<Value, OrbitError>| value.map(|value| (value, None));
    let written = |output: Result<TaskWriteOutput, OrbitError>| {
        output.map(|output| (output.response, Some(output.persisted_id)))
    };
    match verb {
        TaskVerb::Add => written(super::write::add(runtime, caller, input.as_value())),
        TaskVerb::Update => written(super::write::update(
            runtime,
            caller,
            input.as_value(),
            operator,
            resident_ticket,
        )),
        TaskVerb::ArtifactPut => Err(OrbitError::Execution(
            "artifact preparation dispatch invariant violated".into(),
        )),
        TaskVerb::ArtifactGet => read(super::read::artifact_get(
            runtime,
            caller.session_context,
            &input,
        )),
        TaskVerb::LocksList => read(crate::runtime::stored::locks::list(runtime)),
        TaskVerb::LocksReserve => read(crate::app::run::reserve_task_locks(
            runtime,
            input.into_value(),
            caller.agent,
            caller.model,
            caller.reservation_owner,
        )),
        TaskVerb::LocksRelease => read(crate::runtime::stored::locks::release(
            runtime,
            input.into_value(),
            caller.agent,
            caller.model,
        )),
        TaskVerb::List => read(list(runtime, &input)),
        TaskVerb::Eligible => read(eligible(runtime, &input)),
        TaskVerb::Show => read(show(runtime, &input)),
        TaskVerb::Lint => read(lint(runtime, &input)),
        TaskVerb::ReviewReset => {
            reviewed(crate::app::review::reset_review(runtime, input.as_value()))
        }
        TaskVerb::Repilot => {
            if !resident_cycle_admitted {
                runtime.admit_operator_operation("orbit.task.repilot", caller.session_context)?;
            }
            let id = input.required_string("id")?;
            let trigger = if caller.session_context.transport.is_some() {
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
            let submission = crate::app::run::submit_explicit_task_pilot_in_mode(
                runtime,
                &id,
                caller.agent.as_deref(),
                trigger,
                crate::app::run::PilotRequestMode { full, force },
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
                    caller.agent.as_deref(),
                    caller.model.as_deref(),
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
            let id = input.required_string("id")?;
            let run_id = input.required_string("run_id")?;
            let diagnosis = input.required_string("diagnosis")?;
            let response = if let Some(key) = resident_action_key {
                let actor = orbit_types::identity::require_canonical_agent_family(
                    caller.agent.as_deref(),
                    caller.model.as_deref(),
                )?
                .ok_or_else(|| {
                    OrbitError::CapabilityDenied(
                        "delivery recovery requires the cycle run's agent identity".into(),
                    )
                })?;
                crate::app::run::submit_delivery_recovery(
                    runtime,
                    &id,
                    &run_id,
                    &diagnosis,
                    DeliveryRecoveryAuthority::Resident {
                        action_key: key,
                        actor: &actor,
                    },
                )?
            } else {
                // Without a resident cycle only an operator holding the
                // override may resume; a managed run is refused even when
                // its session was elevated.
                if managed_agent {
                    return Err(OrbitError::CapabilityDenied(RESUME_DELIVERY_REFUSAL.into()));
                }
                let authority = runtime.admit_operator_operation(
                    "orbit.task.resume_delivery",
                    caller.session_context,
                )?;
                let actor = authority
                    .remote_caller_machine_id
                    .clone()
                    .map_or_else(|| runtime.actor().resolve_write_label(None, None), Ok)?;
                crate::app::run::submit_delivery_recovery(
                    runtime,
                    &id,
                    &run_id,
                    &diagnosis,
                    DeliveryRecoveryAuthority::Operator {
                        actor: &actor,
                        provenance: &authority.provenance.to_string(),
                    },
                )?
            };
            Ok((response, Some(id)))
        }
        TaskVerb::BlockTriage => block_triage(runtime, caller, &input),
        TaskVerb::ReconcileReview => {
            reviewed(crate::app::review::reconciliation::reconcile_review(
                runtime,
                caller.session_context,
                input.as_value(),
            ))
        }
        TaskVerb::RetryHandoff => {
            if orbit_common::governance::authorization::agent_context_declared(
                runtime.execution_env_policy().process_env(),
            ) {
                return Err(OrbitError::CapabilityDenied(
                    "managed agents cannot retry owner handoffs".into(),
                ));
            }
            let authority = runtime
                .admit_operator_operation("orbit.task.retry_handoff", caller.session_context)?;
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
        TaskVerb::RecoverClaim if resident_cycle_admitted => {
            // The cycle's guard admitted the `recover` right; core decides
            // whether the claim is abandoned enough for a resident.
            // The reason names the mandate and cycle, never the call's own
            // action key: a same-cycle retry must send the same reason to
            // replay its recorded receipt.
            let scope = resident_ticket
                .map(|ticket| ticket.cycle_scope())
                .ok_or_else(|| {
                    OrbitError::CapabilityDenied(
                        "a resident claim recovery needs the cycle's action ledger".into(),
                    )
                })?;
            let actor = orbit_types::identity::require_canonical_agent_family(
                caller.agent.as_deref(),
                caller.model.as_deref(),
            )?
            .ok_or_else(|| {
                OrbitError::CapabilityDenied(
                    "a resident claim recovery needs the cycle run's agent identity".into(),
                )
            })?;
            let claim_id = input.required_string("claim_id")?;
            let expected_phase = input.required_string("expected_phase")?;
            let status_raw = input.required_string("status")?;
            let status = parse_task_status("status", &status_raw)?;
            let reason = input.required_string("reason")?;
            let request_key = input.required_string("request_key")?;
            review::resident_recovery_target(status)?;
            runtime.ensure_coordination_task_write_permitted()?;
            let claim = review::current_claim(task::resolve_execution_claims(runtime)?, &claim_id)?;
            let host = review::ClaimingHostRun::of(
                &claim,
                runtime.automation_machine_identity(),
                |run_id| runtime.stores().jobs().get_job_run(run_id),
            )?;
            let liveness = review::abandoned_claim_evidence(&claim, host, chrono::Utc::now())?;
            // The liveness verdict holds for this snapshot only: the store
            // refuses the recovery if the claim recorded an event since.
            let mut response = review::recover_claim_as_operator(
                runtime,
                &claim_id,
                review::ObservedClaim::inspected(&expected_phase, &claim),
                status,
                &actor,
                &format!("{scope}: {}", reason.trim()),
                (review::RESIDENT_RECOVER_REPLAY_SCOPE, &request_key),
            )?;
            response["task_id"] = Value::from(claim.claim.task_id.clone());
            response["liveness"] = Value::from(liveness);
            Ok((response, Some(claim.claim.task_id)))
        }
        TaskVerb::RecoverClaim => {
            if orbit_common::governance::authorization::agent_context_declared(
                runtime.execution_env_policy().process_env(),
            ) {
                return Err(OrbitError::CapabilityDenied(
                    "managed agents cannot recover claims".into(),
                ));
            }
            let authority = runtime
                .admit_operator_operation("orbit.task.recover_claim", caller.session_context)?;
            let actor = authority
                .remote_caller_machine_id
                .map_or_else(|| runtime.actor().resolve_write_label(None, None), Ok)?;
            let claim_id = input.required_string("claim_id")?;
            let expected_phase = input.required_string("expected_phase")?;
            let status_raw = input.required_string("status")?;
            let status = parse_task_status("status", &status_raw)?;
            let reason = input.required_string("reason")?;
            let request_key = input.required_string("request_key")?;
            let response = crate::app::review::recover_claim_as_operator(
                runtime,
                &claim_id,
                &expected_phase,
                status,
                &actor,
                &reason,
                ("operator-recover", &request_key),
            )?;
            // The response names the claim, not its task; resolve the task for
            // the redaction audit from the claim console's task id if present.
            let persisted = response
                .get("task_id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or_else(|| Some(claim_id.clone()));
            Ok((response, persisted))
        }
        TaskVerb::RevokeHandoff => {
            if orbit_common::governance::authorization::agent_context_declared(
                runtime.execution_env_policy().process_env(),
            ) {
                return Err(OrbitError::CapabilityDenied(
                    "managed agents cannot revoke handoff authority".into(),
                ));
            }
            let authority = runtime
                .admit_operator_operation("orbit.task.revoke_handoff", caller.session_context)?;
            let actor = authority
                .remote_caller_machine_id
                .map_or_else(|| runtime.actor().resolve_write_label(None, None), Ok)?;
            let handoff_id = input.required_string("handoff_id")?;
            let expected = crate::app::review::ExpectedCandidate {
                candidate_commit: input.required_string("expected_candidate_commit")?,
                base_commit: input.required_string("expected_base_commit")?,
            };
            let reason = input.required_string("reason")?;
            let request_key = input.required_string("request_key")?;
            let response = crate::app::review::revoke_handoff_as_operator(
                runtime,
                &handoff_id,
                &expected,
                &actor,
                &reason,
                "operator-revoke",
                &request_key,
            )?;
            let persisted = response
                .get("claim_id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or_else(|| Some(handoff_id.clone()));
            Ok((response, persisted))
        }
        TaskVerb::Reject => written(reject(runtime, &input, caller.agent, caller.model)),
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
