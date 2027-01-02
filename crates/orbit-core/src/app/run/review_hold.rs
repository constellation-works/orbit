//! A task sitting in review because delivery held, or because a completion
//! rule held it. Read-only: derived from the task, its history and the newest
//! delivery run. No forge read, no transition, no resume.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::process::shell::{quote_posix_arg, quote_posix_arg_if_needed};
use orbit_store::contract::ExecutionClaimPhase;
use orbit_types::task::{
    CANDIDATE_DISCARDED_EVENT, Task, TaskDecision, TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::handoff::{HandoffDelivery, LandingStartState};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, CompletionHold, DeliveryRefusal, JobRun, JobRunState,
    current_completion_hold,
};

use crate::app::run::{
    newest_single_task_delivery_run, refusal_sentence, released_task_hold_sentence,
    unread_delivery_stop_sentence,
};
use crate::app::task;
use crate::runtime::Stored;

/// History event of an operator requeue (`operator_requeued`).
const OPERATOR_REQUEUED_EVENT: &str = "operator_requeued";

/// History event recorded when a claim is accepted as handed off.
const CLAIM_HANDED_OFF_EVENT: &str = "claim_handed_off";

/// Open `handed_off` execution claim keeping ordinary approval refused on a
/// task in review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandedOffReviewClaim {
    /// The open claim's id, for `orbit task recover-claim <claim-id>`.
    pub claim_id: String,
    /// True when the accepted handoff has no pull request (such as a local
    /// candidate), so `orbit task settle-merged` cannot settle it.
    pub local_candidate: bool,
    /// True when the handoff's completion authority was revoked. A merge of
    /// its pull request then records no held criterion met.
    pub authority_revoked: bool,
}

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
    /// One line saying in plain words why the task waits: the delivery
    /// refusal's sentence (with the task's own hold beside it), or the
    /// completion rule and its match. The typed code stays in `code`.
    pub reason: String,
    /// The documented next step. Reading it changes nothing.
    pub next_summary: String,
    /// The hold the task still carries, when the delivery waits for it.
    pub task_held: bool,
    /// Active execution claim restricting release to the operator CLI.
    pub task_hold_claim_id: Option<String>,
    /// Open `handed_off` claim blocking ordinary approval of a completion hold.
    pub handed_off_claim: Option<HandedOffReviewClaim>,
    /// True when the held delivery run carries explicit operator source-repair
    /// admission (`SOURCE_REPAIR_KEY`), which generic `orbit job resume` refuses.
    pub source_repair: bool,
}

impl ReviewHold {
    /// The command the next step names. With an open handed-off claim, a held
    /// pull request calls for a manual merge on GitHub. A local candidate
    /// uses `recover-claim` after landing. An unclaimed task uses `--approve`
    /// after the pull request is merged.
    /// Forge-observation and unsent merge quota holds resume their runs unless
    /// an explicit source repair admitted the run.
    #[must_use]
    pub fn next_command(&self, workspace_id: &str, task_id: &str) -> String {
        match self.kind {
            ReviewHoldKind::CompletionHold => match &self.handed_off_claim {
                Some(claim) if claim.local_candidate => {
                    recover_handed_off_claim_command(workspace_id, &claim.claim_id)
                }
                Some(_) => String::new(),
                None => format!(
                    "orbit --workspace {} task update {} --approve",
                    quote_posix_arg(workspace_id),
                    quote_posix_arg_if_needed(task_id),
                ),
            },
            ReviewHoldKind::DeliveryHold if self.task_held => {
                format!(
                    "orbit --workspace {} task update {} --release-hold",
                    quote_posix_arg(workspace_id),
                    quote_posix_arg_if_needed(task_id),
                )
            }
            ReviewHoldKind::DeliveryHold if self.resumes_completion() => {
                format!(
                    "orbit --workspace {} job resume {}",
                    quote_posix_arg(workspace_id),
                    quote_posix_arg_if_needed(&self.run_id),
                )
            }
            ReviewHoldKind::DeliveryHold => {
                format!(
                    "orbit --workspace {} run show {}",
                    quote_posix_arg(workspace_id),
                    quote_posix_arg_if_needed(&self.run_id),
                )
            }
        }
    }

    /// The MCP tool that performs the next step, when one does and the reader
    /// holds its capability. A completion hold completes an unclaimed task in
    /// review through `orbit.task.update`, sends the operator to GitHub for a
    /// held pull request with an open claim, and uses `orbit.task.recover_claim`
    /// for a local candidate's open claim. A task hold under an execution
    /// claim can only be released from the operator shell. Resumable delivery
    /// holds offer the resume tool only to an operator reader
    /// (`orbit.workflow.run.resume` is operator-only); non-operator readers omit
    /// `tool` and `input`. Other delivery holds show their runs only to operator
    /// readers as well.
    #[must_use]
    pub fn next_tool(&self, operator: bool) -> Option<&'static str> {
        match self.kind {
            ReviewHoldKind::CompletionHold => match &self.handed_off_claim {
                Some(claim) if claim.local_candidate => Some("orbit.task.recover_claim"),
                Some(_) => None,
                None => Some("orbit.task.update"),
            },
            ReviewHoldKind::DeliveryHold if self.task_held => self
                .task_hold_claim_id
                .is_none()
                .then_some("orbit.task.update"),
            ReviewHoldKind::DeliveryHold if self.resumes_completion() => {
                operator.then_some("orbit.workflow.run.resume")
            }
            ReviewHoldKind::DeliveryHold => operator.then_some("orbit.workflow.run.show"),
        }
    }

    /// Input for [`Self::next_tool`], using the operation's canonical field
    /// names before family wrapping.
    #[must_use]
    pub fn next_input(
        &self,
        workspace_id: &str,
        task_id: &str,
        operator: bool,
    ) -> Option<serde_json::Value> {
        self.next_tool(operator)?;
        match self.kind {
            ReviewHoldKind::CompletionHold => match &self.handed_off_claim {
                Some(claim) if claim.local_candidate => Some(serde_json::json!({
                    "claim_id": claim.claim_id,
                    "workspace": workspace_id,
                    "expected_phase": "handed_off",
                    "status": "done",
                })),
                Some(_) => None,
                None => Some(serde_json::json!({
                    "id": task_id,
                    "workspace": workspace_id,
                    "status": "done",
                })),
            },
            ReviewHoldKind::DeliveryHold if self.task_held => Some(serde_json::json!({
                "id": task_id,
                "workspace": workspace_id,
                "hold": {},
            })),
            ReviewHoldKind::DeliveryHold => Some(serde_json::json!({
                "id": self.run_id,
                "workspace": workspace_id,
            })),
        }
    }

    /// Arguments the operator must supply for [`Self::next_tool`] /
    /// [`Self::next_command`].
    #[must_use]
    pub fn next_needs(&self) -> Vec<String> {
        match self.kind {
            ReviewHoldKind::CompletionHold
                if self
                    .handed_off_claim
                    .as_ref()
                    .is_some_and(|claim| claim.local_candidate) =>
            {
                vec!["reason".into(), "request_key".into()]
            }
            _ => Vec::new(),
        }
    }

    fn resumes_completion(&self) -> bool {
        !self.source_repair
            && matches!(
                self.code
                    .as_deref()
                    .and_then(DeliveryRefusal::from_error_code),
                Some(
                    DeliveryRefusal::ForgeObservationUnavailable
                        | DeliveryRefusal::MergeQuotaUnsent
                )
            )
    }
}

/// True when `run` was admitted by explicit operator source-repair authority,
/// which covers one attempt only and is always refused by generic resume.
pub(crate) fn is_source_repair_run(run: &JobRun) -> bool {
    run.input.as_ref().is_some_and(|input| {
        input
            .get(orbit_types::workflow::SOURCE_REPAIR_KEY)
            .is_some()
    })
}

/// Next-step guidance for a held explicit source-repair run whose refusal
/// would otherwise direct the operator to resume.
fn source_repair_hold_next_step(run_id: &str) -> String {
    format!(
        "Inspect run {run_id}; operator source-repair authority covers one attempt only, so do \
         not resume this held run. Submit a new explicit source-repair request (if this attempt \
         published a new head), review and merge the pull request and run `orbit task \
         settle-merged <task-id>`, or discard it with `orbit task update <task-id> --status \
         backlog --discard-candidate`."
    )
}

/// [`source_repair_hold_next_step`] for a run whose task is still
/// `in-progress`: only the routes Orbit accepts for that status.
fn in_progress_source_repair_hold_next_step(run_id: &str) -> String {
    format!(
        "Inspect run {run_id}; operator source-repair authority covers one attempt only, so do \
         not resume this held run. Review the pull request and its required checks, merge it and \
         run `orbit task settle-merged <task-id>`, or discard it with `orbit task requeue \
         <task-id> --discard-candidate --reason '<why>'`."
    )
}

/// The next step for `run`, held on `refusal`. An explicit source-repair run
/// is never told to resume; `in_progress` says its task never got to review.
pub(crate) fn delivery_hold_next_step(
    run: &JobRun,
    refusal: DeliveryRefusal,
    in_progress: bool,
) -> String {
    if !is_source_repair_run(run) {
        return refusal.operator_next_step(&run.run_id);
    }
    let one_attempt = if in_progress {
        in_progress_source_repair_hold_next_step(&run.run_id)
    } else {
        source_repair_hold_next_step(&run.run_id)
    };
    match refusal {
        DeliveryRefusal::ForgeObservationUnavailable | DeliveryRefusal::MergeQuotaUnsent => {
            one_attempt
        }
        DeliveryRefusal::TaskHeld => format!(
            "Restore task access if needed and clear any remaining hold first. {one_attempt}"
        ),
        other => other.operator_next_step(&run.run_id),
    }
}

/// Attention has a current task snapshot. The refusal alone does not tell
/// whether a hold still stands or whether the merge worker lost read access.
fn task_hold_next_step(run: &JobRun, held: bool, claimed: bool) -> String {
    let action = match (held, claimed) {
        (true, true) => {
            "When the conditions are met, ask the operator to run the release \
                         command alone in the owner shell. MCP cannot release a claimed task."
        }
        (true, false) => "Release the task hold when its conditions are met.",
        (false, _) => {
            "No task hold remains. If the merge worker could not read the task, \
                       restore its access."
        }
    };
    let recovery = if is_source_repair_run(run) {
        source_repair_hold_next_step(&run.run_id)
    } else if claimed {
        "Check handoff authority. An authorized handoff can retry on the next eligible \
         owner sweep without backoff, subject to the base-update reservation."
            .into()
    } else {
        "The owner rechecks an authorized single-task pull request on its next pass. \
         Otherwise review and land it manually. Do not resume the held run."
            .into()
    };
    format!("{action} {recovery}")
}

/// The task's open `handed_off` claim, if one is active on this owner.
///
/// Strictly read-only: uses claim inspection and observational handoff reads so
/// pending commits are never recovered as a side effect.
pub(crate) fn open_handed_off_claim(
    rt: &Stored,
    task_id: &str,
) -> Result<Option<HandedOffReviewClaim>, OrbitError> {
    let Some(claim) = task::inspect_task_execution_claims(rt, task_id)?
        .into_iter()
        .find(|claim| claim.claim.phase == ExecutionClaimPhase::HandedOff)
    else {
        return Ok(None);
    };
    let accepted = rt
        .stores()
        .tasks()
        .observe_accepted_handoff(&claim.claim.claim_id)?;
    let local_candidate = accepted.as_ref().is_some_and(|accepted| {
        !matches!(
            accepted.handoff.candidate.delivery,
            HandoffDelivery::PullRequest { .. }
        )
    });
    let authority_revoked = match &accepted {
        Some(accepted) => rt
            .stores()
            .tasks()
            .observe_landing_start_request(&accepted.handoff_id)?
            .is_some_and(|start| start.state == LandingStartState::Revoked),
        None => false,
    };
    Ok(Some(HandedOffReviewClaim {
        claim_id: claim.claim.claim_id,
        local_candidate,
        authority_revoked,
    }))
}

pub(crate) fn settle_merged_command(workspace_id: &str, task_id: &str) -> String {
    format!(
        "orbit --workspace {} task settle-merged {}",
        quote_posix_arg(workspace_id),
        quote_posix_arg_if_needed(task_id),
    )
}

pub(crate) fn recover_handed_off_claim_command(workspace_id: &str, claim_id: &str) -> String {
    format!(
        "orbit --workspace {} task recover-claim {} --phase handed_off --status done --reason '<reason>' --request '<key>'",
        quote_posix_arg(workspace_id),
        quote_posix_arg_if_needed(claim_id),
    )
}

/// The hold keeping `task` in review, if the operator should see one.
///
/// A live newest delivery run yields nothing here, so a review that is
/// still shipping is not reported as held. A `delivery_*` hold on that
/// newest run wins over a completion hold, unless the task's history
/// records, after that run finished, that its candidate was discarded,
/// that it was requeued, or that a claim was handed off. That local
/// refusal is then ignored. A later machine can have delivered the task
/// while this host still stores the old run, and the remaining checks
/// apply in their present order. A run held after those events still
/// reports its own delivery hold. Any other outcome, including no
/// delivery run, falls through to the current completion hold. A read of
/// the delivery run is returned as an error so the caller can degrade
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
        && let Some((refusal, message)) = delivery_refusal(run)
        && !local_delivery_refusal_retired(run, history)
    {
        let code = refusal.error_code();
        let hold = task
            .hold
            .as_ref()
            .filter(|_| refusal == DeliveryRefusal::TaskHeld);
        let source_repair = is_source_repair_run(run);
        let (task_hold_claim_id, next_summary) = if refusal == DeliveryRefusal::TaskHeld {
            let claim_id = task::inspect_task_execution_claims(rt, &task.id)?
                .into_iter()
                .find(|claim| claim.claim.phase.protects_footprint())
                .map(|claim| claim.claim.claim_id);
            let summary = task_hold_next_step(run, hold.is_some(), claim_id.is_some());
            (claim_id, summary)
        } else {
            (None, delivery_hold_next_step(run, refusal, false))
        };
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
            reason: if let Some(hold) = hold {
                format!(
                    "{}: {} (until: {}; set by {})",
                    refusal_sentence(DeliveryRefusal::TaskHeld),
                    hold.reason,
                    hold.until,
                    hold.set_by
                )
            } else if refusal == DeliveryRefusal::TaskHeld
                && message.is_some_and(orbit_engine::delivery_stop_message_is_unread)
            {
                unread_delivery_stop_sentence().to_string()
            } else if refusal == DeliveryRefusal::TaskHeld {
                released_task_hold_sentence().to_string()
            } else {
                refusal_sentence(refusal).to_string()
            },
            next_summary,
            task_held: hold.is_some(),
            task_hold_claim_id,
            handed_off_claim: None,
            source_repair,
        }));
    }
    let Some(hold) = current_completion_hold(task.status, history) else {
        return Ok(None);
    };
    let handed_off_claim = open_handed_off_claim(rt, &task.id)?;
    let next_summary = match &handed_off_claim {
        Some(claim) if claim.local_candidate => {
            "Land the local candidate, then recover the handed-off claim to done"
        }
        Some(_) => "Review it, then merge it on GitHub.",
        None => "Merge the pull request and approve the task",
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
        next_summary: next_summary.to_string(),
        task_held: false,
        task_hold_claim_id: None,
        handed_off_claim,
        source_repair: false,
    }))
}

/// True when history after `run` finished records a candidate discard, an
/// operator requeue, or a claim hand-off.
///
/// Comparison is strict: an event at the finish instant does not retire the
/// refusal, and a held run with no finish time is not retired.
fn local_delivery_refusal_retired(run: &JobRun, history: &[TaskHistoryEntry]) -> bool {
    let Some(finished) = run.finished_at else {
        return false;
    };
    history.iter().any(|entry| {
        entry.at > finished
            && matches!(
                entry.event.as_str(),
                CANDIDATE_DISCARDED_EVENT | OPERATOR_REQUEUED_EVENT | CLAIM_HANDED_OFF_EVENT
            )
    })
}

fn delivery_run_is_live(run: &JobRun) -> bool {
    matches!(
        run.state,
        JobRunState::Pending | JobRunState::Running | JobRunState::Retrying
    )
}

/// The newest `delivery_*` refusal on a held run, with the message recorded
/// beside it. `base_chase_exhausted` is a hold and is not one of these codes.
fn delivery_refusal(run: &JobRun) -> Option<(DeliveryRefusal, Option<&str>)> {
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
            .then_some((refusal, step.error_message.as_deref()))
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
