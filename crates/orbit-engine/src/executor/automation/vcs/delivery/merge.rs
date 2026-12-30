use orbit_common::OrbitError;
use orbit_types::task::{
    DecisionRequestState, GITHUB_PR_EXTERNAL_REF_SYSTEM, SECURITY_STATE_REVIEW_TAG, TaskStatus,
    decision_requests_from_history, requires_security_state_review,
};
use orbit_types::workflow::{
    DeliveryRefusal, EngineDeterministicAction, JobRunState, RunCompletion,
    current_completion_hold, run_completion,
};
use serde_json::{Value, json};
use std::path::Path;

use super::attribution::ship_done_attribution;
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle, TaskAutomationUpdate};
use crate::executor::automation::input::{
    canonicalize_existing_dir, input_string_field, required_job_run_id,
};
use crate::executor::automation::merge_clearance::{clear_merge, unread_task_refusal};
use crate::executor::automation::review::normalize_review_decision;
use crate::executor::automation::vcs::candidate::{
    base_sync, delete_merged_branch, ensure_branch_fresh_against_base,
};
use crate::executor::automation::vcs::commit::retry_lineage::{
    LineageStep, LineageStop, RetryLineage,
};
use crate::executor::automation::vcs::commit::squash_merge_fields;
use crate::executor::automation::vcs::delivery::completion_hold::{
    evaluate_completion_hold, pull_request_changed_paths, record_completion_hold,
};
use crate::executor::automation::vcs::delivery::gate::{
    BlockedCheckWait, UnreportedChecks, checked_pr_state, confirm_merge_base,
};
use crate::executor::automation::vcs::delivery::unmet_criteria::require_bubblewrap_before_merge;
use crate::executor::automation::vcs::delivery::unmet_criteria::{
    record_met_by_pipeline, record_unmet_criteria_hold, unmet_criteria_settlement,
};
use crate::executor::automation::vcs::operations::{
    PR_MERGE_ATTRIBUTION_FIELD, pr_merge_attribution,
};
use crate::executor::automation::vcs::pr;
use crate::executor::automation::vcs::pr::merge::BatchMerge;
use crate::executor::automation::vcs::worktree::Checkout;
use crate::executor::automation::vcs::worktree::{self, head_branch, head_commit};

pub(super) use crate::executor::automation::vcs::pr::merge::{MergeStrategy, PermittedMerge};

pub(in crate::executor::automation::vcs) fn resolve_permitted_merge<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &str,
    pr_number: &str,
) -> Result<PermittedMerge, OrbitError> {
    PermittedMerge::resolve(&pr::read_view(host), workspace_path, pr_number)
}

pub(in crate::executor::automation) fn git_merge<
    H: RunLifecycle + ReviewGate + HostEnvironment + Sync + ?Sized,
>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError> {
    let batch_id = required_job_run_id(input, "git_merge")?;
    let batch_tasks = host.list_run_tasks(batch_id)?;
    if batch_tasks.is_empty() {
        return Ok(json!({}));
    }

    let strategy = input
        .get("strategy")
        .and_then(Value::as_str)
        .unwrap_or("fast_forward");
    match strategy {
        "fast_forward" => {
            // [ORB-23365] A completion-authorized local delivery decides a
            // `completion.hold` here, before the candidate lands on the
            // base: this fast-forward is the local route's merge, and
            // `task_complete` runs only after it. A held candidate stays
            // on its branch and its tasks stay in review.
            if let Some(held) = local_completion_hold(host, input, batch_id, &batch_tasks)? {
                return Ok(held);
            }
            super::local::merge_batch_worktree_into_base(host, input, batch_id, &batch_tasks)
        }
        "pr_merge"
            if batch_tasks
                .iter()
                .any(|task| requires_security_state_review(&task.tags)) =>
        {
            Err(tagged_candidate_requires_pr_review())
        }
        "pr_merge" => merge_batch_pr(host, input),
        other => Err(OrbitError::InvalidInput(format!(
            "git_merge: unknown strategy '{other}'; expected fast_forward or pr_merge"
        ))),
    }
}

pub(super) fn check_standing_holds<H: RunLifecycle + ?Sized>(
    host: &H,
    batch_tasks: &[orbit_types::task::Task],
) -> Result<(), OrbitError> {
    for task in batch_tasks {
        let history = host
            .get_task_history(&task.id)
            .map_err(|error| unread_task_refusal(&task.id, &error))?;
        let open = decision_requests_from_history(task, &history, None, chrono::Utc::now())
            .iter()
            .any(|request| request.state == DecisionRequestState::Open);
        if open || current_completion_hold(task.status, &history).is_some() {
            return Err(OrbitError::DeliveryRefused {
                cause: None,
                refusal: DeliveryRefusal::CompletionHeld,
                message: format!(
                    "task {} still needs an operator decision before merging",
                    task.id
                ),
            });
        }
    }
    Ok(())
}

/// Re-read task meaning and effective review policy after waiting. The
/// authenticated host checks both captured and current policy on this head.
pub(super) fn recheck_held_delivery<H: RunLifecycle + ReviewGate + ?Sized>(
    host: &H,
    batch: &str,
    tasks: &[orbit_types::task::Task],
    head: &str,
    action: EngineDeterministicAction,
) -> Result<(), OrbitError> {
    for task in tasks {
        let current = host
            .get_task(&task.id)
            .map_err(|error| unread_task_refusal(&task.id, &error))?;
        if current.job_run_id.as_deref() != Some(batch)
            || !matches!(current.status, TaskStatus::InProgress | TaskStatus::Review)
            || current.github_pr_number() != task.github_pr_number()
        {
            return Err(changed_delivery());
        }
        check_standing_holds(host, std::slice::from_ref(&current))?;
        if action == EngineDeterministicAction::GitMerge
            && requires_security_state_review(&current.tags)
        {
            return Err(tagged_candidate_requires_pr_review());
        }
        if head.is_empty()
            || !host
                .security_state_review_ready(&current, head)
                .map_err(|error| unread_task_refusal(&task.id, &error))?
        {
            return Err(OrbitError::DeliveryRefused {
                cause: None,
                refusal: DeliveryRefusal::EvidenceStale,
                message: format!(
                    "task {} needs a current review of the held candidate before merging",
                    task.id
                ),
            });
        }
    }
    Ok(())
}

fn changed_delivery() -> OrbitError {
    OrbitError::DeliveryRefused {
        cause: None,
        refusal: DeliveryRefusal::EvidenceStale,
        message: "the held delivery no longer matches its recorded tasks or candidate".into(),
    }
}

/// Inspect the host's retry relation, never a flag supplied by the job.
pub(super) fn held_delivery_state<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
    batch: &str,
    tasks: &[orbit_types::task::Task],
) -> Result<Option<orbit_types::workflow::PipelineState>, OrbitError> {
    // Explicit run_id inputs can be worktree tokens. A host-bound run
    // identifies the execution even when its input names another run.
    let admitted = host.admitted_run_id();
    let supplied = input_string_field(input, "run_id");
    let Some(id) = admitted.or(supplied.as_deref().filter(|id| *id != batch)) else {
        return Ok(None);
    };
    let unread = |error: OrbitError| {
        tracing::warn!(%error, run_id = %id, "could not verify delivery ancestry");
        changed_delivery()
    };
    let Some(run) = host.get_job_run(id).map_err(unread)? else {
        // A direct engine invocation can reuse a worktree without storing
        // either run. Never extend this to a missing admitted run, a known
        // batch, or a missing link in an actual retry chain.
        if admitted.is_none() && host.get_job_run(batch).map_err(unread)?.is_none() {
            return Ok(None);
        }
        return Err(changed_delivery());
    };
    if run.run_id != id {
        return Err(changed_delivery());
    }
    // A different stop on a later attempt cannot erase an earlier hold.
    let mut walk = RetryLineage::same_job(&run).checking_identity();
    let (parent, source) = loop {
        match walk.step(host).map_err(unread)? {
            LineageStep::Ancestor(parent, source) => {
                if source.state == JobRunState::Held
                    && source
                        .steps
                        .last()
                        .and_then(|step| step.error_code.as_deref())
                        == Some(DeliveryRefusal::TaskHeld.error_code())
                {
                    break (parent, source);
                }
                if source.retry_source_run_id.is_none() {
                    return Ok(None);
                }
            }
            LineageStep::Stop(LineageStop::Root) => return Ok(None),
            LineageStep::Stop(stop) => {
                let reason = stop.reason();
                let message = if input["auto_fix"] == true {
                    format!("auto_fix: {reason}; refusing inherited repair authority")
                } else {
                    format!("cannot verify the delivery's retry history: {reason}")
                };
                return Err(OrbitError::DeliveryRefused {
                    cause: None,
                    refusal: DeliveryRefusal::EvidenceStale,
                    message,
                });
            }
        }
    };
    let state = host
        .read_run_state(&parent)
        .map_err(unread)?
        .ok_or_else(changed_delivery)?;
    if state.run_id != parent
        || state.job_id != source.job_id
        || state.pipeline["worktree"]["job_run_id"].as_str() != Some(batch)
    {
        return Err(changed_delivery());
    }
    let original = source.input.as_ref().ok_or_else(changed_delivery)?;
    let ids = original["task_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(original.get("task_id"))
        .filter_map(Value::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    if ids.is_empty()
        || ids.len() != tasks.len()
        || tasks.iter().any(|task| {
            !ids.contains(task.id.as_str())
                || task.job_run_id.as_deref() != Some(batch)
                || !matches!(task.status, TaskStatus::InProgress | TaskStatus::Review)
        })
    {
        return Err(changed_delivery());
    }
    Ok(Some(state))
}

pub(super) fn tagged_candidate_requires_pr_review() -> OrbitError {
    OrbitError::DeliveryRefused {
        cause: None,
        refusal: DeliveryRefusal::RequirementsUnsatisfied,
        message: format!(
            "`{SECURITY_STATE_REVIEW_TAG}` requires review before landing; use the reviewed PR delivery route"
        ),
    }
}

/// The held `git_merge` outcome of a completion-authorized local delivery
/// whose candidate diff or tasks match a `completion.hold` rule, or `None`
/// when the merge may proceed. Only a run whose input carries
/// `completion: done` is held; a run without it already ends in review.
fn local_completion_hold<H: RunLifecycle + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    batch_id: &str,
    batch_tasks: &[orbit_types::task::Task],
) -> Result<Option<Value>, OrbitError> {
    if run_completion(input) != Some(RunCompletion::Done) {
        return Ok(None);
    }
    let rules = &host.run_settings().completion_hold_rules;
    if rules.is_empty() {
        return Ok(None);
    }
    // Only a task this delivery could still complete can be held: a task
    // the run already settled another way (a verified finding-invalid
    // rejection at `commit`, say) is neither evaluated nor recorded on.
    let completable = batch_tasks
        .iter()
        .filter(|task| matches!(task.status, TaskStatus::InProgress | TaskStatus::Review))
        .cloned()
        .collect::<Vec<_>>();
    if completable.is_empty() {
        return Ok(None);
    }
    let workspace_path = resolve_batch_workspace_path(host, input, batch_id)?;
    let head = head_commit(&host.run_settings().execution.delivery, &workspace_path)?;
    let settings = host.run_settings();
    let changed = pull_request_changed_paths(
        &Checkout::local(&settings.execution.delivery, &workspace_path),
        input_string_field(input, "base").as_deref(),
        input_string_field(input, "base_sync").as_deref() == Some("local"),
        Some(head.trim()),
    );
    let Some(hold) = evaluate_completion_hold(rules, &completable, &changed, batch_id)? else {
        return Ok(None);
    };
    let task_ids = completable
        .iter()
        .map(|task| task.id.clone())
        .collect::<Vec<_>>();
    record_completion_hold(host, &task_ids, &hold)?;
    Ok(Some(json!({
        "merged": false,
        "completion_held": true,
        "reason": "completion_held",
        "held_task_ids": task_ids,
        "completion_hold": hold,
    })))
}

pub(super) fn merge_batch_pr<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError> {
    let batch_id = required_job_run_id(input, "merge_batch_pr")?;

    let batch_tasks = host.list_run_tasks(batch_id)?;
    if batch_tasks.is_empty() {
        return Err(OrbitError::InvalidInput(format!(
            "merge_batch_pr: no tasks found for job_run_id '{batch_id}'"
        )));
    }

    // Find the current GitHub PR external ref (the latest recorded) from the
    // first task that has one. The ref is re-recorded on every task below,
    // link included when known.
    let pr_ref = batch_tasks
        .iter()
        .find_map(|task| {
            task.external_refs
                .iter()
                .rev()
                .find(|reference| reference.system == GITHUB_PR_EXTERNAL_REF_SYSTEM)
        })
        .cloned()
        .ok_or_else(|| {
            OrbitError::InvalidInput(
                "merge_batch_pr: no task in batch has a github-pr external ref".to_string(),
            )
        })?;
    let pr_number = pr_ref.id.clone();

    let workspace_path = resolve_batch_workspace_path(host, input, batch_id)?;

    // Get the current branch from the workspace
    let head = head_branch(&host.run_settings().execution.delivery, &workspace_path)?;
    let head = head.trim().to_string();
    // The full commit the checks below judge. The provider merges only this
    // head, so a push that lands before the merge request is refused.
    let reviewed_head_sha = head_commit(&host.run_settings().execution.delivery, &workspace_path)?;
    let reviewed_head_sha = reviewed_head_sha.trim().to_string();
    let base = input_string_field(input, "base").unwrap_or_else(|| "main".to_string());
    let base_sync_mode = base_sync(input)?;

    // Check that ALL tasks have APPROVED pr_status
    for task in &batch_tasks {
        let pr_status_raw = task.pr_status.as_deref().unwrap_or("none");
        let review_decision = normalize_review_decision(pr_status_raw);
        if review_decision != "APPROVED" {
            return Err(OrbitError::Execution(format!(
                "task '{}' is not approved (pr_status={pr_status_raw})",
                task.id
            )));
        }
    }

    ensure_branch_fresh_against_base(
        &host.run_settings().execution.delivery,
        &workspace_path,
        &head,
        &base,
        base_sync_mode,
    )?;

    // The same required-check gate as completion: the union of rulesets and
    // classic protection, or every reported check when the base requires
    // none, judged on this head before any merge request.
    let view = pr::read_view(host);
    let batch = BatchMerge {
        workspace: &workspace_path,
        number: &pr_number,
        head: &head,
        base: &base,
        reviewed_head_sha: &reviewed_head_sha,
    };
    // This strategy completes the whole batch even without a completion
    // input. A recorded hold outlives a later configuration change.
    check_standing_holds(host, &batch_tasks)?;
    let held = held_delivery_state(host, input, batch_id, &batch_tasks)?;
    if let Some(state) = &held
        && (state.pipeline["push"]["local_sha"].as_str() != Some(reviewed_head_sha.as_str())
            || state.pipeline["pr_open"]["pr_number"].as_str() != Some(pr_number.as_str())
            || state.pipeline["pr_open"]["base"].as_str() != Some(base.as_str())
            || batch_tasks
                .iter()
                .any(|task| task.github_pr_number() != Some(pr_number.as_str())))
    {
        return Err(changed_delivery());
    }
    let settings = host.run_settings();
    let rules = &settings.completion_hold_rules;
    if !rules.is_empty() {
        let changed = pull_request_changed_paths(
            &Checkout::local(&settings.execution.delivery, &workspace_path),
            Some(&base),
            input_string_field(input, "base_sync").as_deref() == Some("local"),
            Some(&reviewed_head_sha),
        );
        if let Some(hold) = evaluate_completion_hold(rules, &batch_tasks, &changed, batch_id)? {
            let ids = batch_tasks
                .iter()
                .filter(|task| matches!(task.status, TaskStatus::InProgress | TaskStatus::Review))
                .map(|task| task.id.clone())
                .collect::<Vec<_>>();
            record_completion_hold(host, &ids, &hold)?;
            return Err(OrbitError::DeliveryRefused {
                cause: None,
                refusal: DeliveryRefusal::CompletionHeld,
                message: hold.summary(),
            });
        }
    }
    // Record a matching rule for every unfinished task first. A task
    // still in progress remains ineligible for an actual PR merge.
    for task in &batch_tasks {
        if !matches!(task.status, TaskStatus::Review | TaskStatus::Done) {
            return Err(OrbitError::Execution(format!(
                "task '{}' must be in Review or Done before merge_batch_pr; current status is {}",
                task.id, task.status
            )));
        }
    }

    let mut unreported = UnreportedChecks::new();
    let status = batch.checked_head(&view)?;
    let state = checked_pr_state(
        &view,
        &workspace_path,
        &pr_number,
        &status,
        BlockedCheckWait::Completion,
        &mut unreported,
        None,
    )
    .map_err(|refusal| refusal.into_error(|reason| batch.unreadable_checks(reason)))?;
    batch.require_mergeable(state)?;
    let merge_strategy =
        PermittedMerge::resolve(&view, &workspace_path.to_string_lossy(), &pr_number)?.strategy;
    let task_ids = batch_tasks
        .iter()
        .map(|task| task.id.clone())
        .collect::<Vec<_>>();
    let bubblewrap = require_bubblewrap_before_merge(
        host,
        &view,
        &workspace_path,
        &pr_number,
        Some(&reviewed_head_sha),
        &task_ids,
    )?;
    let mut request = json!({
        "pr": pr_number,
        "strategy": merge_strategy.as_str(),
        "reviewed_head_sha": reviewed_head_sha,
        "workspace_path": workspace_path,
        (PR_MERGE_ATTRIBUTION_FIELD):
            pr_merge_attribution(input),
    });
    if let Value::Object(request) = &mut request {
        request.extend(squash_merge_fields(
            host,
            &workspace_path,
            &batch_tasks,
            Some(&base),
            &reviewed_head_sha,
            &pr_number,
        )?);
    }
    // The base, its tip and its policy are read again immediately before the
    // merge; the seconds between that read and this request stay open.
    confirm_merge_base(
        &view,
        &workspace_path,
        &pr_number,
        unreported.merge_base(),
        None,
    )
    .map_err(|refusal| match refusal.into_lost_read() {
        Ok(lost) => batch.unread_base(&lost.detail, &lost.error),
        Err(stale) => stale,
    })?;
    let send_merge = pr::merger(host)?;
    if held.is_some() {
        recheck_held_delivery(
            host,
            batch_id,
            &batch_tasks,
            &reviewed_head_sha,
            EngineDeterministicAction::GitMerge,
        )?;
    }
    let response = send_merge(request, clear_merge(host, &task_ids)?)?;
    batch.confirm(&view, &response)?;

    // Best-effort remote branch cleanup.  Some repos have GitHub's
    // "Automatically delete head branches" enabled, so the remote ref may
    // already be gone — ignore errors.
    delete_merged_branch(
        &host.run_settings().execution.delivery,
        &workspace_path,
        &head,
    );

    // Preserve ship attribution per task across the Review -> Done transition.
    // The source of truth is task.implemented_by -> task.created_by -> system
    // fallback (see `ship_done_attribution`).
    // Unresolved post-deploy criteria survive candidate reuse by a fresh run,
    // and an implementer's unmet-criteria report keeps the task in review.
    // The merge request succeeded at the reviewed head, or a read confirmed
    // the in-flight merge landed it: a partial owed to the merge is met.
    let mut observed = vec![orbit_types::workflow::ObservedEvidence::new(
        orbit_types::workflow::PostHandoffEvidence::Merged,
        format!("pull request #{pr_number} merged head {reviewed_head_sha}"),
    )];
    if let Some(coverage) = bubblewrap {
        observed.push(orbit_types::workflow::ObservedEvidence::new(
            orbit_types::workflow::PostHandoffEvidence::RequiredChecks,
            format!("pull request #{pr_number} required checks passed on head {reviewed_head_sha}"),
        ));
        observed.push(coverage);
    }
    for task in &batch_tasks {
        let mut completes = task.status == TaskStatus::Review
            && host.outstanding_owed_criteria(&task.id, None)?.is_empty();
        // A task still owing a post-deploy criterion records the hold too.
        if task.status == TaskStatus::Review {
            let settlement = unmet_criteria_settlement(host, &task.id, &observed)?;
            if let Some(met) = &settlement.met {
                record_met_by_pipeline(host, &task.id, met)?;
            }
            if let Some(reason) = settlement.hold {
                record_unmet_criteria_hold(host, &task.id, batch_id, &reason)?;
                completes = false;
            }
        }
        let delivery_decision = completes
            .then(|| {
                pr_number
                    .parse::<u64>()
                    .ok()
                    .filter(|&number| number > 0)
                    .map(|pr_number| {
                        orbit_types::task::TaskDecision::PullRequestDelivered(
                            orbit_types::task::PullRequestDeliveryEvidence {
                                pr_number,
                                merge_commit: response["sha"]
                                    .as_str()
                                    .or_else(|| response["merge_commit_sha"].as_str())
                                    .unwrap_or_default()
                                    .to_string(),
                            },
                        )
                    })
            })
            .flatten();
        host.apply_task_automation_update(
            &task.id,
            TaskAutomationUpdate {
                status: completes.then_some(TaskStatus::Done),
                external_refs: vec![pr_ref.clone()],
                status_decision: delivery_decision,
                model: ship_done_attribution(task),
                ..TaskAutomationUpdate::default()
            },
        )?;
    }

    Ok(json!({
        "merged": true,
        "strategy": merge_strategy.as_str(),
    }))
}

fn resolve_batch_workspace_path<H: HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    batch_id: &str,
) -> Result<std::path::PathBuf, OrbitError> {
    match input_string_field(input, "workspace_path") {
        Some(path) => canonicalize_existing_dir(&path, "workspace_path"),
        None => {
            let repo_root = host.run_settings().repo_root()?.to_owned();
            worktree::resolve_shared_worktree_path(
                &host.run_settings().execution.delivery,
                Path::new(&repo_root),
                batch_id,
            )
        }
    }
}
