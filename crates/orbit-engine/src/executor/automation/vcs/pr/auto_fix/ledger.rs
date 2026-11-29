use std::collections::BTreeSet;

use orbit_common::OrbitError;
use orbit_types::task::TaskDecision;
use orbit_types::workflow::{
    PR_AUTO_FIX_BASE_RED_EVENT, PR_AUTO_FIX_HEAD_FAILURE_EVENT, PR_AUTO_FIX_READ_DEFERRED_EVENT,
    PrAutoFixBaseRed, PrAutoFixBlocker, PrAutoFixHeadFailure, PrAutoFixReadDeferral,
};
use serde_json::{Value, json};

use crate::context::{ReviewGate, RunLifecycle, TaskAutomationUpdate};

use super::super::super::push::record_published_pr_head;
use super::super::super::retry_lineage::{LineageStep, LineageStop, RetryLineage};
use super::{admission, verdict};

/// A resume has a new execution identity while successful push checkpoints
/// retain the source head. Only the host's durable, same-job retry ancestry
/// transfers repair authority; input/checkpoint claims do not supply it.
/// Direct activity calls without a stored run retain current-run authority.
pub(super) fn repair_ledger_runs<H: RunLifecycle + ?Sized>(
    host: &H,
    run_id: &str,
) -> Result<BTreeSet<String>, OrbitError> {
    let mut runs = BTreeSet::from([run_id.to_string()]);
    let Some(current) = host.get_job_run(run_id)? else {
        return Ok(runs);
    };
    if current.run_id != run_id {
        return Err(OrbitError::Execution(
            "auto_fix: execution identity differs; refusing inherited repair authority".into(),
        ));
    }
    let mut lineage = RetryLineage::same_job(&current).checking_identity();
    let refusal = loop {
        match lineage.step(host)? {
            LineageStep::Ancestor(parent_id, _) => {
                if !runs.insert(parent_id) {
                    break "cyclic retry lineage";
                }
            }
            LineageStep::Stop(LineageStop::Root) => return Ok(runs),
            LineageStep::Stop(LineageStop::Cycle) => break "cyclic retry lineage",
            LineageStep::Stop(LineageStop::Missing(_)) => break "retry ancestor is missing",
            LineageStep::Stop(LineageStop::CrossJob { .. } | LineageStop::IdentityMismatch) => {
                break "retry ancestor identity differs";
            }
            LineageStep::Stop(LineageStop::Bound) => break "retry lineage exceeds its bound",
        }
    };
    Err(OrbitError::Execution(format!(
        "auto_fix: {refusal}; refusing inherited repair authority"
    )))
}

/// Retain the failed and passing exact-head evidence before refreshing.
pub(in crate::executor::automation::vcs::pr) fn record_landed_repair<
    H: RunLifecycle + ReviewGate + ?Sized,
>(
    host: &H,
    auto_fix: &admission::AutoFix,
    pr_number: &str,
    evidence: &Value,
) -> Result<(), OrbitError> {
    let pr = if !pr_number.is_empty() {
        pr_number
    } else {
        evidence["pr_number"].as_str().unwrap_or_default()
    };
    let head = evidence["failed_head"]
        .as_str()
        .ok_or_else(|| verdict::stopped(pr, "missing failed head"))?;
    retain(
        host,
        auto_fix,
        pr,
        &format!("auto-fix/{}/landed-{head}.json", auto_fix.run_id),
        evidence,
    )?;
    record_base_path(host, auto_fix, "pr_auto_fix_base_refresh", evidence)
}

/// Reserve a base refresh separately from agent repair attempts. A previous
/// reservation never authorizes another rewrite, including after interruption.
pub(in crate::executor::automation::vcs::pr) fn reserve_base_refresh<H: ReviewGate + ?Sized>(
    host: &H,
    auto_fix: &admission::AutoFix,
    candidate: &orbit_types::workflow::handoff::HandoffCandidate,
    deadline_ms: u64,
    evidence: &Value,
) -> Result<(), OrbitError> {
    use orbit_types::workflow::{PrBaseUpdateAdmission, PrBaseUpdateReservation};
    let request = PrBaseUpdateReservation {
        execution: auto_fix.run_id.clone(),
        repository: candidate.repository.clone(),
        pr_number: match candidate.delivery {
            orbit_types::workflow::handoff::HandoffDelivery::PullRequest { number } => {
                number.to_string()
            }
            _ => {
                return Err(verdict::stopped_without_pr(
                    "base refresh requires a pull request",
                ));
            }
        },
        head_sha: evidence["failed_head"].as_str().unwrap_or_default().into(),
        head_branch: candidate.source_branch.clone(),
        base_branch: candidate.base_branch.clone(),
        base_sha: evidence["landed_base"].as_str().unwrap_or_default().into(),
        deadline_ms,
        evidence: json!({"cause":"auto_fix_landed", "checks":evidence}),
    };
    match host.admit_pr_base_update(&auto_fix.task_ids, &request)? {
        PrBaseUpdateAdmission::Reserved => Ok(()),
        PrBaseUpdateAdmission::Observe(_) => Err(verdict::stopped(
            &request.pr_number,
            "the base refresh was already reserved; no second branch rewrite is allowed",
        )),
        PrBaseUpdateAdmission::Refused(why) => {
            Err(verdict::stopped(&request.pr_number, &why.to_string()))
        }
    }
}

/// Record a base decision once per exact evidence on every owning task;
/// repeated known-red polls do not flood history.
pub(in crate::executor::automation::vcs::pr) fn record_base_path<H: RunLifecycle + ?Sized>(
    host: &H,
    auto_fix: &admission::AutoFix,
    event: &str,
    evidence: &Value,
) -> Result<(), OrbitError> {
    let note = serde_json::to_string(evidence)
        .map_err(|error| OrbitError::Execution(error.to_string()))?;
    append_history_note(host, auto_fix, event, &note, None, &|entry| {
        entry.note.as_deref() == Some(note.as_str())
    })
}

/// Persist the inherited-failure hold: a one-line note and the full record as
/// the decision. A hold already recorded for the same failed head, landed
/// base and failing checks, in any storage shape, is not recorded again when
/// it already retains every proof the record carries, nor is a re-read whose
/// proven failures an earlier hold on that head and base already retains. A
/// minimal hold never stands in for the proven failure on the same base, and a
/// hold never stands in for a check or proof it did not carry: a later
/// normalized signature or decisive base commit for the same check is new
/// proof, and the evidence-bearing record is written after it.
pub(in crate::executor::automation::vcs::pr) fn record_base_red<H: RunLifecycle + ?Sized>(
    host: &H,
    auto_fix: &admission::AutoFix,
    record: &PrAutoFixBaseRed,
) -> Result<(), OrbitError> {
    append_history_note(
        host,
        auto_fix,
        PR_AUTO_FIX_BASE_RED_EVENT,
        &record.history_note(),
        Some(TaskDecision::PrAutoFixBaseRed(record.clone())),
        &|entry| {
            PrAutoFixBaseRed::from_entry(entry).is_some_and(|held| {
                (held.same_hold(record) && held.covers_failures(record))
                    || (held.failed_head == record.failed_head
                        && held.landed_base.is_some()
                        && held.landed_base == record.landed_base
                        && (!record.retains_failure_evidence()
                            || (held.retains_failure_evidence() && held.covers_failures(record))))
            })
        },
    )
}

/// Persist the failure an admitted check repair was handed: a one-line note
/// and the full record as the decision, once per identical record.
pub(in crate::executor::automation::vcs::pr) fn record_head_failure<H: RunLifecycle + ?Sized>(
    host: &H,
    auto_fix: &admission::AutoFix,
    record: &PrAutoFixHeadFailure,
) -> Result<(), OrbitError> {
    append_history_note(
        host,
        auto_fix,
        PR_AUTO_FIX_HEAD_FAILURE_EVENT,
        &record.history_note(),
        Some(TaskDecision::PrAutoFixHeadFailure(record.clone())),
        &|entry| PrAutoFixHeadFailure::from_entry(entry).is_some_and(|seen| seen == *record),
    )
}

/// Record one throttled-read wait: a one-line note and the record as the
/// decision. An identical record is not written again, so a resume does not
/// rewrite a decision-less history entry.
pub(in crate::executor::automation::vcs::pr) fn record_read_deferral<H: RunLifecycle + ?Sized>(
    host: &H,
    auto_fix: &admission::AutoFix,
    deferral: &PrAutoFixReadDeferral,
) -> Result<(), OrbitError> {
    append_history_note(
        host,
        auto_fix,
        PR_AUTO_FIX_READ_DEFERRED_EVENT,
        &deferral.history_note(),
        Some(TaskDecision::PrAutoFixReadDeferred(deferral.clone())),
        &|entry| PrAutoFixReadDeferral::from_entry(entry).is_some_and(|seen| seen == *deferral),
    )
}

fn append_history_note<H: RunLifecycle + ?Sized>(
    host: &H,
    auto_fix: &admission::AutoFix,
    event: &str,
    note: &str,
    decision: Option<TaskDecision>,
    already_recorded: &dyn Fn(&orbit_types::task::TaskHistoryEntry) -> bool,
) -> Result<(), OrbitError> {
    for task in &auto_fix.task_ids {
        if host
            .get_task_history(task)?
            .iter()
            .any(|entry| entry.event == event && already_recorded(entry))
        {
            continue;
        }
        host.apply_task_automation_update(
            task,
            TaskAutomationUpdate {
                append_history: vec![
                    orbit_types::task::TaskHistoryEntry::new(chrono::Utc::now(), "system", event)
                        .with_note(Some(note.to_owned()))
                        .with_decision(decision.clone()),
                ],
                ..TaskAutomationUpdate::default()
            },
        )?;
    }
    Ok(())
}

/// Retain the authenticated check annotations a repair of `head` relies on,
/// before it is admitted. A repeated read of the same head replaces them.
pub(super) fn record_check_annotations<H: RunLifecycle + ReviewGate + ?Sized>(
    host: &H,
    auto_fix: &admission::AutoFix,
    pr_number: &str,
    head: &str,
    annotations: Vec<Value>,
) -> Result<(), OrbitError> {
    retain(
        host,
        auto_fix,
        pr_number,
        &format!("auto-fix/{}/check-annotations-{head}.json", auto_fix.run_id),
        &json!({"pr": pr_number, "failed_head": head, "checks": annotations}),
    )
}

/// Attach `evidence`, redacted, to the owning run of the primary task at
/// `path`. A task with no owning run stops with `missing_owner_reason`.
pub(in crate::executor::automation::vcs::pr) fn attach_evidence<
    H: RunLifecycle + ReviewGate + ?Sized,
>(
    host: &H,
    auto_fix: &admission::AutoFix,
    pr_number: &str,
    missing_owner_reason: &str,
    path: &str,
    evidence: &Value,
) -> Result<(), OrbitError> {
    let primary = auto_fix.primary_task()?;
    let owner_run = host
        .get_task(primary)?
        .job_run_id
        .ok_or_else(|| verdict::stopped(pr_number, missing_owner_reason))?;
    let evidence = orbit_common::security::redaction::redact_all_json(evidence.clone());
    host.attach_task_validation_log(
        primary,
        &owner_run,
        path,
        serde_json::to_vec(&evidence).map_err(|error| OrbitError::Execution(error.to_string()))?,
    )
}

fn retain<H: RunLifecycle + ReviewGate + ?Sized>(
    host: &H,
    auto_fix: &admission::AutoFix,
    pr_number: &str,
    path: &str,
    evidence: &Value,
) -> Result<(), OrbitError> {
    attach_evidence(
        host,
        auto_fix,
        pr_number,
        "missing owning run",
        path,
        evidence,
    )
}

/// Record a head this run published on the pull request.
pub(in crate::executor::automation::vcs::pr) fn record_published_repair<
    H: RunLifecycle + ?Sized,
>(
    host: &H,
    auto_fix: &admission::AutoFix,
    pr_number: &str,
    from_head_sha: &str,
    to_head_sha: &str,
    blocker: PrAutoFixBlocker,
) -> Result<(), OrbitError> {
    record_published_pr_head(
        host,
        auto_fix.primary_task()?,
        &auto_fix.run_id,
        pr_number,
        from_head_sha,
        to_head_sha,
        blocker,
    )
}
