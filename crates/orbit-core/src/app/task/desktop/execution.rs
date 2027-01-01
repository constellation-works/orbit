//! Host-qualified execution evidence for desktop completion.
//!
//! A linked run lives in the job store of the machine that executed it
//! (`job_run_machine`). This machine observes its own runs directly. A run
//! another machine executed is known here only through the owner-held claim
//! journal: the claim bound to that exact host and run, and its authenticated
//! terminal settlement or the handoff the owner accepted from it. A run with
//! the same id in this machine's own store is a different run and proves
//! nothing about it.

use orbit_common::OrbitError;
use orbit_engine::HostEnvironment;
use orbit_engine::PullRequestStatus;
use orbit_store::contract::{ClaimInspection, ClaimRun, ClaimSettlementKind, ExecutionClaimPhase};
use orbit_types::task::Task;
use orbit_types::workflow::handoff::{AcceptedHandoff, HandoffDelivery};

use super::validation::invalid;
use crate::app::task::EngineHostPort;
use crate::runtime::Run;
use crate::runtime::Stored;

/// A linked run another machine executed, with the owner's evidence for it.
pub(crate) struct ForeignExecution {
    run_id: String,
    /// The executing machine as an operator knows it.
    host: String,
    /// The claim bound to exactly this host and run, when this owner holds one.
    claim: Option<ClaimInspection>,
    /// The handoff this owner accepted from that run.
    pub(crate) handoff: Option<AcceptedHandoff>,
}

impl ForeignExecution {
    /// The accepted handoff when it delivered through a pull request.
    pub(crate) fn pull_request_handoff(&self) -> Option<(u64, &AcceptedHandoff)> {
        let accepted = self.handoff.as_ref()?;
        match accepted.handoff.candidate.delivery {
            HandoffDelivery::PullRequest { number } => Some((number, accepted)),
            HandoffDelivery::LocalCandidate
            | HandoffDelivery::AlreadyLanded { .. }
            | HandoffDelivery::NoDiff { .. } => None,
        }
    }

    /// Whether the owner-held evidence proves the execution stopped. Only a
    /// settled claim does: a handoff the owner accepted from the run, a failure
    /// the run settled itself, an authenticated terminal release (including a
    /// held red base), or a verified landing. Operator recovery alone does not
    /// prove the run stopped. An open claim names the supported way forward
    /// instead of a status change it would refuse anyway.
    pub(crate) fn ensure_stopped(&self) -> Result<(), OrbitError> {
        let (run, host) = (&self.run_id, &self.host);
        let Some(claim) = &self.claim else {
            return Err(invalid(&format!(
                "run {run} executed on {host}, and this owner holds no claim bound to that run; \
                 completion cannot verify that the execution stopped (a run with the same id on \
                 this machine is a different run)"
            )));
        };
        match claim.claim.phase {
            ExecutionClaimPhase::Claimed | ExecutionClaimPhase::Running => Err(invalid(&format!(
                "run {run} on {host} is still executing under its claim; wait for the run to \
                     settle, or recover the claim from the owner's operator console"
            ))),
            ExecutionClaimPhase::HandedOff => Err(invalid(&format!(
                "the handoff from run {run} on {host} still holds its claim and fences this task; \
                 let the owner land it through its completion authority, or revoke the handoff \
                 and recover the claim from the owner's operator console, before completing \
                 from review"
            ))),
            ExecutionClaimPhase::RepairPending => Err(invalid(&format!(
                "the landing of the handoff from run {run} on {host} stopped on its base and an \
                 automatic repair is pending; let the repair re-hand it off, or recover the claim \
                 from the owner's operator console, before completing from review"
            ))),
            ExecutionClaimPhase::Revoked
                if self.handoff.is_none()
                    && !claim.settlement.as_ref().is_some_and(|settlement| {
                        settlement.kind == ClaimSettlementKind::Release
                    }) =>
            {
                Err(invalid(&format!(
                    "the claim for run {run} on {host} was recovered before the run handed off; no \
                 owner-held evidence shows that the execution stopped, so inspect the run on \
                 {host}"
                )))
            }
            ExecutionClaimPhase::Revoked
            | ExecutionClaimPhase::Failed
            | ExecutionClaimPhase::Landed => Ok(()),
        }
    }
}

/// A handed-off pull request as the provider reports it now, checked against
/// the handoff's repository, number, source branch and landing branch.
pub(crate) struct HandoffPullRequest {
    pub(crate) number: u64,
    pub(crate) url: String,
    pub(crate) state: String,
    pub(crate) head: String,
    pub(crate) merge_commit: Option<String>,
}

impl HandoffPullRequest {
    pub(crate) fn merged(&self) -> bool {
        self.state.eq_ignore_ascii_case("MERGED")
    }
}

/// The owner-held evidence for `task`'s linked run when another machine
/// executed it; `None` when no run is linked or this machine ran it. An
/// unknown local identity never matches a recorded host.
pub(crate) fn desktop_foreign_execution(
    rt: &Stored,
    task: &Task,
) -> Result<Option<ForeignExecution>, OrbitError> {
    let (Some(run_id), Some(location)) = (&task.job_run_id, &task.job_run_machine) else {
        return Ok(None);
    };
    if rt.automation_machine_identity() == Some(location.machine_id.as_str()) {
        return Ok(None);
    }
    let bound = ClaimRun {
        machine_id: location.machine_id.clone(),
        run_id: run_id.clone(),
    };
    let tasks = rt.stores().tasks();
    let claim = tasks
        .resolve_task_execution_claims(&task.id)?
        .into_iter()
        .find(|claim| claim.bound_run.as_ref() == Some(&bound));
    let handoff = match &claim {
        Some(claim) => tasks.find_accepted_handoff(&claim.claim.claim_id)?,
        None => None,
    };
    if handoff.as_ref().is_some_and(|accepted| {
        accepted.handoff.run_id != bound.run_id || accepted.handoff.machine_id != bound.machine_id
    }) {
        return Err(invalid(
            "the accepted handoff names a different run than the task's linked execution",
        ));
    }
    Ok(Some(ForeignExecution {
        run_id: bound.run_id,
        host: location
            .machine_name
            .clone()
            .unwrap_or_else(|| location.machine_id.clone()),
        claim,
        handoff,
    }))
}

/// One pull request read from the provider by its exact identity, rather
/// than found in a bounded recent-PR listing. A failed lookup names its
/// cause.
pub(crate) fn read_pull_request_status(
    rt: &Run,
    selector: &str,
) -> Result<PullRequestStatus, OrbitError> {
    observe_pull_request_status(rt, selector)
        .map_err(|error| pull_request_unreadable(selector, &error))
}

/// The refusal for a pull request the provider could not be asked about.
pub(crate) fn pull_request_unreadable(selector: &str, error: &OrbitError) -> OrbitError {
    invalid(&format!(
        "pull request {selector} could not be read from the provider: {error}"
    ))
}

/// [`read_pull_request_status`] that returns the provider's own failure.
/// An observation that decides a verdict uses it to tell a lookup the
/// provider could not answer (an outage, a credential or permission fault)
/// from a pull request that answers differently than the candidate needs.
pub(crate) fn observe_pull_request_status(
    rt: &Run,
    selector: &str,
) -> Result<PullRequestStatus, OrbitError> {
    let response = rt.engine_host().run_private_vcs_operation(
        "pr.status",
        serde_json::json!({
            "pr": selector,
            "workspace_path": rt.base().paths().repo_root.to_string_lossy(),
        }),
    )?;
    Ok(PullRequestStatus::from_status_response(&response))
}

/// [`observe_pull_request_status`] that also requests the live base branch tip
/// (`baseRef.target.oid`) bound to the reserved `repository` (never stale
/// `baseRefOid`).
pub(crate) fn observe_pull_request_status_with_base_tip(
    rt: &Run,
    selector: &str,
    repository: Option<&str>,
) -> Result<PullRequestStatus, OrbitError> {
    let mut input = serde_json::json!({
        "pr": selector,
        "workspace_path": rt.base().paths().repo_root.to_string_lossy(),
        "include_base_tip": true,
    });
    if let Some(repository) = repository.map(str::trim).filter(|repo| !repo.is_empty()) {
        input["repository"] = serde_json::json!(repository);
    }
    let response = rt
        .engine_host()
        .run_private_vcs_operation("pr.status", input)?;
    Ok(PullRequestStatus::from_status_response(&response))
}

/// The accepted handoff's pull request, read by number. The provider's
/// answer must identify that delivery: its number, repository, source
/// branch and landing branch.
pub(crate) fn observe_handoff_pull_request(
    rt: &Run,
    number: u64,
    accepted: &AcceptedHandoff,
) -> Result<HandoffPullRequest, OrbitError> {
    let status = read_pull_request_status(rt, &number.to_string())?;
    handoff_pull_request(number, accepted, &status)
}

pub(super) fn handoff_pull_request(
    number: u64,
    accepted: &AcceptedHandoff,
    status: &PullRequestStatus,
) -> Result<HandoffPullRequest, OrbitError> {
    let candidate = &accepted.handoff.candidate;
    let url = status.url.as_deref();
    let repository = url.and_then(pull_repository);
    let (Some(url), true) = (
        url,
        status.number == Some(number)
            && url.and_then(pull_number) == Some(number)
            && repository.is_some_and(|slug| slug.eq_ignore_ascii_case(&candidate.repository)),
    ) else {
        return Err(invalid(&format!(
            "the provider's answer for pull request #{number} does not identify the handed-off \
             delivery in {}",
            candidate.repository
        )));
    };
    if status.head_branch.as_deref() != Some(candidate.source_branch.as_str()) {
        return Err(invalid(&format!(
            "pull request #{number} no longer matches the handoff's source branch {}",
            candidate.source_branch
        )));
    }
    if status.base_branch.as_deref() != Some(candidate.landing_branch.as_str()) {
        return Err(invalid(&format!(
            "pull request #{number} no longer targets the handoff's landing branch {}",
            candidate.landing_branch
        )));
    }
    let head = status
        .head_sha
        .clone()
        .ok_or_else(|| invalid(&format!("the provider reported no head for #{number}")))?;
    Ok(HandoffPullRequest {
        number,
        url: url.to_string(),
        state: status
            .state
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_string(),
        head,
        merge_commit: status.merge_commit.clone(),
    })
}

/// `https://github.com/<owner>/<repo>/pull/<n>` → `n`.
pub(crate) fn pull_number(url: &str) -> Option<u64> {
    let (_, number) = url.trim_end_matches('/').rsplit_once("/pull/")?;
    number.parse().ok()
}

/// `https://github.com/<owner>/<repo>/pull/<n>` → `<owner>/<repo>`.
fn pull_repository(url: &str) -> Option<&str> {
    let (prefix, _) = url.rsplit_once("/pull/")?;
    let path = prefix.strip_prefix("https://github.com/")?;
    (path.split('/').count() == 2).then_some(path)
}
