use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::ExecutionClaimPhase;
use orbit_types::task::{TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::handoff::{
    EXTERNAL_MERGE_SETTLED_EVENT, HandoffAuthorizationSource, LANDING_COMPLETED_EVENT,
    LANDING_WAITING_FOR_BASE_EVENT,
};
use orbit_types::workflow::{
    self, CI_BASE_SUSPECT_EVENT, CI_BASE_SUSPECT_RECLASSIFIED_EVENT, CI_CHECK_RERUN_EVENT,
    CiBaseSuspectReclassification, CiBaseSuspectRecord, CiCheckRerunRecord, JobRunState,
    PR_AUTO_FIX_ADMITTED_EVENT, PR_AUTO_FIX_PUSHED_EVENT, PrAutoFixAttempt, PrAutoFixBaseRed,
    PrAutoFixPush, REVIEW_GATE_ARTIFACT, ReviewAttemptState, ReviewCertificate,
    UnmetCriteriaReport, current_completion_hold,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use crate::app::task::{self, STALLED_REVIEW_AFTER, TaskRow};
use crate::runtime::Stored;
use crate::runtime::task_pr_forge::ReviewDeliveryHead;

struct Stop {
    reason: String,
    at: DateTime<Utc>,
    owner_landing: bool,
}

type StalledOutcome = (
    &'static str,
    String,
    DateTime<Utc>,
    bool,
    Option<String>,
    Option<&'static str>,
);

#[derive(Default)]
pub(crate) struct ReviewDeliveryRead {
    pub(crate) stalled: BTreeMap<String, StalledReviewDelivery>,
    pub(super) cleared: BTreeSet<String>,
    /// Open heads without a projected stall, keyed by task and mapped to
    /// the latest observed push of the head ref.
    pub(super) unstalled: BTreeMap<String, Option<DateTime<Utc>>>,
    pub(crate) errors: Vec<(String, OrbitError)>,
}

pub(crate) struct StalledReviewDelivery {
    pub(crate) number: u64,
    pub(crate) since: DateTime<Utc>,
    pub(crate) head: ReviewDeliveryHead,
    pub(crate) reason: String,
    pub(crate) kind: &'static str,
    pub(crate) owner_landing: bool,
    pub(crate) run_id: Option<String>,
    pub(crate) run_state: Option<&'static str>,
}

impl StalledReviewDelivery {
    pub(crate) fn retry_landing(&self) -> bool {
        self.kind == "landing_stopped" && self.head.base_green
    }

    pub(super) fn projection(&self) -> Value {
        let mut projection = json!({
            "blocker": self.reason,
            "stalled_kind": self.kind,
            "head_sha": self.head.head_sha,
            "repairing": false,
            "pr_number": self.number.to_string(),
            "observed_at": self.since.to_rfc3339(),
            "as_of": self.head.observed_at.to_rfc3339(),
        });
        if let Some(run_id) = &self.run_id {
            projection["run_id"] = json!(run_id);
        }
        if let Some(run_state) = self.run_state {
            projection["run_state"] = json!(run_state);
        }
        projection
    }
}

pub(super) fn live_check_repair(row: &TaskRow, number: u64, head: &ReviewDeliveryHead) -> bool {
    head.pending_required_checks == Some(true)
        && row.history.iter().rev().any(|entry| {
            entry.event == CI_CHECK_RERUN_EVENT
                && head.activity_at.is_none_or(|activity| entry.at >= activity)
                && CiCheckRerunRecord::from_history_note(entry.note.as_deref()).is_some_and(
                    |receipt| {
                        receipt.head.as_deref() == Some(&head.head_sha)
                            && receipt.reran_pull_request()
                            && (receipt.pull_request_numbers().next().is_none()
                                || receipt.pull_request_numbers().any(|found| found == number))
                    },
                )
        })
}

pub(super) fn stalled_review(
    rt: &Stored,
    row: &TaskRow,
    number: u64,
    head: ReviewDeliveryHead,
    now: DateTime<Utc>,
) -> Result<Option<StalledReviewDelivery>, OrbitError> {
    let mut stop = latest_stop(&row.history, number, &head.head_sha);
    if stop.as_ref().is_some_and(|stop| stop.owner_landing)
        && completion_hold_blocks_retry(rt, row)?
    {
        stop = None;
    }
    let (kind, reason, since, owner_landing, run_id, run_state) = if let Some(stop) = stop {
        (
            "landing_stopped",
            stop.reason,
            stop.at,
            stop.owner_landing,
            None,
            None,
        )
    } else if head.mergeable == Some(false) || !head.failed_required_checks.is_empty() {
        let since = head.activity_at.ok_or_else(|| {
            OrbitError::Execution(format!(
                "GitHub did not establish when PR #{number}'s current head was pushed and checked"
            ))
        })?;
        if now - since < STALLED_REVIEW_AFTER {
            return Ok(None);
        }
        if head.mergeable == Some(false) {
            (
                "conflict",
                "Pull request conflicts with its base".into(),
                since,
                false,
                None,
                None,
            )
        } else {
            (
                "failed_checks",
                format!(
                    "Required checks failed: {}",
                    head.failed_required_checks.join(", ")
                ),
                since,
                false,
                None,
                None,
            )
        }
    } else if let Some(cancelled) = cancelled_before_review(rt, row, &head, now)? {
        cancelled
    } else {
        return Ok(None);
    };
    Ok(Some(StalledReviewDelivery {
        number,
        since,
        head,
        reason,
        kind,
        owner_landing,
        run_id,
        run_state,
    }))
}

fn cancelled_before_review(
    rt: &Stored,
    row: &TaskRow,
    head: &ReviewDeliveryHead,
    now: DateTime<Utc>,
) -> Result<Option<StalledOutcome>, OrbitError> {
    if head.is_draft == Some(true)
        || row.task.hold.is_some()
        || current_completion_hold(row.task.status, &row.history).is_some()
        || !matches!(UnmetCriteriaReport::current_unmet(&row.history), Ok(None))
    {
        return Ok(None);
    }
    let Some(run) = super::query::newest_delivery_run(rt, &row.task.id)? else {
        return Ok(None);
    };
    let (run_state, reason) = match run.state {
        JobRunState::Cancelled => (
            "cancelled",
            "Delivery was cancelled before its review finished".to_owned(),
        ),
        JobRunState::Interrupted => (
            "interrupted",
            "Delivery was interrupted before its review finished".to_owned(),
        ),
        _ => return Ok(None),
    };
    let since = run.finished_at.unwrap_or_else(|| run.recency_at());
    if now - since < STALLED_REVIEW_AFTER {
        return Ok(None);
    }
    if head_has_review_or_active_attempt(rt, row, &head.head_sha, &run.run_id)? {
        return Ok(None);
    }
    Ok(Some((
        "delivery_cancelled",
        reason,
        since,
        false,
        Some(run.run_id),
        Some(run_state),
    )))
}

fn head_has_review_or_active_attempt(
    rt: &Stored,
    row: &TaskRow,
    head_sha: &str,
    cancelled_run_id: &str,
) -> Result<bool, OrbitError> {
    let workspace_id = rt.base().workspace_id()?;
    let store = rt.sqlite_store()?;
    let has_open_attempt = |ledger: &workflow::ReviewLedger| {
        ledger.attempts.iter().any(|attempt| {
            matches!(attempt.state, ReviewAttemptState::Open) || attempt.reviewer_running.is_some()
        })
    };
    let has_open_holder = |run_id: &str| -> Result<bool, OrbitError> {
        let ledgers = store
            .read()
            .and_then(|snapshot| snapshot.review().ledgers_held_by(&workspace_id, run_id))?;
        Ok(ledgers.iter().any(has_open_attempt))
    };
    if has_open_holder(cancelled_run_id)? {
        return Ok(true);
    }
    if let Some(bound_run_id) = row.task.job_run_id.as_deref()
        && bound_run_id != cancelled_run_id
        && has_open_holder(bound_run_id)?
    {
        return Ok(true);
    }
    if row
        .artifacts
        .iter()
        .any(|file| file.path == REVIEW_GATE_ARTIFACT)
        && let Some(artifact) = task::get_task_artifact(rt, &row.task.id, REVIEW_GATE_ARTIFACT)?
    {
        let certificate: ReviewCertificate =
            serde_json::from_slice(&artifact.content).map_err(|error| {
                OrbitError::Execution(format!("decode review certificate: {error}"))
            })?;
        if certificate.final_candidate.commit == head_sha {
            return Ok(true);
        }
        if let Some(ledger) = store.read().and_then(|snapshot| {
            snapshot
                .review()
                .ledger(&workspace_id, &certificate.lineage_key)
        })? && has_open_attempt(&ledger)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn completion_hold_blocks_retry(rt: &Stored, row: &TaskRow) -> Result<bool, OrbitError> {
    let Some(hold) = current_completion_hold(row.task.status, &row.history) else {
        return Ok(false);
    };
    let coordination = rt.stores().task_coordination();
    let Some(claim) = coordination
        .observe_task_execution_claims(&row.task.id)?
        .into_iter()
        .find(|claim| claim.claim.phase == ExecutionClaimPhase::HandedOff)
    else {
        return Ok(false);
    };
    // Retry may reconcile a merge that was already sent.
    if claim.unresolved_merge_intent.is_some() {
        return Ok(false);
    }
    let Some(accepted) = coordination.observe_accepted_handoff(&claim.claim.claim_id)? else {
        return Ok(true);
    };
    // An unreadable authorization is not an approval. A dashboard approval of
    // this exact hold is a separate row; the policy source stays in place, and
    // a later hold is still unanswered.
    let Ok(authorization) = coordination.observe_current_landing_authorization(&accepted) else {
        return Ok(true);
    };
    if matches!(authorization.source, HandoffAuthorizationSource::Operator) {
        return Ok(false);
    }
    let approved = coordination
        .observe_approved_completion_hold(&authorization)
        .ok()
        .flatten();
    Ok(approved.as_ref() != Some(hold))
}

fn latest_stop(history: &[TaskHistoryEntry], number: u64, head: &str) -> Option<Stop> {
    let pr = number.to_string();
    let mut reclassified = Vec::<CiBaseSuspectReclassification>::new();
    for entry in history.iter().rev() {
        match entry.event.as_str() {
            "landing_stopped" | LANDING_WAITING_FOR_BASE_EVENT => {
                let note = entry.note.as_deref().filter(|note| !note.trim().is_empty());
                return Some(Stop {
                    reason: note.unwrap_or("Owner landing stopped").to_owned(),
                    at: entry.at,
                    owner_landing: true,
                });
            }
            CI_BASE_SUSPECT_EVENT => {
                if let Some(record) = CiBaseSuspectRecord::from_history_note(entry.note.as_deref())
                    && record.head.as_deref() == Some(head)
                    && (record.pull_request_numbers().next().is_none()
                        || record.pull_request_numbers().any(|found| found == number))
                    && !reclassified.iter().any(|later| {
                        record.check.as_deref() == Some(&later.check)
                            && record.signature.as_deref() == Some(&later.signature)
                    })
                {
                    let reason = record.reason.unwrap_or_else(|| {
                        format!(
                            "Landing held on a possible base failure ({})",
                            record.check.as_deref().unwrap_or("required check")
                        )
                    });
                    return Some(Stop {
                        reason,
                        at: entry.at,
                        owner_landing: false,
                    });
                }
            }
            CI_BASE_SUSPECT_RECLASSIFIED_EVENT => {
                if let Some(record) =
                    CiBaseSuspectReclassification::from_history_note(entry.note.as_deref())
                    && record.head == head
                    && record.pr_number.is_none_or(|found| found == number)
                {
                    reclassified.push(record);
                }
            }
            workflow::PR_AUTO_FIX_BASE_RED_EVENT => {
                if let Some(record) = PrAutoFixBaseRed::from_entry(entry)
                    && record.failed_head == head
                {
                    return Some(Stop {
                        reason: record
                            .reason
                            .clone()
                            .unwrap_or_else(|| record.history_note()),
                        at: entry.at,
                        owner_landing: false,
                    });
                }
            }
            PR_AUTO_FIX_ADMITTED_EVENT => {
                if PrAutoFixAttempt::from_entry(entry)
                    .is_some_and(|attempt| attempt.pr_number == pr)
                {
                    return None;
                }
            }
            PR_AUTO_FIX_PUSHED_EVENT => {
                if entry
                    .note
                    .as_deref()
                    .and_then(|note| serde_json::from_str::<PrAutoFixPush>(note).ok())
                    .is_some_and(|push| push.pr_number == pr)
                {
                    return None;
                }
            }
            "landing_dispatched"
            | "landing_retry_reserved"
            | LANDING_COMPLETED_EVENT
            | EXTERNAL_MERGE_SETTLED_EVENT => return None,
            _ => {}
        }
        if entry.to_status == Some(TaskStatus::Review) && entry.from_status != entry.to_status {
            return None;
        }
    }
    None
}
