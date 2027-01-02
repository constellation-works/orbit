//! A native completion worker can lend the merge operation to an operator
//! during a check wait. The worker retains task and run completion authority.

use orbit_common::fs::io::{
    atomic_write_text, atomic_write_text_volatile, try_with_exclusive_file_lock,
    with_exclusive_file_lock,
};
use orbit_common::{OrbitError, PrivateVcsFailureClass};
use orbit_engine::CompletionPollWait;
use orbit_store::contract::JobRunQuery;
use orbit_types::task::{
    DecisionRequestState, GITHUB_PR_EXTERNAL_REF_SYSTEM, Task, TaskHistoryEntry, TaskStatus,
    decision_requests_from_history, is_valid_orb_task_id,
};
use orbit_types::workflow::{
    DeliveryRefusal, JobRun, JobRunState, PR_COMPLETION_MUTATION_STARTED_EVENT, RunCompletion,
    TASK_PR_PIPELINE_JOB, current_completion_hold, is_claimed_run, pr_completion_mutation_attempts,
    run_completion,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use super::candidate::{names_delivery, settlement_hold};
use super::land::{
    DeliveryMergeOutcome, DeliveryMergePin, TaskPullRequestLanding, anticipated_landing_evidence,
    landing_refused, merge_delivery_pull_request,
};
use super::refusal;
use crate::app::port::TaskJob;
use crate::app::port::TaskWorkspaceAuto;
use crate::app::task::{
    self, TaskRecordUpdateParams, TaskRecords, TaskRunReadPort, TaskWorkspaceAutoPort,
};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::run_input::carried_task_ids;
use crate::runtime::task_pr_forge::MergedPullRequest;

const LOCK_LABEL: &str = "delivery completion check wait";

pub(super) const OPERATOR_MERGE_REFUSED_EVENT: &str = "pr_completion_operator_merge_refused";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Waiter {
    pid: u32,
    pid_start_time: String,
    task_id: String,
    pr_number: u64,
    url: String,
    head_branch: String,
    head_sha: String,
    base_branch: String,
    /// Set durably before the forge mutation. A lost reply keeps the worker
    /// in observation mode, and a second operator cannot retry the request.
    merge_pending: bool,
    offered: bool,
}

impl Waiter {
    fn owner_message(&self, run_id: &str) -> String {
        format!(
            "run {run_id} owns completion and will verify pull request #{} on its next poll",
            self.pr_number
        )
    }

    fn matches_merge(&self, merge: &MergedPullRequest) -> bool {
        merge.pull.number == self.pr_number
            && merge.url == self.url
            && merge.pull.head_branch == self.head_branch
            && merge.head_sha == self.head_sha
            && merge.base_branch == self.base_branch
    }
}

fn write_waiter(path: &std::path::Path, offer: &Waiter) -> Result<(), OrbitError> {
    let body = serde_json::to_string(offer).map_err(|error| {
        OrbitError::Store(format!("could not encode completion check wait: {error}"))
    })?;
    if offer.merge_pending {
        atomic_write_text(path, &body)?;
    } else {
        atomic_write_text_volatile(path, &body)?;
    }
    Ok(())
}

fn read_waiter(path: &std::path::Path) -> Result<Option<Waiter>, OrbitError> {
    let body = match fs::read_to_string(path) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    serde_json::from_str(&body)
        .map(Some)
        .map_err(|error| OrbitError::Store(format!("the run's check wait cannot be read: {error}")))
}

pub(super) fn wait_path(rt: &Run, run_id: &str) -> PathBuf {
    let key = blake3::hash(run_id.as_bytes());
    rt.base()
        .paths()
        .job_runs_dir
        .join("completion-waits")
        .join(format!("{key}.json"))
}

/// Only the single-task native run bound to this owner workspace can offer
/// a wait. Claimed, foreign, multi-task and competing deliveries keep the
/// usual writer guard. A recorded string that is not a task id is malformed
/// membership, not a second task, so the merge classifier can still name it.
pub(super) fn native_completion(rt: &Run, task: &Task) -> Result<Option<JobRun>, OrbitError> {
    let Some(run_id) = task.job_run_id.as_deref() else {
        return Ok(None);
    };
    let Some(machine) = task.job_run_machine.as_ref() else {
        return Ok(None);
    };
    if task.status != TaskStatus::Review
        || rt.stored().automation_machine_identity() != Some(machine.machine_id.as_str())
    {
        return Ok(None);
    }
    let run = rt
        .stored()
        .stores()
        .jobs()
        .get_job_run(run_id)?
        .filter(|run| {
            run.job_id == TASK_PR_PIPELINE_JOB
                && run
                    .executed_on
                    .as_ref()
                    .is_some_and(|location| location.machine_id == machine.machine_id)
                && run.input.as_ref().is_some_and(|input| {
                    run_completion(input) == Some(RunCompletion::Done)
                        && !is_claimed_run(input)
                        && carried_task_ids(input)
                            .into_iter()
                            .filter(|id| is_valid_orb_task_id(id))
                            .eq([task.id.clone()])
                })
        });
    if run.is_some()
        && rt
            .stored()
            .stores()
            .jobs()
            .local_pull_for_run(run_id)?
            .is_some()
    {
        return Ok(None);
    }
    Ok(run)
}

/// Publish the offer under the same per-run lock an operator must hold
/// through its forge call. Withdraw it under that lock before the worker
/// can poll again. The file grants nothing without the original live PID
/// and start token; a crash can leave the file behind safely.
pub(crate) fn offer_completion_wait(
    rt: &Run,
    publication: &CompletionPollWait<'_>,
    wait: &mut dyn FnMut(),
) -> Result<bool, OrbitError> {
    if rt.base().role().is_replica() || rt.base().role().claimed_run().is_some() {
        wait();
        return Ok(false);
    }
    let task = task::get_task(rt.stored(), publication.task_id)?;
    let Some(run) = native_completion(rt, &task)?.filter(|run| {
        run.run_id == publication.run_id
            && run.pid == Some(std::process::id())
            && TaskJob(rt).run_owner_verified(run)
    }) else {
        wait();
        return Ok(false);
    };
    let Some(pid_start_time) = run.pid_start_time else {
        wait();
        return Ok(false);
    };
    let offer = Waiter {
        pid: std::process::id(),
        pid_start_time,
        task_id: task.id,
        pr_number: publication.pr_number,
        url: publication.url.to_string(),
        head_branch: publication.head_branch.to_string(),
        head_sha: publication.head_sha.to_string(),
        base_branch: publication.base_branch.to_string(),
        merge_pending: false,
        offered: true,
    };
    let path = wait_path(rt, publication.run_id);
    let merge_pending = with_exclusive_file_lock(&path, LOCK_LABEL, || {
        if read_waiter(&path)?.is_some_and(|offer| offer.merge_pending) {
            return Ok::<_, OrbitError>(true);
        }
        write_waiter(&path, &offer)?;
        Ok(false)
    })?;
    wait();
    if merge_pending {
        return Ok(true);
    }
    let merge_pending = with_exclusive_file_lock(&path, LOCK_LABEL, || {
        let Some(mut offer) = read_waiter(&path)? else {
            return Err(OrbitError::Store(
                "the completion check wait disappeared".into(),
            ));
        };
        if offer.merge_pending {
            offer.offered = false;
            write_waiter(&path, &offer)?;
        } else {
            fs::remove_file(&path)?;
        }
        Ok(offer.merge_pending)
    })
    .map_err(|error: OrbitError| OrbitError::DeliveryRefused {
        cause: None,
        refusal: DeliveryRefusal::RequirementsUnsatisfied,
        message: format!(
            "could not withdraw the manual landing offer; inspect the running landing: {error}"
        ),
    })?;
    Ok(merge_pending)
}

/// Acquire the offer only while the same verified worker is sleeping. A
/// missing offer says nothing about the running step and leaves the writer
/// refusal in place. The lock orders operator requests against each other
/// and against the worker leaving the check wait.
fn with_waiter<T>(
    rt: &Run,
    observed: &Task,
    action: impl FnOnce(&Task, Waiter, &str) -> Result<T, OrbitError>,
) -> Result<Option<T>, OrbitError> {
    let Some(run_id) = observed.job_run_id.as_deref() else {
        return Ok(None);
    };
    let path = wait_path(rt, run_id);
    if !path.try_exists()? {
        return Ok(None);
    }
    try_with_exclusive_file_lock(&path, LOCK_LABEL, || {
        let Some(offer) = read_waiter(&path)? else {
            return Ok(None);
        };
        let current = task::get_task(rt.stored(), &observed.id)?;
        let Some(run) = native_completion(rt, &current)? else {
            return Ok(None);
        };
        if run.run_id != run_id {
            return Ok(None);
        }
        if run.pid != Some(offer.pid)
            || run.pid_start_time.as_deref() != Some(&offer.pid_start_time)
            || !TaskJob(rt).run_owner_verified(&run)
        {
            if offer.merge_pending && matching_merge(rt, &current, &offer)?.is_none() {
                return Err(refusal::refused(
                    &observed.id,
                    "the previous merge is unconfirmed; check the pull request before retrying",
                ));
            }
            return Ok(None);
        }
        let reference = current
            .external_refs
            .iter()
            .rev()
            .find(|reference| reference.system == GITHUB_PR_EXTERNAL_REF_SYSTEM);
        if offer.task_id != current.id
            || !reference.is_some_and(|reference| {
                reference.id.parse::<u64>() == Ok(offer.pr_number)
                    && reference.url.as_deref() == Some(&offer.url)
            })
        {
            return Err(refusal::refused(
                &current.id,
                "the check wait no longer names the task's current pull request",
            ));
        }
        action(&current, offer, run_id).map(Some)
    })?
    .ok_or_else(|| {
        refusal::refused(
            &observed.id,
            "a manual landing is already in progress; check its outcome before retrying",
        )
    })
}

/// Once an operator submitted a merge, no automatic landing may submit
/// another one. External settlement can still verify the observed merge.
pub(crate) fn manual_merge_pending(rt: &Run, task: &Task) -> Result<bool, OrbitError> {
    let Some(number) = task.github_pr_number() else {
        return Ok(false);
    };
    Ok(pending_operator_merge(rt.stored(), &task.id, number)?.is_some())
}

/// Consult the write-ahead trail on retry, even when the new worker has a
/// different run ID. Only a conclusive refusal or proven unsent attempt clears an operator request.
pub(crate) fn pending_operator_merge(
    rt: &Stored,
    task_id: &str,
    pr_number: &str,
) -> Result<Option<String>, OrbitError> {
    let history = task::get_task_history(rt, task_id)?;
    pending_operator_merge_in(&history, task_id, pr_number)
}

fn pending_operator_merge_in(
    history: &[TaskHistoryEntry],
    task_id: &str,
    pr_number: &str,
) -> Result<Option<String>, OrbitError> {
    let mut refused = BTreeSet::new();
    for entry in history.iter().rev().filter(|entry| {
        entry.by == task::SYSTEM_ACTOR_LABEL
            && matches!(
                entry.event.as_str(),
                PR_COMPLETION_MUTATION_STARTED_EVENT | OPERATOR_MERGE_REFUSED_EVENT
            )
    }) {
        let Some(note) = entry
            .note
            .as_deref()
            .and_then(|note| serde_json::from_str::<Value>(note).ok())
        else {
            continue;
        };
        if note["source"] != "operator" || note["pr_number"] != pr_number {
            continue;
        }
        let Some(attempt) = note["attempt_id"].as_str() else {
            continue;
        };
        if entry.event == OPERATOR_MERGE_REFUSED_EVENT {
            refused.insert(attempt.to_string());
        } else if !refused.contains(attempt) {
            let url = note["url"].as_str().ok_or_else(|| {
                refusal::refused(task_id, "the prior operator merge's repository is unknown")
            })?;
            return Ok(Some(url.to_string()));
        }
    }
    Ok(None)
}

fn matching_merge(
    rt: &Run,
    task: &Task,
    offer: &Waiter,
) -> Result<Option<MergedPullRequest>, OrbitError> {
    let Some(merge) = rt
        .host()
        .task_pr_forge()
        .merged_pull_request(&rt.base().paths().repo_root, offer.pr_number)?
    else {
        return Ok(None);
    };
    let template = &rt.base().settings().pr_settings().conventions.branch_name;
    if !offer.matches_merge(&merge) || !names_delivery(template, &merge, &task.id) {
        return Err(refusal::refused(
            &task.id,
            "the merged pull request does not match the waiting run's exact head and target",
        ));
    }
    Ok(Some(merge))
}

pub(super) fn waiting_merge_reason(rt: &Run, task: &Task) -> Result<Option<String>, OrbitError> {
    with_waiter(rt, task, |task, offer, run_id| {
        Ok(match matching_merge(rt, task, &offer)? {
            Some(_) => offer.owner_message(run_id),
            None => format!(
                "run {run_id} owns delivery; pull request #{} has no confirmed merge",
                offer.pr_number
            ),
        })
    })
}

pub(super) fn land_waiting_delivery(
    rt: &Run,
    observed: &Task,
) -> Result<Option<TaskPullRequestLanding>, OrbitError> {
    with_waiter(rt, observed, |task, mut offer, run_id| {
        let reason = |reason: &str| landing_refused(&task.id, reason);
        let owner_message = offer.owner_message(run_id);
        let number = offer.pr_number;
        let landing = |merge_commit| TaskPullRequestLanding {
            task_id: task.id.clone(),
            pull_request: number,
            merge_commit,
            status: TaskStatus::Review,
            settlement_pending: Some(owner_message.clone()),
        };
        if let Some(merged) = matching_merge(rt, task, &offer)? {
            return Ok(landing(merged.merge_commit));
        }
        if offer.merge_pending || !offer.offered {
            return Err(reason(
                "the previous merge is unconfirmed; check the pull request and the owning run",
            ));
        }
        verify_manual_landing(rt, task, run_id)?;
        let path = wait_path(rt, run_id);
        let intent = json!({
            "run_id": run_id,
            "attempt_id": orbit_common::security::token::random_hex(16)?,
            "operation": "merge",
            "source": "operator",
            "pr_number": number.to_string(),
            "url": offer.url,
            "head_sha": offer.head_sha,
        });
        let outcome = merge_delivery_pull_request(
            rt,
            &task.id,
            number,
            DeliveryMergePin {
                head: Some(&offer.head_sha),
                head_branch: Some(&offer.head_branch),
                url: Some(&offer.url),
                base: &offer.base_branch,
                publication: None,
                delivery_run: Some(run_id),
            },
            false,
            &super::PullRequestMergeAttribution {
                run_id: Some(run_id),
                step: super::land::LAND_TOOL_MERGE_STEP,
                task_id: Some(&task.id),
            },
            |_| {
                let current = task::get_task(rt.stored(), &task.id)?;
                if current.status != TaskStatus::Review || current.updated_at != task.updated_at {
                    return Err(reason(
                        "the task changed during the landing checks; retry the current task",
                    ));
                }
                verify_manual_landing(rt, &current, run_id)?;
                if !native_completion(rt, &current)?.is_some_and(|run| {
                    run.pid == Some(offer.pid)
                        && run.pid_start_time.as_deref() == Some(&offer.pid_start_time)
                        && TaskJob(rt).run_owner_verified(&run)
                }) {
                    return Err(reason(
                        "the run stopped waiting while its landing gates were checked",
                    ));
                }
                let rules = rt.base().completion_hold_rules();
                if !rules.is_empty()
                    && let Some(hold) = orbit_engine::candidate_completion_hold(
                        rt.base().env(),
                        rules,
                        &current,
                        &rt.base().paths().repo_root,
                        &offer.base_branch,
                        &offer.head_sha,
                        run_id,
                    )?
                {
                    return Err(landing_refused(&task.id, hold.summary()));
                }
                record_operator_merge(
                    rt.stored(),
                    &task.id,
                    PR_COMPLETION_MUTATION_STARTED_EVENT,
                    &intent,
                )?;
                let pending = Waiter {
                    merge_pending: true,
                    ..offer.clone()
                };
                if let Err(error) = write_waiter(&path, &pending) {
                    record_operator_merge(
                        rt.stored(),
                        &task.id,
                        OPERATOR_MERGE_REFUSED_EVENT,
                        &intent,
                    )?;
                    return Err(error);
                }
                Ok(())
            },
        );
        // Only these typed refusals prove the forge mutation was not dispatched:
        // the quota guard and the hold, both asked directly before it. Other
        // errors may represent a lost response after a PUT. A changed target
        // sends no merge either, so it never leaves the waiter merge-pending.
        let quota_refused = outcome.as_ref().err().is_some_and(|error| {
            error.private_vcs_failure().is_some_and(|failure| {
                failure.class == PrivateVcsFailureClass::LocalMergeQuotaRefused
            })
        });
        let held = matches!(
            &outcome,
            Err(OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::TaskHeld,
                ..
            })
        );
        if quota_refused
            || held
            || matches!(
                outcome,
                Ok(DeliveryMergeOutcome::BaseModified { .. }
                    | DeliveryMergeOutcome::ForgeRefused { .. }
                    | DeliveryMergeOutcome::NotSent { .. }
                    | DeliveryMergeOutcome::TargetBranchChanged { .. })
            )
        {
            record_operator_merge(rt.stored(), &task.id, OPERATOR_MERGE_REFUSED_EVENT, &intent)?;
            offer.merge_pending = false;
            write_waiter(&path, &offer)?;
        }
        let landed = outcome?.into_merge(&task.id, number)?;
        Ok(landing(landed.merge_commit))
    })
}

pub(super) fn record_operator_merge(
    rt: &Stored,
    id: &str,
    event: &str,
    intent: &Value,
) -> Result<(), OrbitError> {
    rt.stores().task_records().update(
        id,
        TaskRecordUpdateParams {
            actor: task::SYSTEM_ACTOR_LABEL.to_string(),
            append_history: vec![
                TaskHistoryEntry::new(chrono::Utc::now(), task::SYSTEM_ACTOR_LABEL, event)
                    .with_note(Some(intent.to_string())),
            ],
            expected_status: Some(vec![TaskStatus::Review]),
            ..Default::default()
        },
    )?;
    Ok(())
}

fn verify_manual_landing(rt: &Run, task: &Task, run_id: &str) -> Result<(), OrbitError> {
    let reason = |message| landing_refused(&task.id, message);
    let runs = rt
        .stored()
        .stores()
        .jobs()
        .list_job_runs_filtered(&JobRunQuery {
            job_id: Some(TASK_PR_PIPELINE_JOB.to_string()),
            task_id: Some(task.id.clone()),
            states: vec![
                JobRunState::Pending,
                JobRunState::Running,
                JobRunState::Retrying,
            ],
            limit: Some(2),
            ..Default::default()
        })?;
    if runs.len() != 1
        || runs[0].run_id != run_id
        || TaskWorkspaceAuto(rt.stored())
            .live_leaf_task_ids()?
            .contains(&task.id)
    {
        return Err(reason(
            "another run may write this delivery; inspect run ownership before merging".to_string(),
        ));
    }
    let claims = rt
        .stored()
        .stores()
        .tasks()
        .inspect_task_execution_claims(&task.id)?;
    if let Some(claim) =
        task::unsettled_task_claim_with_claims(task, Some(&claims)).map_err(reason)?
    {
        return Err(reason(task::unsettled_claim_reason(&claim)));
    }
    if TaskJob(rt).run_cancellation_pending(run_id)? {
        return Err(reason(
            "the owner's run is being cancelled; check that run before merging".into(),
        ));
    }
    let history = task::get_task_history(rt.stored(), &task.id)?;
    if decision_requests_from_history(task, &history, None, chrono::Utc::now())
        .iter()
        .any(|request| request.state == DecisionRequestState::Open)
    {
        return Err(reason("an operator decision is still open".into()));
    }
    let pr = task.github_pr_number().unwrap_or_default();
    let prior_native_merge = has_unresolved_native_merge_for_pr(&history, pr);
    if prior_native_merge || pending_operator_merge_in(&history, &task.id, pr)?.is_some() {
        return Err(reason(
            "a previous merge request may still be in flight; check its outcome before merging"
                .into(),
        ));
    }
    if let Some(hold) = current_completion_hold(task.status, &history) {
        return Err(reason(hold.summary()));
    }
    if let Some(hold) = settlement_hold(
        rt,
        &task.id,
        task.status,
        None,
        &anticipated_landing_evidence(&history),
    ) {
        return Err(reason(hold));
    }
    task::ensure_mutation_proposals_applied(rt.stored(), task)?;
    task::ensure_resolves_are_workspace_local(rt.stored(), task)
}

/// Keep a native merge attempt from racing the operator, scoped to this PR.
/// Local rebases and base refresh merges never call the forge merge endpoint;
/// unknown or unreadable operations remain fail-closed.
pub(super) fn has_unresolved_native_merge_for_pr(history: &[TaskHistoryEntry], pr: &str) -> bool {
    pr_completion_mutation_attempts(history).any(|(entry, unsent)| {
        unsent.is_none()
            && entry
                .note
                .as_deref()
                .and_then(|note| serde_json::from_str::<Value>(note).ok())
                .is_none_or(|note| {
                    !matches!(
                        note["operation"].as_str(),
                        Some("rebase" | "base_refresh_merge")
                    ) && note["source"] != "operator"
                        && note["pr_number"].as_str().is_none_or(|number| number == pr)
                })
    })
}
