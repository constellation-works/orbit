use chrono::Utc;
use orbit_common::{OrbitError, PrivateVcsFailureClass};
use orbit_types::task::{Task, TaskComment, TaskStatus};
use orbit_types::workflow::{DeliveryRefusal, github_quota_reset_text};
use serde_json::Value;
use std::path::PathBuf;

use super::convention::meaningful_execution_summary;
use crate::context::RuntimeHostRunSettings;
use crate::context::{RunLifecycle, TaskAutomationUpdate};
use crate::executor::automation::input::{
    canonicalize_existing_dir, input_string_field, required_input_string, required_job_run_id,
};

pub(in crate::executor::automation::vcs) const FAILED_HANDOFF_ACTOR: &str = "system";

/// The durable execution-summary first line that blocks delivery.
const DELIVERY_FAILED_LINE: &str = "Outcome: failed";

pub(in crate::executor::automation::vcs) struct HandoffContext {
    pub(in crate::executor::automation::vcs) batch_id: String,
    pub(in crate::executor::automation::vcs) workspace_path: PathBuf,
    pub(in crate::executor::automation::vcs) tasks: Vec<Task>,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::executor::automation::vcs) enum FailedHandoffPhase {
    Prepare,
    Rebase,
    Push,
    PrLookup,
    PrCreate,
    /// The configured body could not be rendered, or a required section is
    /// unfilled under `pr.missing_required_section = "refuse"`.
    PrBody,
    PrView,
    Promote,
    EmptyBranch,
    ObsoleteBase,
    /// The head or base no longer matches the reviewed candidate [ORB-11333].
    StaleReviewGate,
}

impl FailedHandoffPhase {
    fn label(self) -> &'static str {
        match self {
            Self::Prepare => "prepare",
            Self::Rebase => "rebase",
            Self::Push => "push",
            Self::PrLookup => "automation.vcs.pr.lookup",
            Self::PrCreate => "automation.vcs.pr.create",
            Self::PrBody => "automation.vcs.pr.body",
            Self::PrView => "automation.vcs.pr.view",
            Self::Promote => "promote",
            Self::EmptyBranch => "empty-branch",
            Self::ObsoleteBase => "obsolete-base",
            Self::StaleReviewGate => "stale-review-gate",
        }
    }
}

/// Idempotency key for the forge-hold comment of one batch.
pub(in crate::executor::automation::vcs) fn forge_hold_operation_id(batch_id: &str) -> String {
    format!("forge-hold:{batch_id}")
}

/// Idempotency key for the failed-handoff comment of one batch and phase.
pub(in crate::executor::automation::vcs) fn failed_handoff_operation_id(
    batch_id: &str,
    phase: FailedHandoffPhase,
) -> String {
    format!("pr-handoff-failed:{batch_id}:{}", phase.label())
}

/// Idempotency key for one executing attempt's local GraphQL PR lookup
/// quota refusal comment, distinct from generic lookup failures so an earlier
/// lookup error cannot suppress the refusal and its reset.
fn pr_lookup_quota_operation_id(run_id: &str, phase: FailedHandoffPhase) -> String {
    format!("pr-handoff-failed:{run_id}:{}:graphql-quota", phase.label())
}

/// Whether a once-per-key comment carrying `operation_id` is already on the
/// task. The typed receipt is authoritative; the text form is only the
/// legacy fallback below.
pub(in crate::executor::automation::vcs) fn comment_already_recorded(
    comments: &[TaskComment],
    operation_id: &str,
    legacy_prefix: &str,
) -> bool {
    comments.iter().any(|comment| {
        match comment
            .operation_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
        {
            Some(id) => id == operation_id,
            // Legacy fallback: comments written before the typed receipt
            // carried the key in their message text instead. Retire 30 days
            // after this ships, in the style of `legacy_text_receipt`.
            None => {
                comment.by == FAILED_HANDOFF_ACTOR && comment.message.starts_with(legacy_prefix)
            }
        }
    })
}

/// Idempotency key and legacy text prefix for a review-repair comment,
/// derived from its recipe body: `review-repair-after-merge:<pr_number>`.
pub(in crate::executor::automation::vcs) fn review_repair_comment_key(
    body: &str,
) -> Option<(String, String)> {
    let prefix = review_repair_prefix(body)?;
    let pr_number = prefix.rsplit('#').next()?;
    Some((
        format!("review-repair-after-merge:{pr_number}"),
        prefix.to_string(),
    ))
}

/// Durable delivery gate (ORB-10313 / friction F2026-07-091).
///
/// A batch commit or any PR handoff phase must stop when the task's persisted
/// execution summary reports failure on its first nonblank line — exactly
/// `Outcome: failed`. This reads the durable task record, never the advisory
/// agent response envelope, so it stays the delivery source of truth.
///
/// Empty and placeholder summaries keep their existing rejection. Other
/// meaningful summary shapes remain deliverable; only an explicit failed line
/// is authoritative enough to block Git mutation and task promotion.
pub(in crate::executor::automation::vcs) fn reject_failed_delivery(
    task: &Task,
) -> Result<(), OrbitError> {
    let Some(summary) = meaningful_execution_summary(&task.execution_summary) else {
        return Err(OrbitError::Execution(format!(
            "task '{}' requires a meaningful persisted execution_summary before delivery",
            task.id
        )));
    };

    if !reports_failure(summary) {
        return Ok(());
    }

    Err(OrbitError::Execution(format!(
        "task '{}' cannot be delivered: its persisted execution_summary begins with \
         '{DELIVERY_FAILED_LINE}'; durable delivery fails closed when the task record reports failure",
        task.id
    )))
}

/// Whether `summary`'s first nonblank line is exactly `Outcome: failed`.
pub(in crate::executor::automation::vcs) fn reports_failure(summary: &str) -> bool {
    summary.lines().map(str::trim).find(|line| !line.is_empty()) == Some(DELIVERY_FAILED_LINE)
}

/// The delivery gate for the attempt this run is delivering [ORB-13755].
///
/// A local run judges the durable task record ([`reject_failed_delivery`]).
/// A claimed leaf cannot: its implementer writes no owner task state
/// (distributed-drain design §3, "Claimed-mode implementation"), so until
/// this attempt's handoff is accepted the owner's stored summary is whatever
/// a *previous* attempt left — after a failed attempt, its `Outcome: failed`
/// settlement. Gating on that refused every claimed retry of a once-failed
/// task, however its new implementation went.
///
/// So under the trusted worker binding, for the claim's own task, a step the
/// pipeline handed this run's implementer output judges that output instead:
/// the source `claim_handoff` composes the
/// owner's summary from and refuses on. A current summary reporting
/// `Outcome: failed` is still refused here, before the caller touches Git.
/// A claimed implementer that reported no summary is not refused; its handoff
/// carries a generic delivery statement. Without the binding, or without
/// implementer output in the input, the durable gate applies unchanged.
pub(in crate::executor::automation::vcs) fn reject_failed_attempt<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
    task: &Task,
) -> Result<(), OrbitError> {
    let Some(current) = claimed_attempt_summary(host, input, task) else {
        return reject_failed_delivery(task);
    };
    match current {
        Some(summary) if reports_failure(&summary) => Err(OrbitError::Execution(format!(
            "task '{}' cannot be delivered: this claimed attempt's implementer summary begins \
             with '{DELIVERY_FAILED_LINE}'; a claimed leaf delivers only work its own attempt \
             reports as done",
            task.id
        ))),
        _ => Ok(()),
    }
}

/// This claimed attempt's implementer summary for `task`, when this step may
/// judge it: `None` outside a claimed leaf, for a task other than the claim's,
/// or when the step was handed no implementer output; `Some(None)` when the
/// implementer output carries no summary text.
pub(in crate::executor::automation::vcs) fn claimed_attempt_summary<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
    task: &Task,
) -> Option<Option<String>> {
    let binding = host.worker_claim()?;
    if binding.task_id != task.id || !carries_implementer_output(input) {
        return None;
    }
    Some(implementer_summary(input))
}

/// Refuse any task, branch or pull-request mutation once the executing run
/// has already turned terminal (`interrupted`, `cancelled`, etc.).
pub(in crate::executor::automation::vcs) fn ensure_executing_run_not_terminal<
    H: RunLifecycle + ?Sized,
>(
    host: &H,
    run_id: &str,
    action: &str,
) -> Result<(), OrbitError> {
    if let Some(state) = host.job_run_state(run_id)?
        && state.is_terminal()
    {
        return Err(OrbitError::JobValidation(format!(
            "{action}: job run '{run_id}' is {state}; a terminal run admits no further work"
        )));
    }
    Ok(())
}

/// The dispatcher normally injects the executing run into `run_id`. When
/// that field already names a worktree token, it supplies `job_run_id`
/// instead. An existing run must never be mistaken for a token.
pub(in crate::executor::automation::vcs) fn executing_git_run<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
) -> Result<Option<String>, OrbitError> {
    let requested = input_string_field(input, "run_id");
    if let Some(id) = requested.as_deref()
        && let Some(job) = input_string_field(input, "job_run_id")
        && job != id
        && host.job_run_state(id)?.is_none()
    {
        return Ok(Some(job));
    }
    Ok(requested)
}

pub(in crate::executor::automation::vcs) fn load_handoff_context<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
    action: &str,
) -> Result<HandoffContext, OrbitError> {
    let workspace_path = canonicalize_existing_dir(
        required_input_string(input, "workspace_path")?,
        "workspace_path",
    )?;
    let batch_id = required_job_run_id(input, action)?.to_string();
    // On a resumed run, `job_run_id` stays the worktree owner from the source
    // run while the dispatcher injects the active executing run as `run_id`.
    if let Some(executing_run_id) = input_string_field(input, "run_id") {
        ensure_executing_run_not_terminal(host, &executing_run_id, action)?;
    }
    let task_ids = completed_task_ids_from_input(input).ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "{action}: input.completed_task_ids must contain at least one task id"
        ))
    })?;

    let mut tasks = Vec::with_capacity(task_ids.len());
    for task_id in task_ids {
        let task = host.get_task(&task_id)?;
        if task.job_run_id.as_deref() != Some(batch_id.as_str()) {
            return Err(OrbitError::Execution(format!(
                "{action}: task '{}' no longer belongs to job run '{}'",
                task.id, batch_id
            )));
        }
        if !task.status.accepts_delivery_handoff() {
            let message = format!(
                "{action}: task '{}' is not promotable from status '{}'",
                task.id, task.status
            );
            return Err(if action == "pr_complete" {
                OrbitError::DeliveryRefused {
                    cause: None,
                    refusal: DeliveryRefusal::TaskNotPromotable,
                    message,
                }
            } else {
                OrbitError::Execution(message)
            });
        }
        reject_failed_attempt(host, input, &task)?;
        tasks.push(task);
    }

    Ok(HandoffContext {
        batch_id,
        workspace_path,
        tasks,
    })
}

pub(crate) fn completed_task_ids_from_input(input: &Value) -> Option<Vec<String>> {
    let ids = input
        .get("completed_task_ids")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    (!ids.is_empty()).then_some(ids)
}

pub(in crate::executor::automation::vcs) fn record_failed_handoff<
    H: RunLifecycle + RuntimeHostRunSettings + ?Sized,
>(
    host: &H,
    context: &HandoffContext,
    input: &Value,
    phase: FailedHandoffPhase,
    error: &OrbitError,
) -> Result<(), OrbitError> {
    let executing_run_id = input_string_field(input, "run_id");
    if let Some(executing_run_id) = executing_run_id.as_deref() {
        ensure_executing_run_not_terminal(host, executing_run_id, "record_failed_handoff")?;
    }
    let lookup_run_id = executing_run_id.as_deref().unwrap_or(&context.batch_id);
    let header = format!(
        "pr handoff failed [run={}] [phase={}]",
        context.batch_id,
        phase.label()
    );
    let repair = review_repair_body(&error.to_string());
    let reason = if repair.is_some() {
        "the pull request merged before the review repair was published"
    } else if error.is_timeout() {
        "the operation timed out"
    } else {
        match phase {
            FailedHandoffPhase::Prepare => "branch preparation failed",
            FailedHandoffPhase::Rebase => "the rebase failed",
            FailedHandoffPhase::Push => "the push failed",
            FailedHandoffPhase::PrLookup => "pull request lookup failed",
            FailedHandoffPhase::PrCreate => "pull request creation failed",
            FailedHandoffPhase::PrBody => "the pull request body could not be prepared",
            FailedHandoffPhase::PrView => "the pull request could not be read",
            FailedHandoffPhase::Promote => "task promotion failed",
            FailedHandoffPhase::EmptyBranch => "the branch has no changes",
            FailedHandoffPhase::ObsoleteBase => "the base already contains the change",
            FailedHandoffPhase::StaleReviewGate => "the review no longer matches the candidate",
        }
    };
    // A `pr_open` quota refusal may occur on a branch that does not stop
    // the job; only the top-level run hold records held-handoff and resume
    // guidance. Record the quota refusal and reset here without claiming a hold.
    let pr_open_quota_failure = host.worker_claim().is_none().then(|| {
        error.private_vcs_failure().filter(|failure| {
            failure.class == PrivateVcsFailureClass::LocalGraphqlPrListQuotaRefused
                || failure
                    .read_throttle
                    .as_ref()
                    .and_then(|throttle| throttle.reset_epoch_seconds)
                    .is_some_and(|reset| reset > 0)
        })
    });
    let pr_open_quota_failure = pr_open_quota_failure.flatten();
    let held = matches!(
        error,
        OrbitError::DeliveryRefused {
            refusal: DeliveryRefusal::ForgeObservationUnavailable,
            ..
        }
    );
    let message = if held {
        format!(
            "Pull request handoff is held because the pull request could not be read; inspect `orbit run show {} --json` for when reads resume.",
            context.batch_id
        )
    } else if let Some(failure) = pr_open_quota_failure {
        let reset = failure
            .read_throttle
            .as_ref()
            .and_then(|throttle| throttle.reset_epoch_seconds)
            .filter(|reset| *reset > 0)
            .map(github_quota_reset_text);
        if failure.class == PrivateVcsFailureClass::LocalGraphqlPrListQuotaRefused {
            match reset {
                Some(reset) => format!(
                    "Pull request lookup was refused locally on GitHub `graphql` quota (`graphql` resets at {reset}); inspect `orbit run show {lookup_run_id} --json` for the step and job outcome."
                ),
                None => format!(
                    "Pull request lookup was refused locally on GitHub `graphql` quota; inspect `orbit run show {lookup_run_id} --json` for the step and job outcome."
                ),
            }
        } else {
            let resource = failure
                .read_throttle
                .as_ref()
                .and_then(|throttle| throttle.resource.as_deref())
                .map_or_else(|| "API".to_string(), |resource| format!("`{resource}`"));
            match reset {
                Some(reset) => format!(
                    "Pull request handoff hit GitHub {resource} quota (resets at {reset}); inspect `orbit run show {lookup_run_id} --json` for the step and job outcome."
                ),
                None => format!(
                    "Pull request handoff hit GitHub {resource} quota; inspect `orbit run show {lookup_run_id} --json` for the step and job outcome."
                ),
            }
        }
    } else {
        format!(
            "Pull request handoff failed because {reason}; inspect `orbit run show {} --json` before retrying.",
            context.batch_id
        )
    };
    // A claimed worker must not set Blocked here. That write, with or without
    // a summary, settles the claim, and the leaf's later Candidate-class Fail
    // then finds the claim already finished. The comment is enough: the owner
    // blocks the task; the failed step retains the error and recovery recipe.
    let block = repair.is_some() && host.worker_claim().is_none();

    let (operation_id, legacy_prefix) = match repair.as_deref().and_then(review_repair_comment_key)
    {
        Some((key, prefix)) => (key, prefix),
        None if pr_open_quota_failure.is_some() => (
            pr_lookup_quota_operation_id(lookup_run_id, phase),
            message.clone(),
        ),
        None => (
            failed_handoff_operation_id(&context.batch_id, phase),
            header.clone(),
        ),
    };
    for task in &context.tasks {
        let comments = host.get_task_comments(&task.id)?;
        if comment_already_recorded(&comments, &operation_id, &legacy_prefix) {
            continue;
        }
        host.apply_task_automation_update(
            &task.id,
            TaskAutomationUpdate {
                status: block.then_some(TaskStatus::Blocked),
                status_event: block.then(|| "review_repair_after_merge".to_string()),
                status_note: block.then(|| {
                    "before-landing review repair preserved after the pull request merged"
                        .to_string()
                }),
                append_comments: vec![TaskComment {
                    actor: None,
                    at: Utc::now(),
                    by: FAILED_HANDOFF_ACTOR.to_string(),
                    message: message.clone(),
                    operation_id: Some(operation_id.clone()),
                }],
                ..TaskAutomationUpdate::default()
            },
        )?;
    }
    Ok(())
}

/// The operator recipe inside `error`, starting at its typed marker.
/// `None` for every other handoff failure.
fn review_repair_body(error: &str) -> Option<String> {
    let start = error.find(orbit_types::workflow::REVIEW_REPAIR_AFTER_MERGE_MARKER)?;
    Some(error[start..].to_string())
}

/// Stable dedup key: the marker plus the merged pull-request number.
fn review_repair_prefix(body: &str) -> Option<&str> {
    const MARKER: &str = "review_repair_after_merge: pull request #";
    let line = body.lines().next()?.trim();
    let rest = line.strip_prefix(MARKER)?;
    let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    (digits > 0).then_some(&line[..MARKER.len() + digits])
}

/// The implement step's output, when the pipeline passed it as `implementation`.
pub(in crate::executor::automation::vcs) fn implementation_output(input: &Value) -> Option<&Value> {
    input
        .get("implementation")
        .filter(|value| value.is_object())
}

/// `value` as trimmed text, when it is text and not blank.
pub(in crate::executor::automation::vcs) fn trimmed_text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToOwned::to_owned)
}

/// Whether this step was handed this run's implementer output at all: an
/// explicit `execution_summary` or the implement step's `implementation`.
pub(in crate::executor::automation::vcs) fn carries_implementer_output(input: &Value) -> bool {
    input_string_field(input, "execution_summary").is_some()
        || implementation_output(input).is_some()
}

/// This run's implementer summary, trimmed, in the precedence
/// handoff uses: an explicit `execution_summary`, then
/// `implementation.execution_summary`, then `implementation.summary`.
/// The claimed delivery and review gates read the same text [ORB-13755].
pub fn implementer_summary(input: &Value) -> Option<String> {
    let implementation = implementation_output(input);
    input_string_field(input, "execution_summary")
        .or_else(|| trimmed_text(implementation.and_then(|output| output.get("execution_summary"))))
        .or_else(|| trimmed_text(implementation.and_then(|output| output.get("summary"))))
}
