//! Sending a reserved failed-jobs retry, and the retry history it records.

use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all_and_home;
use orbit_types::workflow::{
    CI_CHECK_RERUN_EVENT, CI_CHECK_RERUN_SECOND_SEND_EVENT, CI_CHECK_RERUN_SEND_FAILED_EVENT,
    CI_INFRASTRUCTURE_RETRY_BACKOFF_EVENT, CiCheckRerunEvent, CiCheckRerunJob, CiCheckRerunRecord,
    CiCheckRerunSendFailedRecord, CiInfrastructureRetryBackoffRecord, CiRerunAdmission,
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

/// Maximum requests sent for one reserved rerun: the initial send plus one
/// retry after confirming the workflow run stayed completed at the reserved
/// attempt past [`RERUN_SEND_RETRY_WAIT_MS`].
const MAX_RERUN_SEND_ATTEMPTS: u32 = 2;

/// Wait after a failed rerun request before concluding it did not take effect.
const RERUN_SEND_RETRY_WAIT_MS: u64 = 60_000;

/// Longest redacted rerun-send error stored on the task history entry.
const MAX_RERUN_SEND_ERROR_BYTES: usize = 512;

/// Outcome of attempting to send a reserved failed-jobs retry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum RerunSend {
    /// The reservation or current owner authority changed before send.
    NotSent,
    /// The provider answered the rerun request and the send was recorded.
    Answered,
    /// The request failed with an unknown outcome; a later poll must observe it.
    UnknownOutcome,
}

/// Prior send outcome for a reserved rerun, read from durable task history.
enum PriorSendState {
    None,
    Answered,
    FailedOnce { failed_at_ms: u64, error: String },
    Exhausted { failed_at_ms: u64, error: String },
}

/// Prior send recovery decision for a matching observed reservation.
pub(super) enum ObservedSendRecovery {
    /// No failed send is recorded (none yet or already answered).
    Observe,
    /// Wait before retrying or declaring the final request unconfirmed.
    Wait(String),
    /// Retry the failed send once under the same reservation.
    Retry,
    /// Both requests remained unconfirmed past the observation delay.
    Stop(String),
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
            } else if plan.run_id == previous.run_id
                && plan.run_attempt == previous.run_attempt
                && *previous == plan
            {
                match observed_send_recovery(host, tasks, &previous)? {
                    ObservedSendRecovery::Stop(reason) => {
                        return Ok(CiRerunStep::SendFailed(reason));
                    }
                    ObservedSendRecovery::Wait(reason) => {
                        return Ok(CiRerunStep::ReservedWait(reason));
                    }
                    ObservedSendRecovery::Retry => {
                        return retry_observed_send(
                            host,
                            request.workspace,
                            tasks,
                            handoff,
                            plan,
                            request.deadline_ms,
                        );
                    }
                    ObservedSendRecovery::Observe => {}
                }
            }
            Ok(CiRerunStep::ReservedWait(format!(
                "CI retry was reserved for run {} attempt {} on head {}; observing without resending, including after an unknown reply",
                previous.run_id, previous.run_attempt, previous.head_sha
            )))
        }
        CiRerunAdmission::Reserved => map_rerun_send(
            send_reserved_rerun(
                host,
                request.workspace,
                tasks,
                handoff,
                &plan,
                request.deadline_ms,
                1,
            )?,
            plan,
        ),
    }
}

fn map_rerun_send(send: RerunSend, plan: CiRerunPlan) -> Result<CiRerunStep, OrbitError> {
    match send {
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
    }
}

/// Send a reserved failed-jobs retry and record its outcome. Returns
/// [`RerunSend::NotSent`] when the reservation or the owner's authority
/// changed before the send. On failure, records the bounded, redacted error
/// on the task and returns [`RerunSend::UnknownOutcome`] on either attempt.
pub(super) fn send_reserved_rerun<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    workspace: &Path,
    tasks: &[String],
    handoff: Option<&str>,
    plan: &CiRerunPlan,
    deadline_ms: u64,
    send_attempt: u32,
) -> Result<RerunSend, OrbitError> {
    // The exact set and budget are durable now. A lost/error reply is
    // only retried once after reading confirms the workflow run stayed
    // completed at the reserved attempt past RERUN_SEND_RETRY_WAIT_MS.
    if !matches!(
        host.admit_ci_rerun(tasks, handoff, plan, completion_deadline::now_ms()?)?,
        CiRerunAdmission::Observe(previous) if *previous == *plan
    ) {
        return Ok(RerunSend::NotSent);
    }
    let pr = plan
        .pr_number
        .parse::<u64>()
        .map_err(|_| OrbitError::Execution("CI retry plan PR number is invalid".into()))?;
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
    match reply {
        Ok(_) => {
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
        }
        Err(error) => {
            let bounded_error = bounded_rerun_send_error(&error.to_string());
            let failed_at_ms = completion_deadline::now_ms()?;
            tracing::warn!(
                run_id = plan.run_id,
                run_attempt = plan.run_attempt,
                pr,
                head = %plan.head_sha,
                send_attempt,
                error = %bounded_error,
                "CI rerun send attempt failed"
            );
            let note = CiCheckRerunSendFailedRecord {
                head: Some(plan.head_sha.clone()),
                pr_number: Some(pr),
                run_id: Some(plan.run_id),
                run_attempt: Some(plan.run_attempt),
                attempt: Some(send_attempt),
                failed_at_ms: Some(failed_at_ms),
                error: Some(bounded_error.clone()),
            }
            .to_history_note()
            .map_err(|error| OrbitError::Execution(error.to_string()))?;
            record_check_history(
                host,
                tasks,
                handoff,
                CI_CHECK_RERUN_SEND_FAILED_EVENT,
                &note,
                HistoryWrite::Append,
            )?;
            Ok(RerunSend::UnknownOutcome)
        }
    }
}

/// Decide how to recover a matching observed reservation from its durable
/// send history and the elapsed observation delay.
pub(super) fn observed_send_recovery<H: RunLifecycle + ?Sized>(
    host: &H,
    tasks: &[String],
    plan: &CiRerunPlan,
) -> Result<ObservedSendRecovery, OrbitError> {
    match prior_send_state(host, tasks, plan)? {
        PriorSendState::Exhausted {
            failed_at_ms,
            error,
        } => {
            let elapsed = completion_deadline::now_ms()?.saturating_sub(failed_at_ms);
            if elapsed >= RERUN_SEND_RETRY_WAIT_MS {
                return Ok(ObservedSendRecovery::Stop(rerun_send_failed_stop(
                    plan, &error,
                )));
            }
            let remaining = (RERUN_SEND_RETRY_WAIT_MS - elapsed).div_ceil(1000);
            Ok(ObservedSendRecovery::Wait(format!(
                "CI retry outcome is unknown for run {} attempt {}; observing for {remaining}s after the last send attempt, without resending",
                plan.run_id, plan.run_attempt
            )))
        }
        PriorSendState::FailedOnce {
            failed_at_ms,
            error,
        } => {
            let elapsed = completion_deadline::now_ms()?.saturating_sub(failed_at_ms);
            if elapsed >= RERUN_SEND_RETRY_WAIT_MS {
                return Ok(ObservedSendRecovery::Retry);
            }
            let remaining = (RERUN_SEND_RETRY_WAIT_MS - elapsed).div_ceil(1000);
            Ok(ObservedSendRecovery::Wait(format!(
                "CI retry was reserved for run {} attempt {} on head {}; the previous rerun send attempt failed ({error}) and may not have sent a request, waiting {remaining}s before confirming whether it started and retrying once if it stays completed",
                plan.run_id, plan.run_attempt, plan.head_sha
            )))
        }
        PriorSendState::Answered | PriorSendState::None => Ok(ObservedSendRecovery::Observe),
    }
}

/// Send the single permitted retry for an observed reservation whose initial
/// request failed and whose observation delay has elapsed.
pub(super) fn retry_observed_send<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    workspace: &Path,
    tasks: &[String],
    handoff: Option<&str>,
    plan: CiRerunPlan,
    deadline_ms: u64,
) -> Result<CiRerunStep, OrbitError> {
    // Each poll loop is sequential, but separate landing invocations can overlap.
    // Claim under the owner admission lock before either can attempt the retry.
    if !host.claim_ci_rerun_second_send(tasks, handoff, &plan, completion_deadline::now_ms()?)? {
        return Ok(CiRerunStep::ReservedWait(
            "CI retry is already claimed or its authority changed; observing without resending"
                .into(),
        ));
    }
    map_rerun_send(
        send_reserved_rerun(
            host,
            workspace,
            tasks,
            handoff,
            &plan,
            deadline_ms,
            MAX_RERUN_SEND_ATTEMPTS,
        )?,
        plan,
    )
}

/// Whether `history` records a failed send for `plan` with no matching
/// answered receipt yet.
pub(super) fn has_unanswered_send_failure(
    history: &[orbit_types::task::TaskHistoryEntry],
    plan: &CiRerunPlan,
) -> bool {
    matches!(
        prior_send_state_from_history(history, plan),
        PriorSendState::FailedOnce { .. } | PriorSendState::Exhausted { .. }
    )
}

/// Read prior send attempts for `plan` from durable task history.
fn prior_send_state<H: RunLifecycle + ?Sized>(
    host: &H,
    tasks: &[String],
    plan: &CiRerunPlan,
) -> Result<PriorSendState, OrbitError> {
    let Some(task) = tasks.iter().min() else {
        return Ok(PriorSendState::None);
    };
    let history = host.get_task_history(task)?;
    Ok(prior_send_state_from_history(&history, plan))
}

/// Derive prior send state for `plan` from an already-loaded task history.
fn prior_send_state_from_history(
    history: &[orbit_types::task::TaskHistoryEntry],
    plan: &CiRerunPlan,
) -> PriorSendState {
    let pr = plan.pr_number.parse::<u64>().ok();
    let answered = history
        .iter()
        .filter(|entry| entry.event == CI_CHECK_RERUN_EVENT)
        .filter_map(|entry| CiCheckRerunRecord::from_history_note(entry.note.as_deref()))
        .any(|record| {
            record.head.as_deref() == Some(plan.head_sha.as_str())
                && record.pr_number == pr
                && record.run_id == Some(plan.run_id)
                && (record.jobs.is_empty()
                    || record.jobs.iter().any(|job| {
                        job.run_attempt.is_none() || job.run_attempt == Some(plan.run_attempt)
                    }))
        });
    if answered {
        return PriorSendState::Answered;
    }
    // A claim is durable before the second call. A crash (or a refusal before
    // transport) is indistinguishable from a lost reply, so never resend it.
    for entry in history
        .iter()
        .filter(|entry| entry.event == CI_CHECK_RERUN_SECOND_SEND_EVENT)
    {
        let marker = CiCheckRerunSendFailedRecord::from_history_note(entry.note.as_deref());
        if marker
            .as_ref()
            .is_none_or(|record| !record.has_attempt_identity() || record.matches_plan(plan))
        {
            let at = u64::try_from(entry.at.timestamp_millis()).unwrap_or(0);
            let failure = history
                .iter()
                .rev()
                .filter(|entry| entry.event == CI_CHECK_RERUN_SEND_FAILED_EVENT)
                .filter_map(|entry| {
                    CiCheckRerunSendFailedRecord::from_history_note(entry.note.as_deref())
                        .map(|record| (entry, record))
                })
                .find(|(_, record)| record.matches_plan(plan) && record.attempt == Some(2));
            return PriorSendState::Exhausted {
                failed_at_ms: failure
                    .as_ref()
                    .and_then(|(entry, record)| {
                        record
                            .failed_at_ms
                            .or_else(|| u64::try_from(entry.at.timestamp_millis()).ok())
                    })
                    .unwrap_or(at),
                error: failure
                    .and_then(|(_, record)| record.error)
                    .unwrap_or_else(|| {
                        "the second attempt was claimed but its outcome was not recorded".into()
                    }),
            };
        }
    }
    let mut failures = Vec::new();
    for entry in history
        .iter()
        .filter(|entry| entry.event == CI_CHECK_RERUN_SEND_FAILED_EVENT)
    {
        let Some(record) = CiCheckRerunSendFailedRecord::from_history_note(entry.note.as_deref())
        else {
            continue;
        };
        if record.matches_plan(plan) {
            let failed_at_ms = record
                .failed_at_ms
                .unwrap_or_else(|| u64::try_from(entry.at.timestamp_millis()).unwrap_or(0));
            failures.push((
                record.attempt.unwrap_or(1),
                failed_at_ms,
                record.error.unwrap_or_default(),
            ));
        }
    }
    if failures.is_empty() {
        return PriorSendState::None;
    }
    if failures.len() >= usize::try_from(MAX_RERUN_SEND_ATTEMPTS).unwrap_or(2)
        || failures
            .iter()
            .any(|(attempt, _, _)| *attempt >= MAX_RERUN_SEND_ATTEMPTS)
    {
        let (_, failed_at_ms, error) = failures
            .into_iter()
            .max_by_key(|(attempt, time, _)| (*attempt, *time))
            .unwrap_or_default();
        return PriorSendState::Exhausted {
            failed_at_ms,
            error,
        };
    }
    let (_, failed_at_ms, error) = failures.remove(0);
    PriorSendState::FailedOnce {
        failed_at_ms,
        error,
    }
}

/// Redact before collapsing whitespace and truncating on a UTF-8 boundary so a
/// secret crossing a line break or the byte bound cannot leak a prefix.
fn bounded_rerun_send_error(raw: &str) -> String {
    let mut text = redact_all_and_home(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.len() > MAX_RERUN_SEND_ERROR_BYTES {
        let mut end = MAX_RERUN_SEND_ERROR_BYTES - 3;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("...");
    }
    text
}

/// Stop message for an unconfirmed rerun after observing both requests.
/// Names the rerun and its next step without blaming the branch's parent.
pub(super) fn rerun_send_failed_stop(plan: &CiRerunPlan, error: &str) -> String {
    format!(
        "failed-jobs rerun for workflow run {} attempt {} on PR #{} (head {}) has an unknown outcome \
         after up to {MAX_RERUN_SEND_ATTEMPTS} attempts to send (last error: {error}); a refusal may have prevented a request; next step: inspect \
         the workflow run on GitHub, start the failed jobs again if needed, then retry the landing; \
         the last attempt may have started it",
        plan.run_id, plan.run_attempt, plan.pr_number, plan.head_sha
    )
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
