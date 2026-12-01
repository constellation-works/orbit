//! The review app: distributed claim provenance, owner handoff actions and
//! operator consent for scoped applications.
//!
//! Neither noun is in the operation registry, so [`Command`] is written by
//! hand: the command line's `application` consent/rotate/revoke verbs, the
//! dashboard's read-only claim console and its governed owner handoff and
//! claim recovery actions.
//!
//! Independent review policy composed over the existing PR pipeline
//! [ORB-11333].
//!
//! Three concerns stay separate here, as they do for operation mode:
//!
//! - **Admission** captures the effective review policy once, in the run's
//!   immutable input, so a later preference edit cannot weaken a gate that
//!   is already active. Children inherit their parent's snapshot.
//! - **The gate** runs as two deterministic Core actions around a fresh
//!   reviewer invocation: `review_gate_admit` reserves the candidate's review,
//!   pins the candidate and hands the reviewer an immutable manifest;
//!   `review_gate_settle` turns the reviewer's report plus the repository
//!   state into an honest verdict, commits reviewer repairs under the
//!   reviewer's identity, and issues the certificate.
//! - **Coverage** is decided by `orbit-automation`'s shared rules over facts
//!   Core gathers: managed landings are classified after completion, and
//!   delivery observation feeds proven exclusions to the shared evaluator.
//!
//! Store persists ledgers, certificates and landings; Engine owns the Git
//! mechanics. The internal handoff seam records explicit operator completion
//! approval; it never merges or reads a verdict from a tag or timestamp.
//!
//! Tier: core. Names: task, run, automation.

mod admission;

mod automation_port;

mod candidate_size_port;

mod cargo_target;

mod coverage;

pub(crate) mod crew;

mod dashboard;

mod distributed_port;

pub(crate) mod evidence;

pub(crate) mod flaky;

mod fulfilment;

pub(crate) mod gate;

mod handoff;

mod landing;

mod landing_dispatch_port;

pub(crate) mod ledger;

mod projection;

pub(crate) mod reconciliation;

mod scenario_row;

mod switches;

mod task_port;

use std::path::PathBuf;

use orbit_common::OrbitError;
use orbit_types::task::TaskStatus;
use orbit_types::tool::ApplicationConsent;
use orbit_types::workflow::handoff::LandingAttemptState;
use serde_json::Value;

use super::exec::{self, App, DashboardOrigin, DashboardRow, Operation};
use crate::Core;
use crate::app::task;
pub use crate::application::operator_input::replay_key;

pub(crate) use admission::{
    JobPort, apply_security_state_review, delivery_requires_security_state_review,
    input_run_review_admission, local_route_before_landing_conflict,
    local_route_before_pr_conflict, local_route_run_option_refusal, run_review_admission,
    security_state_review_ready,
};
pub(crate) use automation_port::AutomationPort;
pub(crate) use candidate_size_port::ReviewCandidateSizePort;
pub(crate) use cargo_target::CargoOwners;
pub(crate) use crew::{
    draw_review_crew, pre_landing_review_crew_pool_members, review_crew_candidates,
};
pub(crate) use distributed_port::ReviewDistributedPort;
#[cfg(feature = "test-support")]
pub(crate) use fulfilment::test_support as fulfilment_test_support;
pub(crate) use fulfilment::{fulfil_review_evidence, fulfilment_artifact_paths};
pub(crate) use handoff::accept_task_handoff_outcome;
pub(crate) use landing::record_review_landing;
pub(crate) use landing_dispatch_port::ReviewLandingDispatchPort;
pub(crate) use projection::task_review_projection;
pub(crate) use scenario_row::unreconciled_scenario_deferrals;
pub(crate) use task_port::TaskPort;

#[cfg(not(feature = "test-support"))]
pub(crate) use admission::pull_review_request_refusal;
#[cfg(not(feature = "test-support"))]
pub(crate) use fulfilment::run_review_evidence_fulfilment_tick;
#[cfg(not(feature = "test-support"))]
pub(crate) use handoff::{
    ClaimingHostRun, ObservedClaim, RESIDENT_RECOVER_REPLAY_SCOPE, abandoned_claim_evidence,
    accepted_task_handoff, current_claim, recover_claim_as_operator,
    repair_missing_handoff_pr_refs, resident_recovery_target, revoke_handoff_as_operator,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use switches::{ReviewSwitches, review_switches, review_switches_view};

// Surface re-exports: what the dashboard names from this subject.
/// The owner handoff console [ORB-12516]: what an authorized owner surface
/// reads and the typed refusals it renders. Adapters above Core cannot reach
/// `orbit-store`, so these are the only shapes they need.
pub use handoff::{DistributedClaimState, ExpectedCandidate, HandoffConsoleRefusal};

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use admission::{pull_review_request_refusal, run_review_layer};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use fulfilment::{
    EVIDENCE_FULFILMENT_AUDIT, EvidenceFulfilmentTick, REVIEW_EVIDENCE_FULFILMENT_JOB,
    run_review_evidence_fulfilment_tick,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use handoff::{
    ClaimingHostRun, ObservedClaim, RESIDENT_RECOVER_REPLAY_SCOPE, abandoned_claim_evidence,
    accept_task_handoff, accepted_task_handoff, approve_handoff_as_operator, current_claim,
    distributed_claim_console, distributed_claim_console_filtered, landing_start_requests,
    recover_claim_as_operator, repair_missing_handoff_pr_refs, resident_recovery_target,
    revoke_handoff_as_operator,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use switches::{
    AfterLandingSwitch, BeforeLandingSwitch, BeforePrSwitch, ReviewSwitches, review_switches,
    review_switches_view,
};

/// Audit command name shared by every gate decision.
pub(crate) const REVIEW_AUDIT: &str = "review.gate";

/// The jobs whose submission captures a review admission: the delivery
/// family, so a leaf PR pipeline can inherit the `review.timing` its
/// coordinator captured, and the follower's pull drain, which declares its
/// captured value on every pull [ORB-13992].
///
/// A claimed leaf (`orbit_types::workflow::CLAIMED_DELIVERY_LEAF_JOBS`) is
/// never submitted: the pull store creates it with the admission its claim's
/// ship contract captured, so this host's settings never decide its review,
/// and a submission naming the reserved key for one is refused like any other
/// [ORB-13908].
pub(crate) const REVIEW_ADMITTED_JOBS: &[&str] = &[
    "workspace_auto_pipeline",
    "workspace_pull_pipeline",
    "task_auto_pipeline",
    "task_gate_pipeline",
    orbit_types::workflow::TASK_PR_PIPELINE_JOB,
    orbit_types::workflow::TASK_LOCAL_PIPELINE_JOB,
];

/// Longest resume chain followed back to its first run.
pub(crate) const MAX_RESUME_CHAIN: usize = 64;

/// What the review app can be asked to do.
pub enum Command {
    /// Approve a consent request file and provision a new private credential
    /// file, as `orbit application consent` does.
    ConsentApplication {
        /// JSON consent request path.
        input_file: PathBuf,
        /// New owner-only path receiving the credential once.
        credential_file: PathBuf,
    },
    /// Revoke an existing consent and provision a replacement credential, as
    /// `orbit application rotate` does.
    RotateApplication {
        /// Existing consent id to revoke.
        consent_id: String,
        /// JSON consent request path.
        input_file: PathBuf,
        /// New owner-only path receiving the credential once.
        credential_file: PathBuf,
    },
    /// Revoke an application consent and all callbacks minted from it, as
    /// `orbit application revoke` does.
    RevokeApplication {
        /// Consent id to revoke.
        consent_id: String,
    },
    /// Read-only owner claim provenance console for the dashboard.
    ClaimConsole {
        /// Optional task id filter.
        task_id: Option<String>,
        /// Lifecycle state filter.
        state: DistributedClaimState,
        /// Whether settled claims expand to full detail.
        detail: bool,
    },
    /// One governed owner handoff or claim action from an authenticated
    /// dashboard session.
    Dashboard(DashboardOrigin, DashboardAction),
}

/// One owner handoff or claim action sent from the dashboard, with its
/// optional forwarding operator session identity.
pub struct DashboardAction {
    /// Forwarding operator session identity, if any.
    pub write_caller: Option<String>,
    /// The handoff or claim mutation to run.
    pub write: DashboardWrite,
}

/// One owner handoff or claim mutation sent from the dashboard.
#[derive(Clone)]
pub enum DashboardWrite {
    /// Record completion authority for one exact candidate.
    ApproveHandoff {
        /// Handoff id to approve.
        handoff_id: String,
        /// Candidate and base commit the operator observed.
        expected: ExpectedCandidate,
        /// Normalized replay key for this approval decision.
        request_id: String,
    },
    /// Retry a stopped or uncertain authorized owner landing.
    RetryHandoff {
        /// Handoff id to retry.
        handoff_id: String,
        /// Candidate commit the operator observed.
        expected_candidate_commit: String,
        /// Base commit the operator observed.
        expected_base_commit: String,
        /// Latest attempt number the operator observed.
        expected_latest_attempt: u32,
        /// Latest attempt state the operator observed.
        expected_latest_state: LandingAttemptState,
        /// Raw operator reason, normalized before auditing and execution.
        reason: String,
        /// Raw replay key, normalized before auditing and execution.
        request_key: String,
    },
    /// Withdraw completion authority for one exact candidate.
    RevokeHandoff {
        /// Handoff id to revoke.
        handoff_id: String,
        /// Candidate and base commit the operator observed.
        expected: ExpectedCandidate,
        /// Raw operator reason, normalized before auditing and execution.
        reason: String,
        /// Raw replay key, normalized before auditing and execution.
        request_id: String,
    },
    /// Deliberately recover one execution claim and move its task.
    RecoverClaim {
        /// Claim id to recover.
        claim_id: String,
        /// Phase the operator observed.
        expected_phase: String,
        /// Parsed target task status.
        status: TaskStatus,
        /// Raw status label from the request, recorded on the audit row.
        status_label: String,
        /// Raw operator reason, normalized before auditing and execution.
        reason: String,
        /// Raw replay key, normalized before auditing and execution.
        request_id: String,
    },
}

/// Outcome of an admitted owner handoff or claim dashboard action.
pub enum DashboardWritten {
    /// The owner transaction succeeded and produced its JSON payload.
    Applied(Value),
    /// The owner refused the action with a typed console refusal.
    Refused {
        /// Why the owner refused the action.
        refusal: HandoffConsoleRefusal,
        /// The error message to surface verbatim.
        message: String,
    },
    /// The action failed without a typed console refusal.
    Failed(OrbitError),
}

/// What a review command produced.
pub enum Outcome {
    /// Application consent issued or rotated.
    ApplicationConsented(Box<ApplicationConsent>),
    /// Application consent revoked.
    ApplicationRevoked {
        /// The revoked consent id.
        consent_id: String,
    },
    /// Read-only owner claim console payload.
    ClaimConsole(Value),
    /// One dashboard owner action: what it did, or why the session was refused.
    Dashboard(DashboardWritten),
}

/// Why a review command failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A flow refused or failed the command.
    #[error(transparent)]
    Flow(#[from] OrbitError),
}

impl From<Error> for crate::Error {
    fn from(error: Error) -> Self {
        match error {
            Error::Flow(error) => error,
        }
    }
}

struct ReviewApp;

impl App for ReviewApp {
    type Command = Command;
    type Outcome = Outcome;
    type Error = Error;

    fn operation(command: &Command) -> Operation {
        // Consent verbs are audited under the admin role the command line
        // declares, not the runtime actor the app guard would otherwise record.
        match command {
            Command::ConsentApplication { .. } => Operation::command("application", "consent")
                .target(Some("application_consent"), None)
                .audit_role("admin"),
            Command::RotateApplication { consent_id, .. } => {
                Operation::command("application", "rotate")
                    .target(Some("application_consent"), Some(consent_id.clone()))
                    .audit_role("admin")
            }
            Command::RevokeApplication { consent_id } => {
                Operation::command("application", "revoke")
                    .target(Some("application_consent"), Some(consent_id.clone()))
                    .audit_role("admin")
            }
            Command::ClaimConsole { .. } => Operation::dashboard_read("review", "claim-console"),
            Command::Dashboard(origin, action) => dashboard::operation(origin, &action.write),
        }
    }

    fn run(core: &Core, command: Command) -> Result<Outcome, Error> {
        let runtime = core.runtime();
        Ok(match command {
            Command::ConsentApplication {
                input_file,
                credential_file,
            } => Outcome::ApplicationConsented(Box::new(runtime.provision_application_from_file(
                &input_file,
                &credential_file,
                None,
            )?)),
            Command::RotateApplication {
                consent_id,
                input_file,
                credential_file,
            } => Outcome::ApplicationConsented(Box::new(runtime.provision_application_from_file(
                &input_file,
                &credential_file,
                Some(&consent_id),
            )?)),
            Command::RevokeApplication { consent_id } => {
                runtime.revoke_application(&consent_id, &Default::default())?;
                Outcome::ApplicationRevoked { consent_id }
            }
            Command::ClaimConsole {
                task_id,
                state,
                detail,
            } => Outcome::ClaimConsole(handoff::distributed_claim_console_filtered(
                runtime,
                task_id.as_deref(),
                state,
                detail,
            )?),
            Command::Dashboard(_, action) => Outcome::Dashboard(dashboard::write(core, action)?),
        })
    }

    fn dashboard_row(
        result: &Result<Outcome, crate::Error>,
        _target: &str,
        arguments: Value,
    ) -> Option<DashboardRow> {
        let written = match result {
            Ok(Outcome::Dashboard(written)) => Ok(written),
            Ok(_) => return None,
            Err(error) => Err(error),
        };
        dashboard::row(written, arguments)
    }
}

/// Whether `run_id` resumes `owner` through same-job `retry_source_run_id`
/// links, within the bounded resume chain. Review admission and evidence
/// receipt must agree on the checkpoint owner's authority.
pub(crate) fn resumes_owner(
    runtime: &crate::OrbitRuntime,
    run_id: &str,
    owner: &str,
) -> Result<bool, OrbitError> {
    let Some(mut current) = crate::app::run::get_job_run_backend(runtime, run_id)? else {
        return Ok(false);
    };
    let job_id = current.job_id.clone();
    for _ in 0..MAX_RESUME_CHAIN {
        let Some(source) = current.retry_source_run_id.clone() else {
            return Ok(false);
        };
        let Some(parent) = crate::app::run::get_job_run_backend(runtime, &source)? else {
            return Ok(false);
        };
        if parent.job_id != job_id {
            return Ok(false);
        }
        if parent.run_id == owner {
            return Ok(true);
        }
        current = parent;
    }
    Ok(false)
}

/// One candidate lineage: the task set one delivery run lineage delivers
/// together against a base. `root_run_id` is the first run of the
/// lineage — a resumed run shares its source's budget, while a fresh
/// delivery run of the same tasks starts a new lineage with a full budget.
pub(crate) fn lineage_key(
    workspace_id: &str,
    task_ids: &[String],
    base: &str,
    root_run_id: &str,
) -> String {
    let mut ids = task_ids.to_vec();
    ids.sort();
    ids.dedup();
    format!("{workspace_id}/{}/{base}/{root_run_id}", ids.join("+"))
}

/// Translate a shared-rule failure into the Core error vocabulary.
pub(crate) fn automation_error(error: orbit_automation::AutomationError) -> OrbitError {
    orbit_automation::automation_error_to_orbit(error)
}

/// Record an operator decision resetting one explicitly selected review lineage.
/// The tool chokepoint supplies operator authorization; managed leaves are
/// refused here as well, including an accidentally elevated run.
pub(crate) fn reset_review(
    runtime: &crate::OrbitRuntime,
    input: &serde_json::Value,
) -> Result<serde_json::Value, OrbitError> {
    use orbit_common::protocol::tool_input::required_string;
    use orbit_store::contract::ReviewResetRequest;
    if orbit_common::governance::authorization::agent_context_declared(
        runtime.execution_env_policy().process_env(),
    ) {
        return Err(OrbitError::CapabilityDenied(
            "managed agents cannot reset review budgets".into(),
        ));
    }
    let id = required_string(input, &["id"], "id")?;
    let lineage = required_string(input, &["lineage_key"], "lineage_key")?;
    let reason = required_string(input, &["reason"], "reason")?;
    task::get_task(runtime, &id)?;
    runtime.ensure_coordination_task_write_permitted()?;
    let actor = runtime.actor().resolve_write_label(None, None)?;
    let adopt = input
        .get("adopt_configured_budget")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let ledger = runtime.sqlite_store()?.write(|tx| {
        crate::app::review::ledger::review_reset(
            tx,
            &runtime.workspace_id()?,
            &ReviewResetRequest {
                lineage_key: &lineage,
                task_id: &id,
                reason: &reason,
                actor: &actor,
                budget: adopt.then(|| runtime.operation_policy().review_budget()),
                now: chrono::Utc::now(),
            },
        )
    })?;
    // The decision and its prior consumption are atomic in the ledger. The
    // normal tool-dispatch audit additionally records caller/session provenance.
    Ok(serde_json::json!({"id": id, "ledger": ledger, "reset": true}))
}

/// Run one review command: authorize it, audit it and return its outcome.
pub fn exec(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
    exec::run::<ReviewApp>(core, command)
}

#[cfg(test)]
mod tests;
