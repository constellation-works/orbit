//! A task sitting in review because delivery held, or because a completion
//! rule held it. Read-only: derived from the task, its history and the newest
//! delivery run. No forge read, no transition, no resume.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, CompletionHold, DeliveryRefusal, JobRun, JobRunState,
    current_completion_hold,
};

use crate::app::run::newest_single_task_delivery_run;
use crate::runtime::Stored;

/// Which hold is keeping the task in review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewHoldKind {
    /// A `[[completion.hold]]` rule is still current.
    CompletionHold,
    /// The newest delivery run ended `held` on a `delivery_*` refusal.
    DeliveryHold,
}

impl ReviewHoldKind {
    /// `waiting_on` value and the drain summary's hold label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CompletionHold => "completion_hold",
            Self::DeliveryHold => "delivery_hold",
        }
    }
}

/// One current review hold an operator should see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewHold {
    /// Delivery refusal or completion rule.
    pub kind: ReviewHoldKind,
    /// The `delivery_*` code, when `kind` is a delivery hold.
    pub code: Option<String>,
    /// The completion-hold rule label, when `kind` is a completion hold.
    pub rule: Option<String>,
    /// The completion-hold field that matched.
    pub field: Option<String>,
    /// The configured value that matched.
    pub pattern: Option<String>,
    /// What the completion rule matched.
    pub matched: Option<String>,
    /// The held delivery run, or the run that recorded the completion hold.
    pub run_id: String,
    /// The task's pull-request number, when it has one.
    pub pr_number: Option<String>,
    /// When the hold became current.
    pub since: DateTime<Utc>,
    /// One line naming the code, or the rule and its match.
    pub reason: String,
    /// The documented next step. Reading it changes nothing.
    pub next_summary: String,
}

impl ReviewHold {
    /// The command the next step names. A completion hold's command approves
    /// the task after the pull request is merged. Forge-observation and
    /// unsent merge quota holds resume their runs.
    #[must_use]
    pub fn next_command(&self, workspace_id: &str, task_id: &str) -> String {
        match self.kind {
            ReviewHoldKind::CompletionHold => {
                format!("orbit --workspace '{workspace_id}' task update {task_id} --approve")
            }
            ReviewHoldKind::DeliveryHold if self.resumes_completion() => {
                format!(
                    "orbit --workspace '{workspace_id}' job resume {}",
                    self.run_id
                )
            }
            ReviewHoldKind::DeliveryHold => {
                format!(
                    "orbit --workspace '{workspace_id}' run show {}",
                    self.run_id
                )
            }
        }
    }

    /// The MCP tool that performs the next step, when one does. A completion
    /// hold completes the task in review through `orbit.task.update`. A
    /// resumable delivery hold uses the resume tool. Other delivery holds show
    /// their runs.
    #[must_use]
    pub fn next_tool(&self) -> Option<&'static str> {
        match self.kind {
            ReviewHoldKind::CompletionHold => Some("orbit.task.update"),
            ReviewHoldKind::DeliveryHold if self.resumes_completion() => {
                Some("orbit.workflow.run.resume")
            }
            ReviewHoldKind::DeliveryHold => Some("orbit.workflow.run.show"),
        }
    }

    /// Input for [`Self::next_tool`], using the operation's canonical field
    /// names before family wrapping.
    #[must_use]
    pub fn next_input(&self, workspace_id: &str, task_id: &str) -> Option<serde_json::Value> {
        match self.kind {
            ReviewHoldKind::CompletionHold => Some(serde_json::json!({
                "id": task_id,
                "workspace": workspace_id,
                "status": "done",
            })),
            ReviewHoldKind::DeliveryHold => Some(serde_json::json!({
                "id": self.run_id,
                "workspace": workspace_id,
            })),
        }
    }

    fn resumes_completion(&self) -> bool {
        matches!(
            self.code
                .as_deref()
                .and_then(DeliveryRefusal::from_error_code),
            Some(DeliveryRefusal::ForgeObservationUnavailable | DeliveryRefusal::MergeQuotaUnsent)
        )
    }
}

/// The hold keeping `task` in review, if the operator should see one.
///
/// A live newest delivery run yields nothing here, so a review that is
/// still shipping is not reported as held. A `delivery_*` hold on that
/// newest run wins over a completion hold. Any other outcome, including
/// no delivery run, falls through to the current completion hold. A read
/// of the delivery run is returned as an error so the caller can degrade
/// rather than treat the task as clear.
pub fn current_review_hold(
    rt: &Stored,
    task: &Task,
    history: &[TaskHistoryEntry],
) -> Result<Option<ReviewHold>, OrbitError> {
    if task.status != TaskStatus::Review {
        return Ok(None);
    }
    let newest = newest_single_task_delivery_run(rt, &task.id)?;
    if newest.as_ref().is_some_and(delivery_run_is_live) {
        return Ok(None);
    }
    if let Some(run) = newest.as_ref()
        && let Some(refusal) = delivery_refusal_code(run)
    {
        let code = refusal.error_code();
        return Ok(Some(ReviewHold {
            kind: ReviewHoldKind::DeliveryHold,
            code: Some(code.to_string()),
            rule: None,
            field: None,
            pattern: None,
            matched: None,
            run_id: run.run_id.clone(),
            pr_number: task.github_pr_number().map(str::to_string),
            since: run.finished_at.unwrap_or(run.recency_at()),
            reason: code.to_string(),
            next_summary: refusal.operator_next_step(&run.run_id),
        }));
    }
    let Some(hold) = current_completion_hold(task.status, history) else {
        return Ok(None);
    };
    Ok(Some(ReviewHold {
        kind: ReviewHoldKind::CompletionHold,
        code: None,
        rule: Some(hold.rule.clone()),
        field: Some(hold.field.as_str().to_string()),
        pattern: Some(hold.pattern.clone()),
        matched: Some(hold.matched.clone()),
        run_id: hold.run_id.clone(),
        pr_number: task.github_pr_number().map(str::to_string),
        since: completion_recorded_at(history, hold).unwrap_or(task.updated_at),
        reason: hold.summary(),
        next_summary: "Merge the pull request and approve the task".to_string(),
    }))
}

fn delivery_run_is_live(run: &JobRun) -> bool {
    matches!(
        run.state,
        JobRunState::Pending | JobRunState::Running | JobRunState::Retrying
    )
}

/// The newest `delivery_*` refusal on a held run. `base_chase_exhausted` is a
/// hold and is not one of these codes.
fn delivery_refusal_code(run: &JobRun) -> Option<DeliveryRefusal> {
    if run.state != JobRunState::Held {
        return None;
    }
    run.steps.iter().rev().find_map(|step| {
        if step.state == JobRunState::Skipped {
            return None;
        }
        let code = step.error_code.as_deref()?;
        let refusal = DeliveryRefusal::from_error_code(code)?;
        refusal
            .error_code()
            .starts_with("delivery_")
            .then_some(refusal)
    })
}

fn completion_recorded_at(
    history: &[TaskHistoryEntry],
    hold: &CompletionHold,
) -> Option<DateTime<Utc>> {
    history
        .iter()
        .rev()
        .find_map(|entry| match &entry.decision {
            Some(TaskDecision::CompletionHeld(recorded))
                if entry.event == COMPLETION_HELD_EVENT && recorded == hold =>
            {
                Some(entry.at)
            }
            _ => None,
        })
}
