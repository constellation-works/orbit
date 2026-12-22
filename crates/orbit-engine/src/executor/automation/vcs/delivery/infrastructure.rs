//! Completion's generic infrastructure recovery; the adapter owns forge evidence.

use orbit_common::OrbitError;
use orbit_types::workflow::{
    DeliveryRefusal, PrInfrastructureAdmission, PrInfrastructureEvidence,
    pr_infrastructure_reservations,
};
use serde_json::{Value, json};
use std::path::Path;

use super::auto_fix::{hold_auto_fix_stop, stopped, stopped_by};
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle, VcsEnvironment};
use crate::executor::automation::vcs::completion_deadline::Deadline;
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::pr::ReadView;
use crate::executor::automation::vcs::pr::answer::{CheckState, PullRequestStatus, RequiredChecks};
use crate::executor::automation::vcs::remote_probe::exact_remote_ref_sha;

pub(super) enum InfrastructureStep {
    None,
    Wait,
}

/// Task and execution identity for mechanical recovery, with the reader its
/// completion borrowed; this carries no permission to admit an agent repair.
pub(super) struct InfrastructureOwner<'a> {
    pub(super) run_id: &'a str,
    pub(super) task_ids: &'a [String],
    pub(super) pull_requests: &'a ReadView<'a>,
}

impl InfrastructureOwner<'_> {
    fn primary_task(&self, pr: &str) -> Result<&str, OrbitError> {
        self.task_ids
            .iter()
            .min()
            .map(String::as_str)
            .ok_or_else(|| stopped(pr, "infrastructure recovery names no owning task"))
    }
}

fn record<H: RunLifecycle + ReviewGate + ?Sized>(
    host: &H,
    owner: &InfrastructureOwner<'_>,
    evidence: &PrInfrastructureEvidence,
    suffix: &str,
    value: &Value,
) -> Result<(), OrbitError> {
    let path = format!(
        "auto-fix/{}/infrastructure-{}-{suffix}.json",
        owner.run_id, evidence.run_id
    );
    let primary = owner.primary_task(&evidence.pr_number)?;
    let run_id = host.get_task(primary)?.job_run_id.ok_or_else(|| {
        stopped(
            &evidence.pr_number,
            "infrastructure evidence has no owning run",
        )
    })?;
    let value = orbit_common::security::redaction::redact_all_json(value.clone());
    host.attach_task_validation_log(
        primary,
        &run_id,
        &path,
        serde_json::to_vec(&value).map_err(|error| OrbitError::Execution(error.to_string()))?,
    )
}

fn exact_remote(
    process_env: &dyn VcsEnvironment,
    workspace: &str,
    status: &PullRequestStatus,
    evidence: &PrInfrastructureEvidence,
    deadline: Deadline,
) -> Result<(), OrbitError> {
    if status.head_sha.as_deref() != Some(&evidence.head_sha)
        || status.head_branch.as_deref() != Some(&evidence.head_branch)
        || status.base_branch.as_deref() != Some(&evidence.base_branch)
        || status.number.map(|n| n.to_string()).as_deref() != Some(&evidence.pr_number)
        || status.url.as_deref()
            != Some(&format!(
                "https://github.com/{}/pull/{}",
                evidence.repository, evidence.pr_number
            ))
    {
        return Err(stopped(
            &evidence.pr_number,
            "infrastructure PR identity changed",
        ));
    }
    let reference = format!("refs/heads/{}", evidence.head_branch);
    let remote = deadline.execute(
        process_env,
        "git",
        vec![
            "ls-remote".into(),
            "--heads".into(),
            "origin".into(),
            reference.clone(),
        ],
        Path::new(workspace),
        "infrastructure remote head",
    )?;
    if exact_remote_ref_sha(&remote.stdout, &reference).as_deref()
        != Some(evidence.head_sha.as_str())
    {
        return Err(stopped(
            &evidence.pr_number,
            "infrastructure remote head changed or was deleted",
        ));
    }
    Ok(())
}

/// The stop for a prerequisite evidence read that could not be read
/// conclusively (for example the attempt is still running, was superseded, or
/// did not fail). The stop is deliberate, so it is held rather than recorded
/// as a run failure; other read failures keep their class. A throttled read
/// whose reset did not fit the completion deadline is held the same way, with
/// the provider's diagnostic. Local core quota evidence survives that hold
/// so the job host can authenticate the interrupted completion.
fn unreadable_prerequisite_evidence_stop(pr: &str, error: &OrbitError) -> OrbitError {
    let throttle = error
        .private_vcs_failure()
        .and_then(|failure| failure.read_throttle.as_ref());
    if throttle.is_some() {
        return operations::process::carry_read_hold(
            throttle,
            stopped(pr, &error.to_string()),
            DeliveryRefusal::CheckEvidenceInconclusive,
        );
    }
    let stop = stopped_by(pr, &error.to_string(), error);
    if matches!(error, OrbitError::WorkflowEvidenceUnavailable(_)) {
        hold_auto_fix_stop(stop, DeliveryRefusal::CheckEvidenceInconclusive)
    } else {
        stop
    }
}

/// Observe a durable reservation on every poll, even CLEAN. On a fresh
/// failed prerequisite or zero-job workflow, obtain complete typed evidence
/// before admission.
/// A lost mutation reply spends the reservation; only observation follows.
pub(super) fn recover<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    owner: &InfrastructureOwner<'_>,
    workspace: &str,
    pr: &str,
    status: &PullRequestStatus,
    diagnose: bool,
    deadline_ms: u64,
) -> Result<InfrastructureStep, OrbitError> {
    let deadline = Deadline(deadline_ms);
    let history = host.get_task_history(owner.primary_task(pr)?)?;
    let reservations =
        pr_infrastructure_reservations(&history).map_err(|reason| stopped(pr, &reason))?;
    if let Some(reservation) = reservations
        .iter()
        .find(|reservation| reservation.evidence.pr_number == pr)
    {
        let evidence = &reservation.evidence;
        if deadline.remaining().is_err() {
            return Err(hold_auto_fix_stop(
                stopped(
                    pr,
                    "completion deadline expired with a reserved infrastructure rerun",
                ),
                DeliveryRefusal::CompletionBudgetExpired,
            ));
        }
        exact_remote(
            &host.run_settings().execution.delivery,
            workspace,
            status,
            evidence,
            deadline,
        )?;
        let observed = host
            .run_private_vcs_operation(
                operations::CI_PREREQUISITE_OBSERVE,
                json!({"workspace_path":workspace,"evidence":evidence,"deadline_ms":deadline_ms}),
            )
            .map_err(|error| stopped_by(pr, &error.to_string(), &error))?;
        record(host, owner, evidence, "observation", &observed)?;
        if deadline.remaining().is_err() {
            return Err(hold_auto_fix_stop(
                stopped(
                    pr,
                    "completion deadline expired while observing infrastructure recovery",
                ),
                DeliveryRefusal::CompletionBudgetExpired,
            ));
        }
        if observed["gates_passed"] == true {
            return Ok(InfrastructureStep::None);
        }
        return Ok(InfrastructureStep::Wait);
    }
    if !diagnose {
        return Ok(InfrastructureStep::None);
    }
    let head = status
        .head_sha
        .as_deref()
        .ok_or_else(|| stopped(pr, "missing prerequisite head"))?;
    deadline.remaining()?;
    let policy = owner
        .pull_requests
        .required_checks(json!({"workspace_path":workspace,"pr":pr,"deadline_ms":deadline_ms}))
        .and_then(|response| RequiredChecks::from_response(&response))
        .map_err(|error| {
            stopped_by(
                pr,
                &format!("its required checks could not be read: {error}"),
                &error,
            )
        })?;
    if policy.head_sha != head {
        return Err(hold_auto_fix_stop(
            stopped(pr, "required checks name another head"),
            DeliveryRefusal::HeadChanged,
        ));
    }
    // Existing required failures retain the ordinary code-repair path.
    if status.status_checks.iter().flatten().any(|check| {
        check.state == Some(CheckState::Failed)
            && check
                .name
                .as_ref()
                .is_some_and(|name| policy.requires(check.workflow_name.as_deref(), name))
    }) {
        return Ok(InfrastructureStep::None);
    }
    if deadline.remaining().is_err() {
        return Err(hold_auto_fix_stop(
            stopped(
                pr,
                "no completion deadline remains for infrastructure recovery",
            ),
            DeliveryRefusal::CompletionBudgetExpired,
        ));
    }
    let response = host
        .run_private_vcs_operation(
            operations::CI_PREREQUISITE_EVIDENCE,
            json!({"workspace_path":workspace,"pr":pr,"head_sha":head,"head_branch":status.head_branch,"base_branch":status.base_branch,"deadline_ms":deadline_ms}),
        )
        .map_err(|error| unreadable_prerequisite_evidence_stop(pr, &error))?;
    if response.get("evidence") == Some(&Value::Null) {
        return Ok(InfrastructureStep::None);
    }
    let evidence: PrInfrastructureEvidence =
        serde_json::from_value(response["evidence"].clone())
            .map_err(|error| stopped(pr, &format!("unreadable prerequisite evidence: {error}")))?;
    exact_remote(
        &host.run_settings().execution.delivery,
        workspace,
        status,
        &evidence,
        deadline,
    )?;
    if deadline.remaining().is_err() {
        return Err(hold_auto_fix_stop(
            stopped(
                pr,
                "completion deadline expired while reading infrastructure evidence",
            ),
            DeliveryRefusal::CompletionBudgetExpired,
        ));
    }
    let admission = host.admit_pr_infrastructure(owner.run_id, owner.task_ids, &evidence)?;
    match admission {
        PrInfrastructureAdmission::Refused(reason) => Err(stopped(pr, &reason)),
        PrInfrastructureAdmission::Observe(reservation) => {
            exact_remote(
                &host.run_settings().execution.delivery,
                workspace,
                status,
                &reservation.evidence,
                deadline,
            )?;
            host.run_private_vcs_operation(
                operations::CI_PREREQUISITE_OBSERVE,
                json!({"workspace_path":workspace,"evidence":reservation.evidence,"deadline_ms":deadline_ms}),
            )
            .map_err(|error| stopped_by(pr, &error.to_string(), &error))?;
            Ok(InfrastructureStep::Wait)
        }
        PrInfrastructureAdmission::Reserved(reservation) => {
            record(
                host,
                owner,
                &reservation.evidence,
                "original",
                &json!(reservation),
            )?;
            exact_remote(
                &host.run_settings().execution.delivery,
                workspace,
                status,
                &evidence,
                deadline,
            )?;
            // The adapter rechecks policy, latest attempt and source evidence
            // immediately before this single-shot mutation. Never retry it.
            let reply = host.run_private_vcs_operation(operations::CI_RERUN_FAILED, json!({"workspace_path":workspace,"run_id":evidence.run_id.to_string(),"prerequisite":evidence,"deadline_ms":deadline_ms}));
            let permanent_refusal = reply
                .as_ref()
                .ok()
                .filter(|reply| {
                    matches!(reply["refusal"].as_str(), Some("credential" | "permission"))
                })
                .map(|reply| {
                    reply["diagnostic"]
                        .as_str()
                        .unwrap_or("workflow rerun credentials or permission were refused")
                        .to_string()
                });
            record(
                host,
                owner,
                &evidence,
                "reply",
                &match reply {
                    Ok(reply) => json!({"reply":reply}),
                    Err(error) => json!({"unknown_reply":error.to_string()}),
                },
            )?;
            if let Some(reason) = permanent_refusal {
                return Err(stopped(pr, &reason));
            }
            // A failure is not proof that the write was unapplied. Reconcile
            // latest attempt before making any further decision.
            let observed = host
                .run_private_vcs_operation(
                    operations::CI_PREREQUISITE_OBSERVE,
                    json!({"workspace_path":workspace,"evidence":evidence,"deadline_ms":deadline_ms}),
                )
                .map_err(|error| stopped_by(pr, &error.to_string(), &error))?;
            record(host, owner, &evidence, "observation", &observed)?;
            Ok(InfrastructureStep::Wait)
        }
    }
}
