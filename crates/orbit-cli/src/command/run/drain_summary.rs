//! Terminal rendering of drain leaves, admission passes, approvals and the
//! standing drain intent.

use orbit_core::app::drain::{ReadinessApprovalReport, ReadinessRuntime};
use orbit_core::app::run::{
    DrainAdmissionsStopIntent, DrainLeafSummary, WaitingBacklog, WaitingTask, waiting_backlog,
};
use orbit_types::workflow::{
    DrainAdmissionPass, DrainApprovalReport, JobRunState, ResourceThrottle,
};

use super::format::{
    WaitView, WaitingTaskFormatter, shows_detail_inline, summarize_error_message, waiting_reason,
};
use crate::output::common::color;
use crate::output::common::timestamp::short_utc;

/// Consecutive idle owner answers after which a pull drain says why it
/// claims nothing, rather than leaving the per-task lines to be added up.
const IDLE_SUMMARY_PASSES: u32 = 3;

/// Where an approval report is shown, which decides its wording.
pub(super) enum ApprovalView<'a> {
    /// `run show`: what the drain recorded, with each held task's blockers.
    DrainRun(&'a WaitingTaskFormatter),
    /// `run readiness`: the totals beside the tasks still awaiting a pilot, and
    /// only the holds whose evidence an operator acts on.
    Readiness(&'a ReadinessApprovalReport),
}

/// Which read of the standing drain intent a line reports.
pub(super) enum DrainIntentView<'a> {
    /// The intent as it stands now.
    Current(&'a ReadinessRuntime),
    /// The intent after an `orbit run auto --stop` request.
    AfterStop(&'a DrainAdmissionsStopIntent),
}

/// The `Leaves:` line, then a warning per failed or starved outcome.
pub(super) fn leaf_lines(
    summary: &DrainLeafSummary,
    drain_state: JobRunState,
    formatter: &WaitingTaskFormatter,
) -> Vec<String> {
    use crate::output::common::color::bold;
    let mut lines = vec![format!(
        "{} admitted={} succeeded={} failed={} running={} cancelled={}{}{}{}",
        bold("Leaves:"),
        summary.admitted,
        summary.succeeded,
        summary.failed,
        summary.running,
        summary.cancelled,
        if summary.held > 0 {
            format!(" held={}", summary.held)
        } else {
            String::new()
        },
        if summary.unreadable > 0 {
            format!(" unreadable={}", summary.unreadable)
        } else {
            String::new()
        },
        if summary.held_in_review > 0 {
            format!(" held_in_review={}", summary.held_in_review)
        } else {
            String::new()
        },
    )];
    if summary.held_in_review > 0 {
        lines.push(format!(
            "{} {}",
            bold("Held in review:"),
            summary.held_in_review
        ));
        let breakdown = summary
            .held_in_review_by_reason
            .iter()
            .map(|(reason, ids)| format!("{reason}={} {}", ids.len(), ids.join(",")))
            .collect::<Vec<_>>()
            .join("; ");
        if !breakdown.is_empty() {
            lines.push(format!("  {breakdown}"));
        }
        for leaf in &summary.held_leaves {
            for task in &leaf.tasks {
                let pr = task
                    .pr_number
                    .as_deref()
                    .map(|number| format!(" pr={number}"))
                    .unwrap_or_default();
                let matched = task
                    .matched
                    .as_deref()
                    .map(|value| format!(" matched={value}"))
                    .unwrap_or_default();
                lines.push(format!(
                    "  {} task={} {} {} run={}{pr}{matched}",
                    leaf.run_id, task.task_id, task.hold, task.reason, task.delivery_run_id
                ));
            }
        }
    }
    if let Some(capacity) = &summary.capacity {
        lines.push(format!(
            "{} occupied={} inherited={} limit={} (last admission pass {})",
            bold("Capacity:"),
            capacity.active_leaf_runs,
            capacity.inherited_leaf_runs,
            capacity.max_active_leaf_runs,
            summary
                .waiting
                .recorded_at
                .map(short_utc)
                .unwrap_or_default(),
        ));
    }
    if summary.has_failed_leaves() {
        let note = if drain_state == JobRunState::Success {
            " (the drain's own `success` only means the sequencer finished; it is not a leaf outcome)"
        } else {
            ""
        };
        lines.push(format!(
            "{} {} of {} leaves failed{note}",
            bold("WARNING:"),
            summary.failed_leaves.len(),
            summary.admitted,
        ));
        for leaf in &summary.failed_leaves {
            // One run id per failure: the root-cause run the retry would
            // resume, not the drain's wrapper leaf. `resume_hint` on a
            // resumable run's own header is a different line and stays;
            // a finished drain never prints it.
            let run_id = leaf.resume_run_id.as_deref().unwrap_or(&leaf.run_id);
            let tasks = if leaf.task_ids.is_empty() {
                "-".to_string()
            } else {
                leaf.task_ids
                    .iter()
                    .map(|id| formatter.task_with_status(id))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            lines.push(format!(
                "  Failed leaf {run_id} task={tasks} state={} error={}",
                leaf.state,
                summarize_error_message(leaf.error.as_deref()),
            ));
            // Keep the retry only while a named task is still blocked, or
            // its status cannot be read. A task readmitted or completed
            // has left `blocked`, and the historical leaf must not advise
            // resuming it.
            let retry = leaf.task_ids.is_empty()
                || leaf
                    .task_ids
                    .iter()
                    .any(|id| formatter.retry_still_applies(id));
            if retry {
                lines.push(match &leaf.resume_run_id {
                    Some(resume) => format!(
                        "    retry: `orbit job resume {resume}` (or move the task back to backlog)"
                    ),
                    None => "    retry: move the task back to backlog".to_string(),
                });
            }
        }
    }
    if let Some(throttle) = summary.waiting.resource_throttle.as_ref() {
        lines.push(throttle_line(throttle, summary.waiting.recorded_at));
    }
    if let Some(approvals) = &summary.approvals {
        lines.extend(approval_lines(
            approvals,
            &ApprovalView::DrainRun(formatter),
        ));
    }
    lines.extend(waiting_lines(&summary.waiting, formatter));
    lines
}

/// The `Still waiting:` block, and for a pull drain that has found nothing
/// claimable here several passes running, the `idle:` line that says why.
fn waiting_lines(waiting: &WaitingBacklog, formatter: &WaitingTaskFormatter) -> Vec<String> {
    use crate::output::common::color::bold;
    if !waiting.has_starved_tasks() {
        return Vec::new();
    }
    // A pull drain's lists are the owner's last answer. A local drain
    // dates them only when it deferred a pass on a busy lock, which keeps
    // the last completed pass's lists.
    let answered = waiting
        .waiting_recorded_at
        .map(|answered| {
            let at = short_utc(answered);
            if waiting.deferred_in_queued {
                format!(" (as of the last completed pass at {at})")
            } else {
                format!(" (the owner answered {at})")
            }
        })
        .unwrap_or_default();
    let mut lines = vec![format!(
        "{} {} admissible, {} deferred and {} excluded backlog task(s) were never started at the last pass{answered}",
        bold("Still waiting:"),
        waiting.queued_for_header(),
        waiting.deferred_count(),
        waiting.excluded_total,
    )];
    for task in &waiting.deferred {
        lines.push(format!(
            "  {}",
            waiting_line(task, "context_lock_conflict", formatter)
        ));
    }
    let deferred_listed = waiting.deferred.len() as u64;
    if waiting.deferred_count() > deferred_listed {
        lines.push(format!(
            "  ... and {} more deferred",
            waiting.deferred_count() - deferred_listed
        ));
    }
    for task in &waiting.excluded {
        lines.push(format!("  {}", waiting_line(task, "excluded", formatter)));
    }
    let listed = waiting.excluded.len() as u64;
    if waiting.excluded_total > listed {
        lines.push(format!(
            "  ... and {} more excluded",
            waiting.excluded_total - listed
        ));
    }
    if let Some(line) = idle_line(waiting) {
        lines.push(line);
    }
    lines
}

fn idle_line(waiting: &WaitingBacklog) -> Option<String> {
    let kept_off: u64 = waiting.by_reason.values().sum();
    if waiting.idle_passes < IDLE_SUMMARY_PASSES || kept_off == 0 {
        return None;
    }
    let mut by_count = waiting.by_reason.iter().collect::<Vec<_>>();
    by_count.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    let causes = by_count
        .into_iter()
        .map(|(reason, count)| format!("{count} {}", kept_off_cause(reason)))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "  idle: {kept_off} backlog task(s) kept off this host for {} consecutive passes ({causes})",
        waiting.idle_passes,
    ))
}

/// What a pull drain's reason code says about the tasks it counts.
fn kept_off_cause(reason: &str) -> &str {
    match reason {
        "context_lock_conflict" => "footprint holds",
        "dependency_not_done" | "unmet_dependency" => "unmet dependencies",
        "host_os_mismatch" => "for another OS",
        "host_labels_missing" => "needing a host with other capability labels",
        "browser_kit_missing" => "needing a host with the browser kit",
        "native_os_required" => "needing native evidence from another OS",
        "unverified_review_finding" => "review findings awaiting verification",
        "crew_unavailable" => "needing a crew this host cannot run",
        "provider_limit" => "waiting for a provider usage limit to reset",
        "owner_hold" => "held on the owner",
        "scheduled" => "scheduled for later",
        "invalid_candidate" => "invalid",
        other => other,
    }
}

/// An `--approve-proposed` drain's approvals so far, and why the remaining
/// proposed tasks are held [ORB-14117]. `run show` lists each held task with
/// its reason; readiness lists the ones task-pilot verified as already fixed,
/// with the pilot's evidence, and the findings behind a warnings hold.
pub(super) fn approval_lines(report: &DrainApprovalReport, view: &ApprovalView<'_>) -> Vec<String> {
    let held_by_reason = if report.held_by_reason.is_empty() {
        String::new()
    } else {
        format!(
            " ({})",
            report
                .held_by_reason
                .iter()
                .map(|(reason, count)| format!("{reason}={count}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let closed = if report.closed_total > 0 {
        format!("; {} closed as already fixed", report.closed_total)
    } else {
        String::new()
    };
    let mut lines = Vec::new();
    match view {
        ApprovalView::DrainRun(formatter) => {
            let closed = if closed.is_empty() {
                closed
            } else {
                format!("{closed} ({})", report.closed.join(", "))
            };
            lines.push(format!(
                "{} {} proposed task(s) moved to backlog{closed}; {} held{held_by_reason}",
                color::bold("Approved:"),
                report.approved_total,
                report.held_total,
            ));
            for held in &report.held {
                let task = WaitingTask {
                    task_id: held.task_id.clone(),
                    reason: held.reason.clone(),
                    blocked_by: held.blocked_by.clone(),
                    detail: held.detail.clone(),
                };
                lines.push(format!("  {}", waiting_line(&task, "held", formatter)));
                for finding in &held.findings {
                    lines.push(format!("    {}: {}", finding.kind, finding.text));
                }
            }
            let listed = report.held.len() as u64;
            if report.held_total > listed {
                lines.push(format!(
                    "  ... and {} more held",
                    report.held_total - listed
                ));
            }
        }
        ApprovalView::Readiness(approvals) => {
            lines.push(format!(
                "Proposed approval: {} approved by drain {}{closed}; {} awaiting pilot; {} held{held_by_reason}.",
                report.approved_total,
                approvals.drain_run_id,
                approvals.awaiting_pilot,
                report.held_total,
            ));
            for held in &report.held {
                match held.reason.as_deref() {
                    Some("pilot_verified_no_diff") => lines.push(format!(
                        "  Task {}: pilot_verified_no_diff ({})",
                        held.task_id,
                        held.detail.as_deref().unwrap_or("no evidence recorded"),
                    )),
                    Some("warnings") => lines.extend(
                        held.findings
                            .iter()
                            .filter(|finding| !finding.text.is_empty())
                            .map(|finding| {
                                format!(
                                    "  Task {}: {}: {}",
                                    held.task_id, finding.kind, finding.text
                                )
                            }),
                    ),
                    _ => {}
                }
            }
        }
    }
    lines
}

/// The standing drain intent [ORB-25965]: who paused it and when, or who last
/// started a drain by hand. After a stop request the line also says whether
/// that request changed it.
pub(super) fn drain_intent_line(view: &DrainIntentView<'_>) -> String {
    let current = match view {
        DrainIntentView::Current(runtime) => match &runtime.drain_intent {
            Ok(current) => current.as_ref(),
            Err(error) => return format!("Drain intent: unreadable ({error})."),
        },
        DrainIntentView::AfterStop(intent) if intent.current.is_none() && !intent.current_known => {
            return "Drain intent state is unknown; pause status could not be confirmed."
                .to_string();
        }
        DrainIntentView::AfterStop(intent) => intent.current.as_ref(),
    };
    let Some(current) = current else {
        return match view {
            DrainIntentView::Current(_) => "Drain intent: off.".to_string(),
            DrainIntentView::AfterStop(_) => "Drain intent unchanged: off.".to_string(),
        };
    };
    let state = current.intent.as_str();
    let by = format!("by {} from {}", current.actor, current.source);
    match (view, state == "paused") {
        (DrainIntentView::Current(_), true) => {
            let reason = current
                .reason
                .as_deref()
                .map(|reason| format!(": {reason}"))
                .unwrap_or_default();
            format!(
                "Drain intent: paused {by} at {}{reason}.",
                short_utc(current.updated_at)
            )
        }
        (DrainIntentView::Current(_), false) => format!(
            "Drain intent: {state} (last started {by} at {}).",
            short_utc(current.updated_at)
        ),
        (DrainIntentView::AfterStop(intent), true) => match intent.changed {
            Some(true) => format!(
                "Drain intent is now paused (changed from {}; recorded {by}).",
                intent.previous.map_or("off", |state| state.as_str())
            ),
            Some(false) => format!("Drain intent was already paused (recorded {by})."),
            None => format!("Drain intent is now paused (previous state unknown; recorded {by})."),
        },
        (DrainIntentView::AfterStop(_), false) => {
            format!("Drain intent unchanged: {state} (last recorded {by}).")
        }
    }
}

/// The `Throttled:` line for a drain whose last pass host pressure held.
fn throttle_line(
    throttle: &ResourceThrottle,
    recorded_at: Option<chrono::DateTime<chrono::Utc>>,
) -> String {
    let at = recorded_at
        .map(|at| format!(" (last pass {})", short_utc(at)))
        .unwrap_or_default();
    format!(
        "{} {}{at}",
        color::bold("Throttled:"),
        throttle.hold_reason()
    )
}

/// The `Throttled:` line for a pull drain, which has no leaf summary of its
/// own: its owner orders the backlog [ORB-13901].
pub(super) fn pass_throttle_line(pass: &DrainAdmissionPass) -> Option<String> {
    pass.resource_throttle
        .as_ref()
        .map(|throttle| throttle_line(throttle, Some(pass.recorded_at)))
}

/// The `Requests held:` line for a pull drain whose last pass requested no
/// claim although its window was open, naming why: the breaker, a refused
/// settlement, the owner's probe or no runnable crew [ORB-15637].
pub(super) fn pass_refusal_line(pass: &DrainAdmissionPass) -> Option<String> {
    pass.admission_refusal.as_ref().map(|refusal| {
        format!(
            "{} {refusal} (last pass {})",
            color::bold("Requests held:"),
            short_utc(pass.recorded_at)
        )
    })
}

/// The `Still waiting:` lines for a pull drain, which has no leaf summary of
/// its own: they come from the owner's last answer, as the drain recorded it
/// [ORB-14475].
pub(super) fn pass_waiting_lines(
    pass: &DrainAdmissionPass,
    formatter: &WaitingTaskFormatter,
) -> Vec<String> {
    waiting_lines(&waiting_backlog(pass, false), formatter)
}

fn waiting_line(
    task: &WaitingTask,
    default_reason: &str,
    formatter: &WaitingTaskFormatter,
) -> String {
    let reason = waiting_reason(task.reason.as_deref().unwrap_or(default_reason));
    let mut line = format!("Task {}: {}", task.task_id, reason);
    line.push_str(&formatter.blockers(task));
    if shows_detail_inline(reason, WaitView::DrainPass)
        && let Some(detail) = &task.detail
    {
        match formatter.host_fleet(&task.task_id) {
            Some(fleet) => line.push_str(&format!(" ({detail}; {fleet})")),
            None => line.push_str(&format!(" ({detail})")),
        }
    }
    line
}
