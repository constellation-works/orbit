//! [ORB-14617] Clock retry of runs held because the forge refused their push,
//! and automatic resume of local runs held on `pr_open`'s GraphQL quota after
//! their recorded reset.
//!
//! A delivery push the forge kept refusing for a server-side reason ends its
//! run `held` with a [`ForgeUnavailableHold`] in its state, rather than
//! failing it. Each clock tick resumes every such run that no retry has
//! resumed yet: the resumed run skips its checkpointed steps, so it pushes
//! the same candidate head and continues to the pull request without
//! implementing or reviewing again. A resumed run that the forge still
//! refuses holds again, keeping the lineage's first hold time.
//!
//! The retry is bounded by [`FORGE_HOLD_RETRY_WINDOW`] from that first hold.
//! Past it the clock stops retrying and blocks the run's coupled in-progress tasks
//! with [`FORGE_UNAVAILABLE_EXPIRED_EVENT`], naming the held run so that
//! resuming it by hand re-admits them. The recorded expiry makes later ticks
//! leave this hold alone, including tasks an operator has since re-queued.
//!
//! A local run held because the local GitHub `graphql` quota guard refused
//! `pr_open`'s pull request lookup ends `held` with a [`PrOpenGraphqlQuotaHold`]
//! in its state. The clock leaves it held until `reset_at`, then resumes it
//! once without an operator while its delivery tasks remain in progress and
//! coupled to it. Claimed runs, explicit operator source-repair runs and other
//! delivery holds are never resumed by this path.

use chrono::{DateTime, TimeDelta, Utc};
use orbit_common::OrbitError;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::contract::{DrainIntentState, JobRunQuery};
use orbit_types::task::{DecisionRequestState, decision_requests_from_history};
use orbit_types::task::{TaskDecision, TaskStatus};
use orbit_types::workflow::{
    DeliveryRefusal, FORGE_UNAVAILABLE_EXPIRED_EVENT, ForgeUnavailableHold, JobRun, JobRunState,
    PrOpenGraphqlQuotaHold, SOURCE_REPAIR_KEY, is_claimed_run,
};
use orbit_types::workflow::{
    JobV2, PipelineState, RunCompletion, current_completion_hold, run_completion,
};

use crate::app::port::TaskReview;
use crate::app::run::held_refusal;
use crate::app::run::is_claimed_execution;
use crate::app::run::read_run_state;
use crate::app::run::submit_resume_run;
use crate::app::run::task_ids_from_input;
use crate::app::run::workspace_drain_intent;
use crate::app::run::{RunOwnerLiveness, run_owner_liveness};
use crate::app::task;
use crate::app::task::{EngineHostPort, TaskReviewPort};
use crate::runtime::Run;
use crate::runtime::run::task_coupling::resumed_task_run_id;

/// How long after a lineage's first hold the clock keeps resuming it.
pub(crate) const FORGE_HOLD_RETRY_WINDOW: TimeDelta = TimeDelta::hours(2);

const CLOCK_ACTOR: &str = "clock";

/// What one clock pass did with forge-held runs.
#[derive(Debug, Default)]
pub(crate) struct ForgeHoldTick {
    /// Runs resumed this pass.
    pub(crate) resumed: Vec<String>,
    /// Tasks blocked because their run's hold outlasted the retry window.
    pub(crate) expired: Vec<String>,
}

/// Resume each run held for the forge within its retry window; block the
/// in-progress tasks of one whose window has closed.
pub(crate) fn auto_resume_forge_held_runs(
    rt: &Run,
    now: DateTime<Utc>,
) -> Result<ForgeHoldTick, OrbitError> {
    let mut tick = ForgeHoldTick::default();
    if rt.stored().is_write_free() {
        return Ok(tick);
    }
    let held = rt
        .stored()
        .stores()
        .jobs()
        .list_job_runs_filtered(&JobRunQuery {
            state: Some(JobRunState::Held),
            ..JobRunQuery::default()
        })?;
    for run in held {
        // One run's unreadable record defers only that run, so the other
        // held runs of this pass still resume or expire.
        let defer = |what: &str, error: &OrbitError| {
            tracing::warn!(
                target: "orbit.core.sweep",
                run_id = %run.run_id,
                error = %error,
                "could not read a held run's {what}; deferred to the next tick",
            );
        };
        let state = match read_run_state(rt.stored(), &run.run_id) {
            Ok(Some(state)) => state,
            Ok(None) => continue,
            Err(error) => {
                defer("state", &error);
                continue;
            }
        };
        if held_refusal(&run) == Some(DeliveryRefusal::TaskHeld) {
            if run_ready_for_clock_resume(rt, &run, &defer) {
                match continue_delivery(rt, &run, &state) {
                    Ok(Some(id)) => tick.resumed.push(id),
                    Ok(None) => {}
                    Err(error) => defer("delivery continuation", &error),
                }
            }
            continue;
        }
        if let Some(hold) = state.pull_drain.forge_hold {
            if state.pull_drain.forge_hold_expired_at.is_some() {
                continue;
            }
            if !run_ready_for_clock_resume(rt, &run, &defer) {
                continue;
            }
            if now.signed_duration_since(hold.held_since) > FORGE_HOLD_RETRY_WINDOW {
                // One run's failed expiry stays unacknowledged for the next
                // tick; it must not starve the other held runs of this pass.
                match expire_forge_hold(rt, &run, &hold, now) {
                    Ok(blocked) => tick.expired.extend(blocked),
                    Err(error) => tracing::warn!(
                        target: "orbit.core.sweep",
                        run_id = %run.run_id,
                        error = %error,
                        "could not expire a run's forge hold",
                    ),
                }
                continue;
            }
            match submit_resume_run(rt, &run.run_id, Some(CLOCK_ACTOR), None) {
                Ok(invoke) => {
                    tracing::info!(
                        target: "orbit.core.sweep",
                        source_run_id = %run.run_id,
                        resumed_run_id = %invoke.run_id,
                        held_since = %hold.held_since,
                        "clock tick resumed a run held for the forge",
                    );
                    tick.resumed.push(invoke.run_id);
                }
                // Not a decision: the next tick inside the window retries.
                Err(error) => tracing::warn!(
                    target: "orbit.core.sweep",
                    source_run_id = %run.run_id,
                    error = %error,
                    "failed to resume a run held for the forge",
                ),
            }
            continue;
        }
        let Some(hold) = state.pull_drain.pr_open_graphql_quota_hold else {
            continue;
        };
        if held_refusal(&run) != Some(DeliveryRefusal::ForgeObservationUnavailable) {
            continue;
        }
        // Claimed runs and explicit operator source-repair runs are never
        // resumed by this path.
        if run
            .input
            .as_ref()
            .is_some_and(|input| is_claimed_run(input) || input.get(SOURCE_REPAIR_KEY).is_some())
        {
            continue;
        }
        let Some(reset_at) = hold.reset_at() else {
            tracing::warn!(
                target: "orbit.core.sweep",
                run_id = %run.run_id,
                reset_epoch_seconds = hold.reset_epoch_seconds,
                "pr_open graphql quota hold has an out-of-range reset timestamp; leaving run held",
            );
            continue;
        };
        if now < reset_at {
            continue;
        }
        if !run_ready_for_clock_resume(rt, &run, &defer) {
            continue;
        }
        match pr_open_quota_tasks_still_in_progress(rt, &run, &hold) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) => {
                defer("tasks", &error);
                continue;
            }
        }
        match submit_resume_run(rt, &run.run_id, Some(CLOCK_ACTOR), None) {
            Ok(invoke) => {
                tracing::info!(
                    target: "orbit.core.sweep",
                    source_run_id = %run.run_id,
                    resumed_run_id = %invoke.run_id,
                    reset_at = %reset_at,
                    "clock tick resumed a run held on pr_open graphql quota after reset",
                );
                tick.resumed.push(invoke.run_id);
            }
            Err(error) => tracing::warn!(
                target: "orbit.core.sweep",
                source_run_id = %run.run_id,
                reset_at = %reset_at,
                error = %error,
                "failed to resume a run held on pr_open graphql quota",
            ),
        }
    }
    Ok(tick)
}

/// Only resume a delivery tail. A missing checkpoint must never turn an
/// automatic continuation into a fresh implementation or agent invocation.
pub(super) fn at_delivery_step(job: &JobV2, state: Option<&PipelineState>, run: &JobRun) -> bool {
    let Some(state) = state else { return false };
    if state.run_id != run.run_id || state.job_id != run.job_id {
        return false;
    }
    let Some(ids) = run.input.as_ref().and_then(task_ids_from_input) else {
        return false;
    };
    let mut committed = false;
    let mut pushed = false;
    let mut opened = false;
    let mut worktree = false;
    for (index, step) in job.steps.iter().enumerate() {
        let Ok(index) = u32::try_from(index) else {
            return false;
        };
        let action = step.deterministic_action();
        if !matches!(state.step_states.get(&index), Some(JobRunState::Success)) {
            return worktree
                && match action {
                    Some("git_merge") => {
                        if opened {
                            pushed
                        } else {
                            committed
                        }
                    }
                    Some("pr_complete") => {
                        ids.len() > 1
                            && opened
                            && pushed
                            && run.input.as_ref().and_then(run_completion)
                                == Some(RunCompletion::Done)
                    }
                    _ => false,
                };
        }
        let Some(output) = state
            .step_outputs
            .get(&index)
            .filter(|value| !value.is_null())
        else {
            continue;
        };
        if state.pipeline.get(&step.id) != Some(output) {
            return false;
        }
        let has = |key: &str| output[key].as_str().is_some_and(|value| !value.is_empty());
        match action {
            Some("worktree_setup") => worktree = has("job_run_id") && has("workspace_path"),
            Some("git_commit") if step.id == "commit" => committed = has("commit_sha"),
            Some("git_push") if step.id == "push" => pushed = has("local_sha"),
            Some("pr_open") if step.id == "pr_open" => opened = has("pr_number"),
            _ => {}
        }
    }
    false
}

/// The task remains bound to the original worktree. Its latest resume event
/// identifies the attempt that owns that binding after a second hold.
fn continue_delivery(
    rt: &Run,
    run: &JobRun,
    state: &PipelineState,
) -> Result<Option<String>, OrbitError> {
    let Some(input) = run.input.as_ref() else {
        return Ok(None);
    };
    if rt.base().role().is_replica()
        || is_claimed_run(input)
        || input.get(SOURCE_REPAIR_KEY).is_some()
        || workspace_drain_intent(rt.stored())?
            .is_some_and(|record| record.intent == DrainIntentState::Paused)
    {
        return Ok(None);
    }
    let Some(ids) = task_ids_from_input(input) else {
        return Ok(None);
    };
    let Some(batch) = super::binding::checkpoint_ownership_id(state) else {
        return Ok(None);
    };
    let members = task::list_run_tasks(rt.stored(), &batch)?;
    if ids.is_empty() || members.len() != ids.len() {
        return Ok(None);
    }
    let pr = state.pipeline["pr_open"]["pr_number"].as_str();
    // The owner landing pass already watches single-task PR completions.
    if ids.len() == 1 && pr.is_some() && run.job_id == orbit_types::workflow::TASK_PR_PIPELINE_JOB {
        return Ok(None);
    }
    let head = if pr.is_some() {
        ["re_push_2", "re_push", "landing_push", "push"]
            .into_iter()
            .find_map(|step| state.pipeline[step]["local_sha"].as_str())
    } else {
        state.pipeline["commit"]["commit_sha"].as_str()
    };
    let Some(head) = head.filter(|head| !head.is_empty()) else {
        return Ok(None);
    };
    for member in members {
        if !ids.contains(&member.id)
            || member.hold.is_some()
            || member.job_run_id.as_deref() != Some(batch.as_str())
            || member.job_run_machine.as_ref().is_some_and(|bound| {
                run.executed_on
                    .as_ref()
                    .is_none_or(|local| local.machine_id != bound.machine_id)
            })
            || !(member.status == TaskStatus::Review
                || (pr.is_none() && member.status == TaskStatus::InProgress))
            || pr.is_some_and(|number| member.github_pr_number() != Some(number))
        {
            return Ok(None);
        }
        let history = task::get_task_history(rt.stored(), &member.id)?;
        if resumed_task_run_id(&history, &batch).unwrap_or(&batch) != run.run_id
            || !TaskReview(rt).handoff_landing_review_ready(&member, Some(head), None)?
            || current_completion_hold(member.status, &history).is_some()
            || decision_requests_from_history(&member, &history, None, Utc::now())
                .iter()
                .any(|decision| decision.state == DecisionRequestState::Open)
        {
            return Ok(None);
        }
    }
    rt.stored()
        .require_workspace_claim("orbit.workflow.run.resume", None)?;
    let plan = super::plan::plan_delivery_continuation(rt, &run.run_id)?;
    let plan = super::submit::prepare_checkpoint_resume(plan, None)?;
    let invoke = super::submit::submit_planned_resume(rt, &plan, Some(CLOCK_ACTOR))?;
    Ok(Some(invoke.run_id))
}

/// Shared liveness, single-resume and claim checks before the clock resumes a
/// held run. A claimed leaf retried inside its claim's push window and
/// released the claim naming its head [ORB-14634]; the next claim continues
/// that candidate.
fn run_ready_for_clock_resume(rt: &Run, run: &JobRun, defer: &impl Fn(&str, &OrbitError)) -> bool {
    // A retry already resumed this run; that retry is the lineage's
    // current attempt, held again or not.
    let retries = match rt.stored().stores().jobs().job_run_retries(&run.run_id, 1) {
        Ok(retries) => retries,
        Err(error) => {
            defer("retries", &error);
            return false;
        }
    };
    if !retries.is_empty() || run_owner_liveness(run) == RunOwnerLiveness::Alive {
        return false;
    }
    match is_claimed_execution(rt.stored(), &run.run_id) {
        Ok(false) => true,
        Ok(true) => false,
        Err(error) => {
            defer("claim", &error);
            false
        }
    }
}

/// Confirm the delivery tasks of a `pr_open` GraphQL quota hold are still
/// `in-progress` and coupled to `run` (neither moved, discarded, settled nor
/// taken over by another run while waiting for the reset).
fn pr_open_quota_tasks_still_in_progress(
    rt: &Run,
    run: &JobRun,
    hold: &PrOpenGraphqlQuotaHold,
) -> Result<bool, OrbitError> {
    let task_ids: Vec<String> = if !hold.delivery_task_ids.is_empty() {
        hold.delivery_task_ids.clone()
    } else {
        run.input
            .as_ref()
            .and_then(task_ids_from_input)
            .map(|ids| ids.into_iter().collect())
            .unwrap_or_default()
    };
    for task_id in task_ids {
        let current = match task::get_task(rt.stored(), &task_id) {
            Ok(task) => task,
            Err(OrbitError::NotFound { .. }) => return Ok(false),
            Err(error) => return Err(error),
        };
        if current.status != TaskStatus::InProgress
            || current.job_run_machine.as_ref().is_some_and(|bound| {
                run.executed_on
                    .as_ref()
                    .is_none_or(|local| local.machine_id != bound.machine_id)
            })
        {
            return Ok(false);
        }
        let history = task::get_task_history(rt.stored(), &task_id)?;
        let coupled_run = current
            .job_run_id
            .as_deref()
            .map(|owner| resumed_task_run_id(&history, owner).unwrap_or(owner));
        if coupled_run != Some(run.run_id.as_str()) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Block the held run's in-progress tasks for a human. Returns the ids
/// it blocked; a task an operator or another run already moved is left.
fn expire_forge_hold(
    rt: &Run,
    run: &JobRun,
    hold: &ForgeUnavailableHold,
    now: DateTime<Utc>,
) -> Result<Vec<String>, OrbitError> {
    let mut blocked = Vec::new();
    let task_ids = run
        .input
        .as_ref()
        .and_then(task_ids_from_input)
        .unwrap_or_default();
    for task_id in task_ids {
        let note = format!(
            "{FORGE_UNAVAILABLE_EXPIRED_EVENT}: run={}; the forge has refused the push of {} \
                 to {} since {}, longer than the clock retries; the candidate and its worktree \
                 are kept, and `orbit job resume {}` pushes it again",
            run.run_id,
            hold.head_sha,
            hold.target_ref,
            hold.held_since.to_rfc3339(),
            run.run_id,
        );
        let update = TaskAutomationUpdate {
            expected_status: Some(TaskStatus::InProgress),
            status: Some(TaskStatus::Blocked),
            status_event: Some(FORGE_UNAVAILABLE_EXPIRED_EVENT.to_string()),
            status_note: Some(note),
            status_decision: Some(TaskDecision::RunTransition {
                run_id: run.run_id.clone(),
                failure: None,
            }),
            ..TaskAutomationUpdate::default()
        };
        // The admission binding can change after the run list was read.
        // Keep the ownership decision and block under the same task lock,
        // including a resume that retained its checkpoint's batch id.
        let mut changed = false;
        rt.stored()
            .stores()
            .tasks()
            .with_task_write_lock(&task_id, &mut || {
                let current = task::get_task(rt.stored(), &task_id)?;
                if current.status != TaskStatus::InProgress
                    || current.job_run_machine.as_ref().is_some_and(|bound| {
                        run.executed_on
                            .as_ref()
                            .is_none_or(|local| local.machine_id != bound.machine_id)
                    })
                {
                    return Ok(());
                }
                let history = task::get_task_history(rt.stored(), &task_id)?;
                let coupled_run = current
                    .job_run_id
                    .as_deref()
                    .map(|owner| resumed_task_run_id(&history, owner).unwrap_or(owner));
                if coupled_run != Some(run.run_id.as_str()) {
                    return Ok(());
                }
                // Task history also protects an already-applied expiry if
                // recording the run acknowledgement failed or was interrupted.
                if history.iter().any(|entry| {
                    entry.event == FORGE_UNAVAILABLE_EXPIRED_EVENT
                        && entry.transition_run_id() == Some(run.run_id.as_str())
                }) {
                    return Ok(());
                }
                rt.engine_host()
                    .apply_task_automation_update(&task_id, update.clone())?;
                changed = true;
                Ok(())
            })?;
        if changed {
            tracing::warn!(
                target: "orbit.core.sweep",
                run_id = %run.run_id,
                task_id = %task_id,
                held_since = %hold.held_since,
                "blocked a task whose push the forge refused past the retry window",
            );
            blocked.push(task_id);
        }
    }
    // Preserve the hold so `orbit job resume` remains available. Mark it
    // only after task decisions succeeded; partial expiry can retry safely
    // using the per-task history above, without blocking or logging twice.
    rt.stored()
        .stores()
        .jobs()
        .update_run_state(&run.run_id, &mut |_, state| {
            state.pull_drain.forge_hold_expired_at = Some(now);
            Ok(())
        })?;
    Ok(blocked)
}
