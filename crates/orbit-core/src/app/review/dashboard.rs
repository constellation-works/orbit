//! The dashboard's governed owner handoff and claim recovery actions. Each
//! calls the existing runtime method under web task-write provenance and
//! classifies owner console refusals before returning.

use orbit_common::OrbitError;
use orbit_common::governance::authorization::{
    DASHBOARD_CLAIM_RECOVER, DASHBOARD_HANDOFF_APPROVE, DASHBOARD_HANDOFF_RETRY,
    DASHBOARD_HANDOFF_REVOKE, GovernedOperation,
};
use orbit_types::task::{TaskWriteProvenance, TaskWriteSurface};
use orbit_types::workflow::handoff::LandingRetryRequest;
use serde_json::{Value, json};

use super::{DashboardAction, DashboardWrite, DashboardWritten, ReviewLandingDispatchPort};
use crate::Core;
use crate::app::exec::{DashboardOrigin, DashboardRow, Operation};
use crate::app::port::ReviewLandingDispatch;
use crate::app::review::operator_input;
use crate::app::task::owner_approval;
use crate::app::task::with_task_write_provenance;

/// Actor recorded for a dashboard-authored owner decision. The dashboard is a
/// human surface, so approval is attributed to a human even when the server
/// process itself runs inside a managed run whose ambient identity is a model.
const OPERATOR_ACTOR: &str = "human";

enum PreparedWrite {
    OwnerDelivery(String, Value, bool, String, Option<String>),
    Approve {
        handoff_id: String,
        expected: super::ExpectedCandidate,
        held_pull_request: Option<Box<orbit_types::workflow::handoff::HeldPullRequest>>,
        request_id: String,
    },
    Retry {
        request: LandingRetryRequest,
    },
    Revoke {
        handoff_id: String,
        expected: super::ExpectedCandidate,
        reason: String,
        request_id: String,
    },
    Recover {
        claim_id: String,
        expected_phase: String,
        status: orbit_types::task::TaskStatus,
        reason: String,
        request_id: String,
    },
}

/// The governed operation one write requires and the audit row it declares.
pub(super) fn operation(origin: &DashboardOrigin, write: &DashboardWrite) -> Operation {
    let (governed, target, arguments, _) = prepare(write.clone());
    Operation::dashboard_read("review", "dashboard")
        .requires(governed)
        .dashboard_row(governed, target, arguments, origin.clone())
}

/// Run one admitted write.
pub(super) fn write(core: &Core, action: DashboardAction) -> Result<DashboardWritten, OrbitError> {
    let DashboardAction {
        write_caller,
        write,
    } = action;
    let (_, _, _, prepared) = prepare(write);
    let runtime = core.run()?;
    let outcome = with_task_write_provenance(
        TaskWriteProvenance::new(Some(TaskWriteSurface::Web), write_caller),
        || match prepared {
            PreparedWrite::OwnerDelivery(id, version, withdraw, key, reason) => {
                let key = operator_input::replay_key(&key)?;
                let reason = withdraw
                    .then(|| {
                        operator_input::reason(
                            reason.as_deref().unwrap_or_default(),
                            "Withdraw approval",
                        )
                    })
                    .transpose()?;
                owner_approval::decide(runtime, &id, version, &key, reason)
            }
            PreparedWrite::Approve {
                handoff_id,
                expected,
                held_pull_request,
                request_id,
            } => super::handoff::approve_dashboard_handoff(
                runtime,
                &handoff_id,
                &expected,
                OPERATOR_ACTOR,
                &format!("dashboard-approve:{handoff_id}:{request_id}"),
                held_pull_request,
            ),
            PreparedWrite::Retry { request } => ReviewLandingDispatch(runtime)
                .retry_handoff_as_operator(
                    &runtime.base().workspace_id()?,
                    &request,
                    OPERATOR_ACTOR,
                )
                .map(|(response, _)| response),
            PreparedWrite::Revoke {
                handoff_id,
                expected,
                reason,
                request_id,
            } => super::handoff::revoke_handoff_as_operator(
                runtime.host(),
                &handoff_id,
                &expected,
                OPERATOR_ACTOR,
                &reason,
                "dashboard-revoke",
                &request_id,
            ),
            PreparedWrite::Recover {
                claim_id,
                expected_phase,
                status,
                reason,
                request_id,
            } => super::handoff::recover_claim_as_operator(
                runtime,
                &claim_id,
                &expected_phase,
                status,
                OPERATOR_ACTOR,
                &reason,
                ("dashboard-recover", &request_id),
            ),
        },
    );
    Ok(match outcome {
        Ok(value) => DashboardWritten::Applied(value),
        Err(error) => match super::handoff::handoff_console_refusal(runtime.base(), &error) {
            Some(refusal) => DashboardWritten::Refused {
                refusal,
                message: error.to_string(),
            },
            None => DashboardWritten::Failed(error),
        },
    })
}

/// A refused or failed write is recorded as a failure carrying its message.
pub(super) fn row(
    result: Result<&DashboardWritten, &OrbitError>,
    arguments: Value,
) -> Option<DashboardRow> {
    let failure = match result {
        Ok(DashboardWritten::Applied(_)) => None,
        Ok(DashboardWritten::Refused { message, .. }) => Some(message.clone()),
        Ok(DashboardWritten::Failed(error)) | Err(error) => Some(error.to_string()),
    };
    Some(DashboardRow {
        failure,
        target: None,
        arguments,
    })
}

/// Normalize audit arguments before authorization so a denied or refused
/// request never persists an unbounded reason or an invalid replay key.
/// Invalid values are omitted from the audit projection; raw values still
/// reach the runtime method, which refuses them on the operator path.
fn prepare(write: DashboardWrite) -> (&'static GovernedOperation, String, Value, PreparedWrite) {
    match write {
        DashboardWrite::OwnerDelivery {
            task_id,
            version,
            reason,
            withdraw,
            request_id,
        } => (
            if withdraw {
                &DASHBOARD_HANDOFF_REVOKE
            } else {
                &DASHBOARD_HANDOFF_APPROVE
            },
            task_id.clone(),
            json!({"task_id":task_id,"withdraw":withdraw}),
            PreparedWrite::OwnerDelivery(task_id, version, withdraw, request_id, reason),
        ),
        DashboardWrite::ApproveHandoff {
            handoff_id,
            expected,
            held_pull_request,
            request_id,
        } => {
            let mut arguments = json!({
                "handoff_id": handoff_id,
                "candidate": expected.candidate_commit,
                "base": expected.base_commit,
            });
            if let Some(shown) = &held_pull_request {
                arguments["pull_request"] = json!(shown.number);
                arguments["held_attempt"] = json!(shown.attempt);
            }
            let target = handoff_id.clone();
            (
                &DASHBOARD_HANDOFF_APPROVE,
                target,
                arguments,
                PreparedWrite::Approve {
                    handoff_id,
                    held_pull_request,
                    expected,
                    request_id,
                },
            )
        }
        DashboardWrite::RetryHandoff {
            handoff_id,
            expected_candidate_commit,
            expected_base_commit,
            expected_latest_attempt,
            expected_latest_state,
            reason,
            request_key,
        } => {
            let audit_reason = operator_input::reason(&reason, "retrying a handoff").ok();
            let audit_key = operator_input::replay_key(&request_key).ok();
            let request = LandingRetryRequest {
                handoff_id: handoff_id.clone(),
                expected_candidate_commit,
                expected_base_commit,
                expected_latest_attempt,
                expected_latest_state,
                reason: audit_reason.clone().unwrap_or(reason),
                request_key: audit_key.clone().unwrap_or(request_key),
            };
            let mut arguments = json!(request);
            if let Some(object) = arguments.as_object_mut() {
                if audit_reason.is_none() {
                    object.remove("reason");
                }
                if audit_key.is_none() {
                    object.remove("request_key");
                }
            }
            (
                &DASHBOARD_HANDOFF_RETRY,
                handoff_id,
                arguments,
                PreparedWrite::Retry { request },
            )
        }
        DashboardWrite::RevokeHandoff {
            handoff_id,
            expected,
            reason,
            request_id,
        } => {
            let audit_reason =
                operator_input::reason(&reason, "revoking completion authority").ok();
            let audit_key = operator_input::replay_key(&request_id).ok();
            let reason = audit_reason.clone().unwrap_or(reason);
            let request_id = audit_key.unwrap_or(request_id);
            let mut arguments = json!({
                "handoff_id": handoff_id,
                "candidate": expected.candidate_commit,
                "base": expected.base_commit,
                "reason": reason,
            });
            if audit_reason.is_none()
                && let Some(object) = arguments.as_object_mut()
            {
                object.remove("reason");
            }
            let target = handoff_id.clone();
            (
                &DASHBOARD_HANDOFF_REVOKE,
                target,
                arguments,
                PreparedWrite::Revoke {
                    handoff_id,
                    expected,
                    reason,
                    request_id,
                },
            )
        }
        DashboardWrite::RecoverClaim {
            claim_id,
            expected_phase,
            status,
            status_label,
            reason,
            request_id,
        } => {
            let audit_reason = operator_input::reason(&reason, "claim recovery").ok();
            let audit_key = operator_input::replay_key(&request_id).ok();
            let reason = audit_reason.clone().unwrap_or(reason);
            let request_id = audit_key.unwrap_or(request_id);
            let mut arguments = json!({
                "claim_id": claim_id,
                "expected_phase": expected_phase,
                "status": status_label,
                "reason": reason,
            });
            if audit_reason.is_none()
                && let Some(object) = arguments.as_object_mut()
            {
                object.remove("reason");
            }
            let target = claim_id.clone();
            (
                &DASHBOARD_CLAIM_RECOVER,
                target,
                arguments,
                PreparedWrite::Recover {
                    claim_id,
                    expected_phase,
                    status,
                    reason,
                    request_id,
                },
            )
        }
    }
}
