//! Sending a reserved failed-jobs retry, and the retry history it records.

use orbit_common::OrbitError;
use orbit_types::workflow::{
    CI_CHECK_RERUN_EVENT, CI_INFRASTRUCTURE_RETRY_BACKOFF_EVENT, CiCheckRerunEvent,
    CiCheckRerunJob, CiCheckRerunRecord, CiInfrastructureRetryBackoffRecord, CiRerunAdmission,
    CiRerunPlan, CiRerunRefusal,
};
use serde_json::json;
use std::path::Path;

use super::conclusion::cancellation_timeout_reason;
use super::step::CiRerunStep;
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle};
use crate::executor::automation::vcs::checks::history::{HistoryWrite, record_check_history};
use crate::executor::automation::vcs::checks::rerun_request::RerunPlanRequest;
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::operations::completion_deadline;

/// Outcome of attempting to send a reserved failed-jobs retry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RerunSend {
    /// The reservation or current owner authority changed before send.
    NotSent,
    /// The provider answered the rerun request and the send was recorded.
    Answered,
    /// The rerun request itself failed with an unknown outcome.
    UnknownOutcome,
}

/// The route-specific meaning of spending the shared rerun budget.
pub(super) enum RerunPurpose<'a> {
    FailedJobs,
    ConclusionStops,
    /// Only a later attempt on the reserved workflow run can supply this reason.
    NoEditRepair(&'a dyn Fn(&CiRerunPlan) -> String),
}

/// Admit an authenticated plan and handle the resulting retry or durable hold.
pub(super) fn admit_rerun<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    tasks: &[String],
    handoff: Option<&str>,
    pr: u64,
    request: &RerunPlanRequest<'_>,
    plan: CiRerunPlan,
    purpose: RerunPurpose<'_>,
) -> Result<CiRerunStep, OrbitError> {
    match host.admit_ci_rerun(tasks, handoff, &plan, completion_deadline::now_ms()?)? {
        CiRerunAdmission::Backoff { not_before_ms } => {
            let reason = format!("infrastructure CI retry backs off until {not_before_ms} ms");
            let note =
                CiInfrastructureRetryBackoffRecord::from_plan(&plan, not_before_ms, reason.clone())
                    .to_history_note()
                    .map_err(|error| OrbitError::Execution(error.to_string()))?;
            record_check_history(
                host,
                tasks,
                handoff,
                CI_INFRASTRUCTURE_RETRY_BACKOFF_EVENT,
                &note,
                HistoryWrite::UniqueNote,
            )?;
            Ok(CiRerunStep::Backoff(reason))
        }
        CiRerunAdmission::InfrastructureExhausted { attempts } => {
            let reason = format!(
                "ci_infrastructure_retry_exhausted: classification=transient attempts={attempts} limit={}; the candidate stays in review",
                host.run_settings()
                    .pr_config
                    .ci_infrastructure_retry
                    .max_attempts
            );
            record_retry_exhausted(host, tasks, handoff, &plan, attempts, &reason)?;
            Ok(CiRerunStep::BudgetSpent(reason))
        }
        CiRerunAdmission::Refused(CiRerunRefusal::SharedBudgetSpent)
            if matches!(purpose, RerunPurpose::ConclusionStops) =>
        {
            let stop = cancellation_timeout_reason(&plan.roots);
            record_cancellation_exhausted(host, tasks, handoff, &stop)?;
            Ok(CiRerunStep::BudgetSpent(stop))
        }
        CiRerunAdmission::Refused(reason @ CiRerunRefusal::SharedBudgetSpent)
            if matches!(purpose, RerunPurpose::NoEditRepair(_)) =>
        {
            Ok(CiRerunStep::BudgetSpent(format!(
                "the no-edit repair rerun is spent: {reason}"
            )))
        }
        CiRerunAdmission::Refused(reason) => {
            Ok(CiRerunStep::Wait(format!("CI retry holds: {reason}")))
        }
        CiRerunAdmission::Observe(previous) => {
            if plan.run_attempt > previous.run_attempt {
                match purpose {
                    RerunPurpose::ConclusionStops => {
                        let stop = cancellation_timeout_reason(&plan.roots);
                        record_cancellation_exhausted(host, tasks, handoff, &stop)?;
                        return Ok(CiRerunStep::BudgetSpent(stop));
                    }
                    RerunPurpose::NoEditRepair(reason) if previous.run_id == plan.run_id => {
                        return Ok(CiRerunStep::NoEditRerunFailed(reason(&plan)));
                    }
                    _ => {}
                }
            }
            Ok(CiRerunStep::ReservedWait(format!(
                "CI retry was reserved for run {} attempt {} on head {}; observing without resending, including after an unknown reply",
                previous.run_id, previous.run_attempt, previous.head_sha
            )))
        }
        CiRerunAdmission::Reserved => match send_reserved_rerun(
            host,
            request.workspace,
            tasks,
            handoff,
            pr,
            &plan,
            request.deadline_ms,
        )? {
            RerunSend::NotSent => Ok(CiRerunStep::Wait(
                "CI retry reservation or current owner authority changed before send".into(),
            )),
            RerunSend::Answered => Ok(CiRerunStep::Acted {
                plan: Box::new(plan),
                answered: true,
            }),
            RerunSend::UnknownOutcome => Ok(CiRerunStep::Acted {
                plan: Box::new(plan),
                answered: false,
            }),
        },
    }
}

/// Send a just-reserved failed-jobs retry once and record it. Returns
/// [`RerunSend::NotSent`] when the reservation or the owner's authority
/// changed before the send.
pub(super) fn send_reserved_rerun<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    workspace: &Path,
    tasks: &[String],
    handoff: Option<&str>,
    pr: u64,
    plan: &CiRerunPlan,
    deadline_ms: u64,
) -> Result<RerunSend, OrbitError> {
    // The exact set and budget are durable now. A lost/error reply is
    // ambiguous; never retransmit. The next poll reads actual checks.
    if !matches!(
        host.admit_ci_rerun(tasks, handoff, plan, completion_deadline::now_ms()?)?,
        CiRerunAdmission::Observe(previous) if *previous == *plan
    ) {
        return Ok(RerunSend::NotSent);
    }
    let run_id = plan.run_id;
    let reply = host.run_private_vcs_operation(
        operations::CI_RERUN_FAILED,
        json!({
            "workspace_path": workspace,
            "run_id": run_id.to_string(),
            "plan": plan,
            "deadline_ms": deadline_ms,
        }),
    );
    if reply.is_ok() {
        let jobs = plan
            .roots
            .iter()
            .map(|root| {
                let original = plan
                    .failed_jobs
                    .iter()
                    .find(|job| job["id"].as_u64() == Some(root.job_id));
                let time =
                    |key: &str| original.and_then(|job| job[key].as_str().map(str::to_string));
                CiCheckRerunJob {
                    job_id: Some(root.job_id),
                    check: Some(root.check.clone()),
                    classification: Some(root.classification.clone()),
                    signature: Some(root.signature.clone()),
                    run_attempt: Some(plan.run_attempt),
                    started_at: time("started_at"),
                    completed_at: time("completed_at"),
                }
            })
            .collect();
        let note = CiCheckRerunRecord {
            head: Some(plan.head_sha.clone()),
            pr_number: Some(pr),
            run_id: Some(plan.run_id),
            event: Some(CiCheckRerunEvent::PullRequest),
            jobs,
            legacy_pull_requests: Vec::new(),
        }
        .to_history_note()
        .map_err(|error| OrbitError::Execution(error.to_string()))?;
        record_check_history(
            host,
            tasks,
            handoff,
            CI_CHECK_RERUN_EVENT,
            &note,
            HistoryWrite::Append,
        )?;
        Ok(RerunSend::Answered)
    } else {
        Ok(RerunSend::UnknownOutcome)
    }
}

fn record_cancellation_exhausted<H: RunLifecycle + ReviewGate + ?Sized>(
    host: &H,
    tasks: &[String],
    handoff: Option<&str>,
    reason: &str,
) -> Result<(), OrbitError> {
    record_check_history(
        host,
        tasks,
        handoff,
        "ci_check_rerun_exhausted",
        reason,
        HistoryWrite::Append,
    )
}

/// Read only the durable ledger while backing off; do not re-fetch completed
/// jobs, logs or provider authentication on every completion poll.
pub(in crate::executor::automation::vcs::checks) fn infrastructure_backoff<
    H: RunLifecycle + ?Sized,
>(
    host: &H,
    tasks: &[String],
    head: &str,
    pr: &str,
) -> Result<Option<String>, OrbitError> {
    let Some(task) = tasks.iter().min() else {
        return Ok(None);
    };
    let history = host.get_task_history(task)?;
    let now = completion_deadline::now_ms()?;
    for entry in history
        .iter()
        .rev()
        .filter(|entry| entry.event == CI_INFRASTRUCTURE_RETRY_BACKOFF_EVENT)
    {
        let record = CiInfrastructureRetryBackoffRecord::from_history_note(entry.note.as_deref())
            .map_err(|error| {
            OrbitError::Execution(format!("unreadable CI retry backoff: {error}"))
        })?;
        if record.head.value().map(String::as_str) == Some(head)
            && record.pr_number.value().map(String::as_str) == Some(pr)
        {
            let not_before = record.not_before_ms.value().copied().ok_or_else(|| {
                OrbitError::Execution("CI retry backoff has no not-before".into())
            })?;
            return Ok((now < not_before)
                .then(|| format!("infrastructure CI retry backs off until {not_before} ms")));
        }
    }
    Ok(None)
}

fn record_retry_exhausted<H: RunLifecycle + ReviewGate + ?Sized>(
    host: &H,
    tasks: &[String],
    handoff: Option<&str>,
    plan: &CiRerunPlan,
    attempts: u32,
    reason: &str,
) -> Result<(), OrbitError> {
    let event = "ci_infrastructure_retry_exhausted";
    let note = json!({"head":plan.head_sha,"pr_number":plan.pr_number,
        "classification":"transient","attempts":attempts,"reason":reason})
    .to_string();
    record_check_history(host, tasks, handoff, event, &note, HistoryWrite::UniqueNote)
}
