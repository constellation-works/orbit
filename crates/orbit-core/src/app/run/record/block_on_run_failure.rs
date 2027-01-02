//! Task coupling-out on run terminalization: when a job run reaches a terminal
//! *failure* state (`failed`, `timeout`) or is reconciled `interrupted`, every
//! task coupled to that run — stamped with its `job_run_id` during
//! `worktree_setup` — is moved to `blocked` so a human/orchestrator has to look
//! before anything runs again. Operator cancellation also blocks by default
//! for older/internal callers; an explicit persisted operator policy can
//! instead return the task to backlog with its cancellation reason.
//! A backlog task whose latest status decision is this run's final-recovery
//! requeue is preserved: recovery already authorized another attempt.
//! Resumes keep the checkpoint batch's `job_run_id` for delivery, but their
//! readmission history records the resumed run and that batch binding. Cleanup
//! uses the latest matching readmission as the coupled owner instead, including
//! when the resumed worker never starts. Review and withdrawal protections
//! still apply, and an older run cannot overwrite a newer resume's decision.
//!
//! [ORB-14258] A run that failed because a required command fails on its
//! base exactly as on the candidate (`[baseline_red]`) holds its tasks in the
//! backlog instead (`baseline_red_hold`): nothing about the work is wrong, and
//! admission releases the hold once the required command passes on a new base.
//! A task the run's failure
//! handoff already held is left as it is. Since [ORB-15202] such a run ends
//! `held`, not `failed`, and its tasks are held exactly as before.
//!
//! [ORB-14266] A run that failed on its provider — `[provider_capacity]`,
//! `[provider_unavailable]` or `[provider_refusal]` — did not judge the work
//! either. Its tasks go back to the backlog under a `provider_failure_hold`
//! that excludes the failing crews until a backoff passes, and admission
//! draws another crew or defers (see `provider_hold`).
//!
//! A run whose agent an Orbit upgrade refused mid-step (`[upgrade_pending]`)
//! did not judge the work either. Its failure handoff kept the candidate and
//! an owner-local run ends `held` (`upgrade_pending`), so
//! its tasks go back to the backlog (`upgrade_pending_requeued`), and the
//! next run resumes that candidate once the upgrade settles. [ORB-32026] The
//! owner bounds that loop per task: the third such refusal with no progress
//! since the last stage completion or operator reset blocks the task under
//! `upgrade_readmission_exhausted` instead, with the candidate kept, so no
//! fourth worker starts (see `UpgradeReadmissionEpisode`).
//!
//! This is the symmetric counterpart to the coupling-in that
//! `worktree_setup` performs (stamping `job_run_id` and moving tasks to
//! `in_progress`). The update comes from the engine's
//! `blocked_workflow_failure_update`, which owns the status event
//! (`workflow_run_failed`) and the note format.
//!
//! [ORB-12969] An `interrupted` run blocks its tasks too, through
//! `blocked_workflow_interruption_update` (`workflow_run_interrupted`, same
//! note shape plus the resume command). Leaving them `in-progress` hid work
//! stranded by a host reboot behind a status identical to healthy in-flight
//! work. The distinct event tells an operator to resume rather than diagnose,
//! and resume re-admits the task (`app::run::submit_resume_run`), so the block
//! costs the recovery path nothing. A host-manager stop is `held` with
//! `operator_stopped` and uses that same interruption block: the worker was
//! stopped, and `orbit job resume` recovers it.
//!
//! `blocked` is a deliberate dead end for automation: workflow admission
//! accepts only `backlog` and `in-progress`, so drains skip these
//! tasks. The ways out are a human/orchestrator decision (moving the task
//! to `backlog` or `in-progress` with `orbit.task.update`), a final-recovery
//! requeue, or resuming the run that blocked it.
//!
//! Some failures are the host's, not the task's: dispatch could not find the
//! provider launcher. That error is permanent for its run, but installing the
//! launcher clears it, and nothing else would ever re-evaluate the block.
//! `crate::app::task::infra_blocked_tasks` classifies those blocks from the
//! failure note and re-resolves the launcher now, so `orbit doctor` can report
//! cleared ones and `orbit task recheck-blocked --confirm` can return them to
//! backlog. Every other block keeps the human decision described above.

use chrono::{DateTime, SecondsFormat, Utc};
use orbit_common::OrbitError;
use orbit_engine::RunLifecycle;
use orbit_engine::{
    TaskAutomationUpdate, baseline_red_hold_update, blocked_workflow_failure_update,
    blocked_workflow_held_update, blocked_workflow_interruption_update,
};
use orbit_types::task::{
    ExternalRef, GITHUB_PR_EXTERNAL_REF_SYSTEM, Task, TaskDecision, TaskHistoryEntry, TaskStatus,
    names_task_delivery_pull_request,
};
use orbit_types::workflow::{
    AgentBlocker, BaselineRedHold, COMPLETION_HELD_EVENT, CompletionHold, DeliveryRefusal,
    HeldFailure, JobRun, JobRunState, LandingMethod, LandingObservationStatus, PipelineState,
    ProviderFailureClass, ReviewGateHistoryEvent, ReviewGateHistoryNote, RunDeliveryObservation,
    TaskCancellationPolicy, UPGRADE_PENDING_REQUEUED_EVENT, UPGRADE_READMISSION_EXHAUSTED_EVENT,
    UPGRADE_READMISSION_LIMIT, UpgradeReadmission, UpgradeReadmissionEpisode,
    is_baseline_red_failure, is_footprint_unavailable, is_operator_stopped, is_upgrade_pending,
    pending_source_repair_completion_hold, upgrade_attempt_token,
};
use serde_json::Value;
use std::collections::BTreeMap;

use crate::app::run::resume::{
    PreWorktreeStopRestoration, SOURCE_REPAIR_PRE_WORKTREE_FAILED_EVENT,
    SOURCE_REPAIR_PRE_WORKTREE_STOPPED_EVENT, is_source_repair_linked_coupling,
    pre_worktree_failed_source_repair_from_status,
};
use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::runtime::Run;
use crate::runtime::run::task_coupling::provider_hold::{
    held_by_run, provider_failure_hold_update,
};
use crate::runtime::run::task_coupling::{FINAL_RECOVERY_REQUEUED_EVENT, resumed_task_run_id};

const WORKFLOW_RUN_CANCELLED_EVENT: &str = "workflow_run_cancelled";

/// A resumed published delivery whose deferred footprint stayed held past
/// its wait returns to the backlog under this event; a later admission
/// retries the footprint once the holders release it.
const FOOTPRINT_UNAVAILABLE_REQUEUED_EVENT: &str = "footprint_unavailable_requeued";

/// Landed delivery and pre-lock diff fetch outcome observed for a task coupled
/// to a cancelled run. Remote reads happen before acquiring the task write lock.
#[derive(Debug, Clone)]
struct PreparedCancelledLanding {
    landing: CancelledTaskLanding,
    merged_fetch: Option<Result<(), String>>,
}

/// Landed delivery observed for a task coupled to a cancelled run.
#[derive(Debug, Clone)]
enum CancelledTaskLanding {
    PullRequest {
        pr_number: u64,
        url: Option<String>,
        base_branch: Option<String>,
        head_branch: Option<String>,
        head_sha: Option<String>,
        merge_commit: Option<String>,
        merged_at: Option<DateTime<Utc>>,
    },
    LocalFastForward {
        landed_commit: Option<String>,
    },
}

impl CancelledTaskLanding {
    fn describe(&self) -> String {
        match self {
            Self::PullRequest {
                pr_number,
                base_branch,
                merge_commit,
                merged_at,
                ..
            } => {
                let mut text = format!("pull request #{pr_number}");
                if let Some(base) = base_branch.as_deref() {
                    text.push_str(&format!(", merged into {base}"));
                } else {
                    text.push_str(", merged");
                }
                if let Some(at) = merged_at {
                    let formatted = at.to_rfc3339_opts(SecondsFormat::AutoSi, true);
                    text.push_str(&format!(" at {formatted}"));
                }
                if let Some(commit) = merge_commit.as_deref() {
                    text.push_str(&format!(" as {commit}"));
                }
                text
            }
            Self::LocalFastForward {
                landed_commit: Some(commit),
            } => format!("local fast-forward landing as {commit}"),
            Self::LocalFastForward {
                landed_commit: None,
            } => "local fast-forward landing".to_string(),
        }
    }
}

/// A pull request linked to a cancelled run's task.
struct LinkedPr {
    number: u64,
    /// The run's own `pr_open` published it, so it is this task's delivery.
    opened_by_run: bool,
}

/// Best-effort variant used from run terminalization: a status-write
/// failure is logged and swallowed so the run still reaches its terminal
/// state and releases its reservations/file locks.
///
/// `diagnostic` is the `(error_code, message)` a caller knows before its
/// diagnostic step is durable — orphan reconciliation records that step
/// only after the terminal write wins. Without it the note falls back to
/// the run's most recent errored step.
pub(super) fn best_effort_block_tasks_for_terminal_run(
    rt: &Run,
    run_id: &str,
    state: JobRunState,
    diagnostic: Option<(&str, &str)>,
) {
    if let Err(error) = block_tasks_for_terminal_run(rt, run_id, state, diagnostic) {
        tracing::warn!(
            run_id,
            state = %state,
            "failed to block tasks coupled to terminal job run: {error}"
        );
    }
}

fn block_tasks_for_terminal_run(
    rt: &Run,
    run_id: &str,
    state: JobRunState,
    diagnostic: Option<(&str, &str)>,
) -> Result<(), OrbitError> {
    // A claimed leaf does not block its own task. The claim's settlement
    // is the one terminal-failure transition the owner accepts: the leaf's
    // bound worker (or any later settle pass) delivers it with the run's
    // failure as evidence, atomically blocking the task, fencing the claim
    // and releasing its reservation (distributed-drain design §3,
    // "Settlement"). A generic blocked update from the worker carries no
    // such evidence and is refused (`failure settlement requires
    // evidence`).
    if rt.base().role().claimed_run() == Some(run_id) {
        tracing::debug!(
            run_id,
            state = %state,
            "claimed leaf terminalized; its bound worker or a later settle pass delivers the claim settlement"
        );
        return Ok(());
    }
    let Some(run) = rt.stored().stores().jobs().get_job_run(run_id)? else {
        return Ok(());
    };
    let (error_code, error_message) = match diagnostic {
        Some((code, message)) => (Some(code.to_string()), Some(message.to_string())),
        None => failed_run_error_context(&run),
    };
    // [ORB-15202] A run held on a red base or an awaited decision couples
    // out exactly as the failure it records, as does a local provider
    // capacity, usage-limit, unavailability or refusal hold, or a local
    // upgrade-admission refusal (`upgrade_pending`). Any other hold
    // names its own resumption and leaves its tasks alone.
    // [ORB-23967] A run held on owner sign-off is not a failed run: its
    // task is blocked under the held note, which the backstop does not own.
    let owner_signoff_hold = state == JobRunState::Held
        && matches!(
            HeldFailure::of_local(error_code.as_deref(), error_message.as_deref()),
            Some(HeldFailure::OwnerSignoffRequired)
        );
    // [ORB-42769] A run held on a refused source repair recorded nothing on
    // its task and nothing resumes it, so a task it left in-progress would
    // wait unseen. Block that task under the same held note; the run stays
    // held and no candidate is discarded. Any other status already says what
    // the task waits for.
    let source_repair_hold = state == JobRunState::Held
        && matches!(
            HeldFailure::of_local(error_code.as_deref(), error_message.as_deref()),
            Some(HeldFailure::DeliveryRefused(
                DeliveryRefusal::SourceRepairDecision
            ))
        );
    // A host-manager stop is not a review, forge, or delivery hold. The
    // coupled task takes the interruption update, which names `orbit job
    // resume`.
    let operator_stopped = is_operator_stopped(state, error_code.as_deref());
    let state = match state {
        JobRunState::Held if operator_stopped => JobRunState::Interrupted,
        JobRunState::Held => {
            match HeldFailure::of_local(error_code.as_deref(), error_message.as_deref()) {
                // The refusing action already recorded its task/repair
                // state. Finalization must not turn that parked decision
                // into a task failure.
                Some(HeldFailure::DeliveryRefused(_)) if !source_repair_hold => return Ok(()),
                None => return Ok(()),
                Some(_) => JobRunState::Failed,
            }
        }
        state => state,
    };
    let blocked_update = if state == JobRunState::Interrupted {
        blocked_workflow_interruption_update
    } else if owner_signoff_hold || source_repair_hold {
        blocked_workflow_held_update
    } else {
        blocked_workflow_failure_update
    };
    // [ORB-14258] A run that failed because a required command is red on
    // its base holds its tasks in the backlog instead of blocking them.
    let hold = (state == JobRunState::Failed)
        .then(|| {
            error_message
                .as_deref()
                .filter(|message| is_baseline_red_failure(error_code.as_deref(), Some(message)))
                .and_then(BaselineRedHold::from_text)
        })
        .flatten()
        .map(|mut hold| {
            if hold.run_id.is_empty() {
                hold.run_id = run_id.to_string();
            }
            hold
        });
    // Nor does a run whose agent an Orbit upgrade refused mid-step.
    let upgrade_pending = state == JobRunState::Failed
        && hold.is_none()
        && is_upgrade_pending(error_code.as_deref(), error_message.as_deref());
    // [ORB-14266] Nor does a run its provider failed; its tasks wait in
    // the backlog for another crew instead.
    let provider_failure = (state == JobRunState::Failed && hold.is_none() && !upgrade_pending)
        .then(|| ProviderFailureClass::of(error_code.as_deref(), error_message.as_deref()))
        .flatten();
    // Nor does a resumed published delivery whose deferred footprint
    // stayed held past its wait: no editor started, so its task returns
    // to the backlog and a later admission retries once locks clear.
    // Keyed on the typed code the held run's diagnostic recorded; the
    // run-stopped refusal carries none and keeps the failure path.
    let footprint_unavailable = state == JobRunState::Failed
        && is_footprint_unavailable(error_code.as_deref(), error_message.as_deref());
    let (run_state, task_cancellation_policy) = if state == JobRunState::Cancelled {
        let run_state = rt.stored().stores().jobs().read_run_state(run_id)?;
        let policy = run_state
            .as_ref()
            .and_then(|state| state.task_cancellation_policy.clone());
        (run_state, policy)
    } else {
        (None, None)
    };
    if task_cancellation_policy
        .as_ref()
        .and_then(|policy| policy.provenance.as_ref())
        .is_some_and(|provenance| {
            provenance.source.as_deref() == Some(super::action::TASK_CLOSE_CANCEL_SOURCE)
        })
    {
        // The closing operator owns the status change, including when one
        // stop fails. Never requeue, block, or settle a PR from this cancel.
        return Ok(());
    }
    let mut tasks: BTreeMap<_, _> = task::list_run_tasks(rt.stored(), run_id)?
        .into_iter()
        .map(|task| (task.id.clone(), task))
        .collect();
    if run.retry_source_run_id.is_some() {
        // A resume can readmit tasks without an input task list, and can
        // retain a descendant's binding when no checkpoint is reused.
        // Enumerate blockable statuses, then require this run's exact
        // durable coupling under the lock; lineage alone is not ownership.
        for status in [TaskStatus::InProgress, TaskStatus::Backlog] {
            for task in
                task::list_tasks_filtered(rt.stored(), Some(status), None, None, None, None, None)?
            {
                tasks.entry(task.id.clone()).or_insert(task);
            }
        }
    }
    // Check landed deliveries (and prefetch any merged PR diff needed for
    // `completion.hold` reassessment) before acquiring per-task write locks so
    // network/forge reads never hold a task lock.
    let mut cancelled_landings = BTreeMap::new();
    if state == JobRunState::Cancelled
        && task_cancellation_policy
            .as_ref()
            .is_some_and(|policy| !policy.block)
    {
        let rules = rt.base().completion_hold_rules();
        let needs_path_diff = rules.iter().any(|rule| !rule.paths.is_empty());
        for task in tasks.values() {
            if let Some(pre_history) = task_coupled_to_run(rt.stored(), &run, state, task)? {
                let observation =
                    super::delivery::observe_run_delivery_for_task(rt, &run.run_id, task).ok();
                let target_branch = task::delivery_target_branch(rt.stored(), task);
                if let Some(landing) = observe_cancelled_task_landing(
                    rt.host(),
                    &target_branch,
                    &run,
                    run_state.as_ref(),
                    task,
                    observation,
                ) {
                    let merged_fetch = if needs_path_diff
                        && pending_source_repair_completion_hold(task.status, &pre_history)
                            .is_some()
                    {
                        match &landing {
                            CancelledTaskLanding::PullRequest {
                                pr_number,
                                base_branch: Some(base_branch),
                                head_branch: Some(head_branch),
                                head_sha: Some(head_sha),
                                merge_commit: Some(merge_commit),
                                ..
                            } => Some(orbit_engine::fetch_merged_pull_for_completion_hold(
                                rt.base().env(),
                                &rt.base().paths().repo_root,
                                &orbit_engine::MergedPullDiff {
                                    head_sha,
                                    merge_commit,
                                    base_branch,
                                    head_branch,
                                    pull_request: *pr_number,
                                },
                            )),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    cancelled_landings.insert(
                        task.id.clone(),
                        PreparedCancelledLanding {
                            landing,
                            merged_fetch,
                        },
                    );
                }
            }
        }
    }
    for task in tasks.into_values() {
        // Recovery and cleanup serialize the decision with the status
        // write. Re-read the binding too: another run may have admitted
        // this task since list_run_tasks took its snapshot.
        let cancelled_landing = cancelled_landings.get(&task.id);
        let result = rt.stored().stores().tasks().with_task_write_lock(&task.id, &mut || {
            let current = task::get_task(rt.stored(), &task.id)?;
            let Some(history) = task_coupled_to_run(rt.stored(), &run, state, &current)? else {
                return Ok(());
            };
            if source_repair_hold && current.status != TaskStatus::InProgress {
                return Ok(());
            }
            // The task event, written with the requeue or the
            // failure handoff's baseline hold, survives even when
            // recording its run-state outcome failed. An older
            // decision or another run's grants no exemption.
            if current.status == TaskStatus::Backlog
                && history
                    .iter()
                    .rev()
                    .find(|entry| {
                        entry.to_status.is_some()
                            || entry.event == FINAL_RECOVERY_REQUEUED_EVENT
                            || BaselineRedHold::from_entry(entry).is_some()
                    })
                    .is_some_and(|entry| {
                        (entry.event == FINAL_RECOVERY_REQUEUED_EVENT
                            && entry.transition_run_id() == Some(run_id))
                            || BaselineRedHold::from_entry(entry)
                                .is_some_and(|held| held.run_id == run_id)
                    })
            {
                return Ok(());
            }
            // A replayed finalization finds this run's provider hold.
            if current.status == TaskStatus::Backlog && held_by_run(&history, run_id) {
                return Ok(());
            }
            // A review timeout has already requeued a continuation;
            // an external-evidence hold has a named resumption condition,
            // and its receipt or reported findings requeued the task.
            // Do not turn any of those decisions into an operator-only block.
            if history
                .iter()
                .rev()
                .find(|entry| {
                    entry.to_status.is_some()
                        || ReviewGateHistoryEvent::from_event(&entry.event).is_some()
                })
                .is_some_and(|entry| {
                    ReviewGateHistoryEvent::from_event(&entry.event).is_some()
                        && entry.note.as_deref().is_some_and(|note| {
                            ReviewGateHistoryNote::from_text(note)
                                .is_some_and(|parsed| parsed.run_id == run_id)
                        })
                })
            {
                return Ok(());
            }
            // A replayed finalization finds this run's footprint
            // requeue already recorded.
            if footprint_unavailable
                && current.status == TaskStatus::Backlog
                && history
                    .iter()
                    .rev()
                    .find(|entry| entry.to_status.is_some())
                    .is_some_and(|entry| {
                        entry.event == FOOTPRINT_UNAVAILABLE_REQUEUED_EVENT
                            && entry.transition_run_id() == Some(run_id)
                    })
            {
                return Ok(());
            }
            if footprint_unavailable && hold.is_none() && provider_failure.is_none() {
                return RunLifecycle::apply_task_automation_update(
                    &rt.engine_host(),
                    &task.id,
                    TaskAutomationUpdate {
                        status: Some(TaskStatus::Backlog),
                        status_event: Some(FOOTPRINT_UNAVAILABLE_REQUEUED_EVENT.to_string()),
                        status_note: Some(format!(
                            "workflow run held on its deferred footprint: job={}, \
                                     run_id={run_id}; another task still held the resumed \
                                     published delivery's context locks when its wait \
                                     expired, so no editor started and the published \
                                     candidate is unchanged; the task is back in the \
                                     backlog and a later admission retries once the locks \
                                     clear. Holders: {}",
                            run.job_id,
                            error_message.as_deref().unwrap_or("not recorded")
                        )),
                        ..TaskAutomationUpdate::default()
                    },
                );
            }
            if upgrade_pending && hold.is_none() && provider_failure.is_none() {
                let blocker = error_message
                    .as_deref()
                    .and_then(AgentBlocker::from_step_failure_message)
                    .map(|mut blocker| {
                        // Redacted like the status note beside it.
                        blocker.evidence =
                            orbit_common::security::redaction::redact_all(&blocker.evidence);
                        blocker
                    });
                // [ORB-32026] The owner's breaker: the episode's third
                // no-progress refusal blocks the task with its candidate
                // kept, and a replayed finalization adds nothing.
                let episode = UpgradeReadmissionEpisode::of(&history);
                let (status, status_event, status_note) = match episode.decide(run_id) {
                    UpgradeReadmission::Duplicate => return Ok(()),
                    UpgradeReadmission::Requeue { ordinal } => (
                        TaskStatus::Backlog,
                        UPGRADE_PENDING_REQUEUED_EVENT,
                        format!(
                            "workflow run stopped by an Orbit upgrade: job={}, \
                                     run_id={run_id}; an upgrade refused the step's agent, so \
                                     the task is back in the backlog and its next run resumes \
                                     the held candidate once the upgrade settles \
                                     (automatic attempt {ordinal} of \
                                     {UPGRADE_READMISSION_LIMIT}); {}",
                            run.job_id,
                            upgrade_attempt_token(run_id),
                        ),
                    ),
                    UpgradeReadmission::Exhausted => (
                        TaskStatus::Blocked,
                        UPGRADE_READMISSION_EXHAUSTED_EVENT,
                        episode.exhausted_note(
                            &task.id,
                            run_id,
                            blocker.as_ref().map_or(
                                orbit_types::workflow::UPGRADE_PENDING_ERROR_CODE,
                                |blocker| blocker.kind.as_str(),
                            ),
                            &format!("kept from run {run_id}"),
                        ),
                    ),
                };
                return RunLifecycle::apply_task_automation_update(
                    &rt.engine_host(),
                    &task.id,
                    TaskAutomationUpdate {
                        status: Some(status),
                        status_event: Some(status_event.to_string()),
                        status_note: Some(status_note),
                        status_decision: blocker
                            .map(|blocker| TaskDecision::AgentBlocked { blocker }),
                        ..TaskAutomationUpdate::default()
                    },
                );
            }
            // A `source_repair` run that stopped conclusively before
            // `worktree_setup` created a checkout never touched the published
            // candidate or PR. Restore a task readmitted from `review` back to
            // `review` with its standing `completion_hold` instead of stranding it
            // `in-progress`. The hold is kept as it was: the repair resolved
            // nothing, and no read here shows the pull request still has the
            // reserved head, so evaluating the rules on that head could drop it.
            if matches!(
                state,
                JobRunState::Failed
                    | JobRunState::Timeout
                    | JobRunState::Cancelled
                    | JobRunState::Interrupted
            ) && hold.is_none()
                && provider_failure.is_none()
                && !upgrade_pending
                && !footprint_unavailable
                && let Some(PreWorktreeStopRestoration {
                    from_status: TaskStatus::Review,
                    prior_hold,
                }) = pre_worktree_failed_source_repair_from_status(rt, &current, &run, &history)?
            {
                let mut append_history = Vec::new();
                if let Some(prior_hold) = prior_hold {
                    append_history.push(
                        TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                            .with_note(Some(format!(
                                "preserved across pre-worktree source_repair {state} ({run_id}): \
                                 {}",
                                prior_hold.summary()
                            )))
                            .with_decision(Some(TaskDecision::CompletionHeld(prior_hold))),
                    );
                }
                let status_event =
                    if matches!(state, JobRunState::Cancelled | JobRunState::Interrupted) {
                        SOURCE_REPAIR_PRE_WORKTREE_STOPPED_EVENT
                    } else {
                        SOURCE_REPAIR_PRE_WORKTREE_FAILED_EVENT
                    };
                return RunLifecycle::apply_task_automation_update(
                    &rt.engine_host(),
                    &task.id,
                    TaskAutomationUpdate {
                        status: Some(TaskStatus::Review),
                        expected_status: Some(TaskStatus::InProgress),
                        status_event: Some(status_event.to_string()),
                        status_note: Some(format!(
                            "source_repair run stopped ({state}) before worktree_setup: job={}, \
                             run_id={run_id}; returned to review with published candidate and \
                             completion markers preserved ({})",
                            run.job_id,
                            error_message
                                .as_deref()
                                .unwrap_or("stopped before worktree_setup")
                        )),
                        append_history,
                        ..TaskAutomationUpdate::default()
                    },
                );
            }
            let update = if state == JobRunState::Cancelled
                && let Some(policy) = task_cancellation_policy
                    .as_ref()
                    .filter(|policy| !policy.block)
            {
                if let Some(prepared) = cancelled_landing {
                    let mut review_update =
                        cancelled_review_update(&run, &current, policy, &prepared.landing)?;
                    if let Some(prior_hold) =
                        pending_source_repair_completion_hold(current.status, &history).cloned()
                        && let Some(preserved_hold) = reassess_cancelled_landing_completion_hold(
                            rt,
                            &current,
                            &run,
                            run_state.as_ref(),
                            prepared,
                            &prior_hold,
                        )?
                    {
                        review_update.append_history.push(
                            TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                                .with_note(Some(format!(
                                    "preserved across cancelled source_repair ({run_id}): {}",
                                    preserved_hold.summary()
                                )))
                                .with_decision(Some(TaskDecision::CompletionHeld(
                                    preserved_hold,
                                ))),
                        );
                    }
                    review_update
                } else {
                    TaskAutomationUpdate {
                        status: Some(TaskStatus::Backlog),
                        status_event: Some(WORKFLOW_RUN_CANCELLED_EVENT.to_string()),
                        status_note: Some(format!(
                            "workflow run cancelled: job={}, run_id={}; returned to backlog; {}",
                            run.job_id, run_id, policy.note
                        )),
                        ..TaskAutomationUpdate::default()
                    }
                }
            } else {
                match (&hold, provider_failure) {
                    (Some(hold), _) => baseline_red_hold_update(&run.job_id, hold),
                    (None, Some(class)) => provider_failure_hold_update(
                        &run.job_id,
                        &rt.host().provider_failure_hold(
                            &current,
                            &run,
                            class,
                            error_message.as_deref(),
                            Utc::now(),
                        )?,
                    ),
                    (None, None) => blocked_update(
                        &run.job_id,
                        run_id,
                        error_code.as_deref(),
                        error_message.as_deref(),
                    ),
                }
            };
            let host = rt.engine_host();
            RunLifecycle::apply_task_automation_update(&host, &task.id, update)
        });
        // Per-task best-effort: one task's write failure must not strand the
        // rest of the bundle.
        if let Err(error) = result {
            tracing::warn!(
                run_id,
                task_id = %task.id,
                "failed to block task coupled to terminal job run: {error}"
            );
        }
    }
    Ok(())
}

/// Terminal run states that strand a coupled task and therefore trigger task
/// cleanup. `Interrupted` is included [ORB-12969]: the run is
/// resumable from its step checkpoints, but nothing resumes it on its own, so
/// its task must not keep looking like live work. Resume re-admits the blocked
/// task, so blocking it does not get in the way of the resume.
///
/// `Held` is included for a run held on a failure it did not cause
/// [ORB-15202] (see [`HeldFailure`]): its tasks get the disposition the
/// failure always had. A run held for review evidence, the forge, or a typed
/// delivery refusal leaves the refusing action's task state alone, except that
/// a refused source repair blocks a task still `in-progress` under the run.
pub(super) fn run_state_blocks_coupled_tasks(state: JobRunState) -> bool {
    matches!(
        state,
        JobRunState::Failed
            | JobRunState::Timeout
            | JobRunState::Cancelled
            | JobRunState::Interrupted
            | JobRunState::Held
    )
}

/// Task statuses that should NOT be touched when their run terminalizes as a
/// failure: `Done`/`Archived`/`Rejected` are terminal or human decisions,
/// `Review` was already shipped (don't clobber it), and `Blocked` is already
/// where we want it (keeps the transition idempotent).
///
/// [ORB-11305] `Proposed` and `Someday` join them. Both are withdrawals — the
/// way a human takes work back out of the backlog — and a withdrawal is
/// routinely what *causes* the run to be cancelled. Cleanup that ran after it
/// would replace the human's decision with `blocked`, so the withdrawal would
/// have to be re-applied by hand once the run finished unwinding. Only a task
/// that is still `in-progress` (or already `backlog`) under the failed run is
/// this transition's business.
fn task_is_blockable_on_run_failure(status: TaskStatus) -> bool {
    !matches!(
        status,
        TaskStatus::Done
            | TaskStatus::Review
            | TaskStatus::Blocked
            | TaskStatus::Rejected
            | TaskStatus::Archived
            | TaskStatus::Proposed
            | TaskStatus::Someday
    )
}

/// Extract `(error_code, error_message)` for the failure note from the run's
/// most recent errored step. The pipeline records a single job-level
/// diagnostic step whose message already names the failing step, so surfacing
/// it verbatim keeps the note actionable.
fn failed_run_error_context(run: &JobRun) -> (Option<String>, Option<String>) {
    run.steps
        .iter()
        .rev()
        .find(|step| step.error_code.is_some() || step.error_message.is_some())
        .map(|step| {
            (
                step.error_code.clone(),
                step.error_message
                    .as_deref()
                    .map(orbit_common::security::redaction::redact_all),
            )
        })
        .unwrap_or((None, None))
}

fn task_coupled_to_run(
    rt: &crate::runtime::Stored,
    run: &JobRun,
    state: JobRunState,
    task: &Task,
) -> Result<Option<Vec<TaskHistoryEntry>>, OrbitError> {
    if !task_is_blockable_on_run_failure(task.status) {
        return Ok(None);
    }
    // Run ids are machine-local, just as in list_run_tasks.
    if task.job_run_machine.as_ref().is_some_and(|bound| {
        run.executed_on
            .as_ref()
            .is_none_or(|local| local.machine_id != bound.machine_id)
    }) {
        return Ok(None);
    }
    let history = task::get_task_history(rt, &task.id)?;
    let coupled_run = task
        .job_run_id
        .as_deref()
        .map(|owner| resumed_task_run_id(&history, owner).unwrap_or(owner));
    if coupled_run != Some(run.run_id.as_str()) {
        let source_repair_coupled = matches!(
            state,
            JobRunState::Failed
                | JobRunState::Timeout
                | JobRunState::Cancelled
                | JobRunState::Interrupted
        ) && task.status == TaskStatus::InProgress
            && match (
                task.job_run_id.as_deref(),
                run.retry_source_run_id.as_deref(),
            ) {
                (Some(owner), Some(source_run_id)) => is_source_repair_linked_coupling(
                    rt,
                    &history,
                    owner,
                    source_run_id,
                    &run.run_id,
                )?,
                _ => false,
            };
        if !source_repair_coupled {
            return Ok(None);
        }
    }
    Ok(Some(history))
}

/// The landed delivery of a cancelled run's task, if any. A pull request
/// found only through a link counts when it merged into the task's delivery
/// branch `target_branch` and, unless this run's own `pr_open` published it,
/// names the task as its delivery and was authored by a delivery identity
/// (`pr.delivery_authors`), the proof external-merge settlement requires, so
/// a review task is never one that settlement refuses.
fn observe_cancelled_task_landing(
    host: &crate::runtime::Host,
    target_branch: &str,
    run: &JobRun,
    run_state: Option<&PipelineState>,
    task: &Task,
    observation: Option<RunDeliveryObservation>,
) -> Option<CancelledTaskLanding> {
    let forge = host.task_pr_forge();
    let repo_root = &host.base().paths().repo_root;
    if let Some(observation) = observation
        && observation.landing.status == LandingObservationStatus::Merged
    {
        match observation.landing.method {
            Some(LandingMethod::LocalFastForward) => {
                return Some(CancelledTaskLanding::LocalFastForward {
                    landed_commit: observation.landing.landed_commit,
                });
            }
            Some(LandingMethod::PullRequest) => {
                let pr_number = observation.landing.pr_number.or_else(|| {
                    task.github_pr_number()
                        .and_then(|number| number.parse::<u64>().ok())
                        .filter(|number| *number > 0)
                });
                if let Some(pr_number) = pr_number {
                    let forge_merged = forge
                        .merged_pull_request(repo_root, pr_number)
                        .ok()
                        .flatten();
                    return Some(CancelledTaskLanding::PullRequest {
                        pr_number,
                        url: forge_merged
                            .as_ref()
                            .map(|merged| merged.url.clone())
                            .filter(|url| !url.trim().is_empty()),
                        base_branch: forge_merged
                            .as_ref()
                            .map(|merged| merged.base_branch.clone())
                            .filter(|base| !base.trim().is_empty()),
                        head_branch: forge_merged
                            .as_ref()
                            .map(|merged| merged.pull.head_branch.clone())
                            .filter(|branch| !branch.trim().is_empty()),
                        head_sha: forge_merged
                            .as_ref()
                            .map(|merged| merged.head_sha.clone())
                            .filter(|sha| !sha.trim().is_empty()),
                        merge_commit: observation.landing.landed_commit.or_else(|| {
                            forge_merged
                                .as_ref()
                                .map(|merged| merged.merge_commit.clone())
                                .filter(|commit| !commit.trim().is_empty())
                        }),
                        merged_at: observation
                            .landing
                            .observed_at
                            .or_else(|| forge_merged.map(|merged| merged.merged_at)),
                    });
                }
            }
            None => {}
        }
    }

    let branch_template = &host.base().settings().pr_settings().conventions.branch_name;
    // Read lazily, once: only a link this run did not publish needs an author.
    let mut delivery_authors: Option<Vec<String>> = None;
    for LinkedPr {
        number: pr_number,
        opened_by_run,
    } in linked_pull_requests(run, run_state, task)
    {
        match forge.merged_pull_request(repo_root, pr_number) {
            Ok(Some(merged)) => {
                if merged.base_branch != target_branch
                    || (!opened_by_run
                        && !names_task_delivery_pull_request(
                            branch_template,
                            &merged.pull.head_branch,
                            &merged.pull.body,
                            task.id.as_str(),
                        ))
                {
                    continue;
                }
                if !opened_by_run {
                    let authors = delivery_authors.get_or_insert_with(|| {
                        task::delivery_authors(host.base(), forge, repo_root).unwrap_or_else(
                            |error| {
                                tracing::warn!(
                                    run_id = %run.run_id,
                                    task_id = %task.id,
                                    %error,
                                    "could not read the delivery identity during run cancellation; \
                                     a manually linked pull request cannot count as landed"
                                );
                                Vec::new()
                            },
                        )
                    });
                    if !authors.contains(&merged.pull.author.to_ascii_lowercase()) {
                        continue;
                    }
                }
                return Some(CancelledTaskLanding::PullRequest {
                    pr_number: merged.pull.number,
                    url: (!merged.url.trim().is_empty()).then_some(merged.url),
                    base_branch: (!merged.base_branch.trim().is_empty())
                        .then_some(merged.base_branch),
                    head_branch: (!merged.pull.head_branch.trim().is_empty())
                        .then_some(merged.pull.head_branch),
                    head_sha: (!merged.head_sha.trim().is_empty()).then_some(merged.head_sha),
                    merge_commit: (!merged.merge_commit.trim().is_empty())
                        .then_some(merged.merge_commit),
                    merged_at: Some(merged.merged_at),
                });
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    run_id = %run.run_id,
                    task_id = %task.id,
                    pr_number,
                    %error,
                    "failed to check whether linked pull request merged during run cancellation"
                );
            }
        }
    }
    None
}

fn linked_pull_requests(
    run: &JobRun,
    run_state: Option<&PipelineState>,
    task: &Task,
) -> Vec<LinkedPr> {
    let mut linked: Vec<LinkedPr> = Vec::new();
    let mut push_unique = |number: u64, opened_by_run: bool| {
        if number == 0 {
            return;
        }
        match linked.iter_mut().find(|pr| pr.number == number) {
            Some(pr) => pr.opened_by_run |= opened_by_run,
            None => linked.push(LinkedPr {
                number,
                opened_by_run,
            }),
        }
    };
    for reference in task.external_refs.iter().rev() {
        if reference.system == GITHUB_PR_EXTERNAL_REF_SYSTEM
            && let Ok(number) = reference.id.parse::<u64>()
        {
            push_unique(number, false);
        }
    }
    if let Some(state) = run_state
        && state.run_id == run.run_id
        && state.job_id == run.job_id
        && let Some(pr_number) = state
            .pipeline
            .get("pr_open")
            .and_then(|pr| pr.get("pr_number"))
    {
        let parsed = match pr_number {
            Value::String(raw) => raw.trim().parse::<u64>().ok(),
            Value::Number(number) => number.as_u64(),
            _ => None,
        };
        if let Some(number) = parsed {
            push_unique(number, true);
        }
    }
    linked
}

fn cancelled_review_update(
    run: &JobRun,
    current: &Task,
    policy: &TaskCancellationPolicy,
    landing: &CancelledTaskLanding,
) -> Result<TaskAutomationUpdate, OrbitError> {
    let landed = landing.describe();
    let external_refs = match landing {
        CancelledTaskLanding::PullRequest { pr_number, url, .. } => {
            vec![ExternalRef::github_pr_with_url(
                pr_number.to_string(),
                url.as_deref(),
            )?]
        }
        CancelledTaskLanding::LocalFastForward { .. } => Vec::new(),
    };
    let execution_summary = current
        .execution_summary
        .trim()
        .is_empty()
        .then(|| format!("Delivered by {landed}."));
    Ok(TaskAutomationUpdate {
        status: Some(TaskStatus::Review),
        external_refs,
        execution_summary,
        status_event: Some(WORKFLOW_RUN_CANCELLED_EVENT.to_string()),
        status_note: Some(format!(
            "workflow run cancelled: job={}, run_id={}; moved to review ({landed}); {}",
            run.job_id, run.run_id, policy.note
        )),
        status_decision: Some(TaskDecision::RunTransition {
            run_id: run.run_id.clone(),
            failure: None,
        }),
        ..TaskAutomationUpdate::default()
    })
}

/// Re-evaluate an unresolved `source_repair` completion hold against the actual
/// landed delivery observed outside the task write lock (never performing
/// network fetches inside the lock and never reading the pre-repair admission
/// head), failing closed under the cancelled repair run's id when exact proof
/// is unavailable or no rules are loaded.
fn reassess_cancelled_landing_completion_hold(
    rt: &Run,
    task: &Task,
    run: &JobRun,
    run_state: Option<&PipelineState>,
    prepared: &PreparedCancelledLanding,
    prior_hold: &CompletionHold,
) -> Result<Option<CompletionHold>, OrbitError> {
    let fail_closed = |reason: &str| CompletionHold {
        rule: prior_hold.rule.clone(),
        field: prior_hold.field,
        pattern: prior_hold.pattern.clone(),
        matched: format!("{reason} (prior match: {})", prior_hold.matched),
        matched_task_id: None,
        run_id: run.run_id.clone(),
    };
    let rules = rt.base().completion_hold_rules();
    if rules.is_empty() {
        return Ok(Some(fail_closed(
            "unverified across cancelled source_repair: no completion.hold rules loaded",
        )));
    }
    match &prepared.landing {
        CancelledTaskLanding::PullRequest {
            pr_number,
            base_branch: Some(base_branch),
            head_branch: Some(head_branch),
            head_sha: Some(head_sha),
            merge_commit: Some(merge_commit),
            ..
        } => Ok(orbit_engine::merged_pull_completion_hold_local(
            rt.base().env(),
            rules,
            task,
            &rt.base().paths().repo_root,
            &orbit_engine::MergedPullDiff {
                head_sha,
                merge_commit,
                base_branch,
                head_branch,
                pull_request: *pr_number,
            },
            prepared.merged_fetch.as_ref(),
            &run.run_id,
        )?
        .or_else(|| {
            // Rules that read no changed files answer before the merged diff is
            // read, and so cannot drop the hold.
            rules
                .iter()
                .all(|rule| rule.paths.is_empty())
                .then(|| prior_hold.clone())
        })),
        CancelledTaskLanding::LocalFastForward {
            landed_commit: Some(landed_commit),
        } => {
            let base_sha = run_state
                .and_then(|state| state.pipeline.get("sync_base"))
                .and_then(|value| value.get("base_sha"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|sha| !sha.is_empty());
            match base_sha {
                Some(base_sha) => orbit_engine::candidate_commit_completion_hold(
                    rt.base().env(),
                    rules,
                    task,
                    &rt.base().paths().repo_root,
                    base_sha,
                    landed_commit,
                    &run.run_id,
                ),
                None => Ok(Some(fail_closed(
                    "unverified local landing on cancelled source_repair",
                ))),
            }
        }
        _ => Ok(Some(fail_closed(
            "unverified merged delivery on cancelled source_repair",
        ))),
    }
}
