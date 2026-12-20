use orbit_common::OrbitError;
use orbit_types::task::{
    GITHUB_PR_EXTERNAL_REF_SYSTEM, SECURITY_STATE_REVIEW_TAG, TaskStatus,
    requires_security_state_review,
};
use orbit_types::workflow::{DeliveryRefusal, RunCompletion, run_completion};
use serde_json::{Value, json};
use std::path::Path;

use super::attribution::ship_done_attribution;
use crate::context::{HostEnvironment, RunLifecycle, TaskAutomationUpdate};
use crate::executor::automation::input::{
    canonicalize_existing_dir, input_string_field, required_job_run_id,
};
use crate::executor::automation::vcs::commit::squash_merge_fields;
use crate::executor::automation::vcs::completion_hold::{
    evaluate_completion_hold, pull_request_changed_paths, record_completion_hold,
};
use crate::executor::automation::vcs::freshness::ensure_branch_fresh_against_base;
use crate::executor::automation::vcs::git::{
    base_sync_mode_from_input, git_command_success, git_output,
};
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::pr::delivery::{
    BlockedCheckWait, UnreportedChecks, checked_pr_state, confirm_merge_base,
};
use crate::executor::automation::vcs::pr_answers::answer::{
    MergeCapabilities, ReviewedMergeOutcome, read_pr_status,
};
use crate::executor::automation::vcs::pr_answers::{DeliveryPin, PrMergeState, classify_pr_state};
use crate::executor::automation::vcs::unmet_criteria::{
    record_met_by_pipeline, record_unmet_criteria_hold, unmet_criteria_settlement,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) enum MergeStrategy {
    Squash,
    Rebase,
    Merge,
}

impl MergeStrategy {
    pub(in crate::executor::automation::vcs) const fn as_str(self) -> &'static str {
        match self {
            Self::Squash => "squash",
            Self::Rebase => "rebase",
            Self::Merge => "merge",
        }
    }
}

/// The merge method this run may request, with the provider's own name for
/// the repository it applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) struct PermittedMerge {
    pub(in crate::executor::automation::vcs) strategy: MergeStrategy,
    pub(in crate::executor::automation::vcs) auto_merge_allowed: bool,
    /// `owner/name` as the provider reports it. The owner landing consumer
    /// compares this to the repository the handoff claims [ORB-12499].
    pub(in crate::executor::automation::vcs) repository: String,
}

pub(super) fn resolve_merge_strategy<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &str,
    pr_number: &str,
) -> Result<MergeStrategy, OrbitError> {
    Ok(resolve_permitted_merge(host, workspace_path, pr_number)?.strategy)
}

pub(in crate::executor::automation::vcs) fn resolve_permitted_merge<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &str,
    pr_number: &str,
) -> Result<PermittedMerge, OrbitError> {
    let response = host.run_private_vcs_operation(
        operations::PR_MERGE_CAPABILITIES,
        json!({
            "pr": pr_number,
            "workspace_path": workspace_path,
        }),
    )?;
    let capabilities = MergeCapabilities::from_response(&response)?;
    let squash = capabilities.allow_squash_merge;
    let rebase = capabilities.allow_rebase_merge;
    let merge = capabilities.allow_merge_commit;
    let linear = capabilities.requires_linear_history;
    let permitted = |strategy| {
        let repository = capabilities.repository.clone().ok_or_else(|| {
            OrbitError::Execution(
                "merge strategy resolution: repository capabilities omitted name_with_owner"
                    .to_string(),
            )
        })?;
        Ok(PermittedMerge {
            strategy,
            auto_merge_allowed: capabilities.allow_auto_merge,
            repository,
        })
    };

    if squash {
        return permitted(MergeStrategy::Squash);
    }
    if rebase {
        return permitted(MergeStrategy::Rebase);
    }
    if merge && !linear {
        return permitted(MergeStrategy::Merge);
    }

    let repository_name = capabilities.repository.as_deref().unwrap_or("repository");
    let base_branch = capabilities
        .base_branch
        .as_deref()
        .unwrap_or("target branch");
    Err(OrbitError::Execution(format!(
        "no permitted merge method for pull request #{pr_number} in {repository_name}: \
         squash={squash}, rebase={rebase}, merge_commit={merge}, \
         {base_branch}.requires_linear_history={linear}; repository settings were not changed \
         and no administrative bypass was attempted"
    )))
}

pub(in crate::executor::automation) fn git_merge<
    H: RunLifecycle + HostEnvironment + Sync + ?Sized,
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
            crate::executor::automation::vcs::worktree::merge_batch_worktree_into_base(
                host,
                input,
                &batch_tasks,
            )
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

pub(in crate::executor::automation::vcs) fn tagged_candidate_requires_pr_review() -> OrbitError {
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
    let head = git_output(
        &host.run_settings().execution.delivery,
        &workspace_path,
        &["rev-parse", "HEAD"],
    )?;
    let changed = pull_request_changed_paths(
        &host.run_settings().execution.delivery,
        &workspace_path,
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

pub(super) fn merge_batch_pr<H: RunLifecycle + HostEnvironment + ?Sized>(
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
    let head = git_output(
        &host.run_settings().execution.delivery,
        &workspace_path,
        &["rev-parse", "--abbrev-ref", "HEAD"],
    )?;
    let head = head.trim().to_string();
    // The full commit the checks below judge. The provider merges only this
    // head, so a push that lands before the merge request is refused.
    let reviewed_head_sha = git_output(
        &host.run_settings().execution.delivery,
        &workspace_path,
        &["rev-parse", "HEAD"],
    )?;
    let reviewed_head_sha = reviewed_head_sha.trim().to_string();
    let base = input_string_field(input, "base").unwrap_or_else(|| "main".to_string());
    let base_sync_mode = base_sync_mode_from_input(input)?;

    // Check that ALL tasks have APPROVED pr_status
    for task in &batch_tasks {
        let pr_status_raw = task.pr_status.as_deref().unwrap_or("none");
        let review_decision =
            crate::executor::automation::review::normalize_review_decision(pr_status_raw);
        if review_decision != "APPROVED" {
            return Err(OrbitError::Execution(format!(
                "task '{}' is not approved (pr_status={pr_status_raw})",
                task.id
            )));
        }
    }

    // Check that ALL tasks are in Review or Done status
    for task in &batch_tasks {
        if !matches!(task.status, TaskStatus::Review | TaskStatus::Done) {
            return Err(OrbitError::Execution(format!(
                "task '{}' must be in Review or Done before merge_batch_pr; current status is {}",
                task.id, task.status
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
    let mut unreported = UnreportedChecks::new();
    ensure_batch_head_passes_gate(
        host,
        &workspace_path,
        &pr_number,
        &reviewed_head_sha,
        &mut unreported,
    )?;
    let merge_strategy =
        resolve_merge_strategy(host, &workspace_path.to_string_lossy(), &pr_number)?;
    let task_ids = batch_tasks
        .iter()
        .map(|task| task.id.clone())
        .collect::<Vec<_>>();
    let bubblewrap =
        crate::executor::automation::vcs::unmet_criteria::require_bubblewrap_before_merge(
            host,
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
        (crate::executor::automation::vcs::PR_MERGE_ATTRIBUTION_FIELD):
            crate::executor::automation::vcs::pr_merge_attribution(input),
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
        host,
        &workspace_path,
        &pr_number,
        unreported.merge_base(),
        None,
    )?;
    let response = host.run_private_vcs_operation(operations::PR_MERGE, request)?;
    confirm_batch_merge(
        host,
        &response,
        &workspace_path,
        &pr_number,
        &head,
        &base,
        &reviewed_head_sha,
    )?;

    // Best-effort remote branch cleanup.  Some repos have GitHub's
    // "Automatically delete head branches" enabled, so the remote ref may
    // already be gone — ignore errors.
    let _ = git_command_success(
        &host.run_settings().execution.delivery,
        &workspace_path,
        &["push", "origin", "--delete", &head],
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
        host.apply_task_automation_update(
            &task.id,
            TaskAutomationUpdate {
                status: completes.then_some(TaskStatus::Done),
                external_refs: vec![pr_ref.clone()],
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

/// Refuse a batch merge unless the pull request reports `reviewed_head_sha`
/// and the required-check gate finds that head mergeable now. A pending,
/// blocked or unreadable verdict sends no merge; the tasks stay in review.
fn ensure_batch_head_passes_gate<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    pr_number: &str,
    reviewed_head_sha: &str,
    unreported: &mut UnreportedChecks,
) -> Result<(), OrbitError> {
    let refuse = |why: &str| OrbitError::DeliveryRefused {
        cause: None,
        refusal: DeliveryRefusal::RequirementsUnsatisfied,
        message: format!(
            "merge_batch_pr: pull request #{pr_number} {why}; no merge was sent and the tasks \
             stay in review"
        ),
    };
    let status = read_pr_status(host, workspace_path, pr_number)?;
    if status.head_sha.as_deref() != Some(reviewed_head_sha) {
        return Err(refuse(&format!(
            "reports head {} rather than the checked head {reviewed_head_sha}",
            status.head_sha.as_deref().unwrap_or("<none>")
        )));
    }
    let state = checked_pr_state(
        host,
        workspace_path,
        pr_number,
        &status,
        BlockedCheckWait::Completion,
        unreported,
        None,
    )
    .map_err(|refusal| {
        refusal.into_error(|reason| {
            refuse(&format!(
                "required-check evidence could not be judged ({reason})"
            ))
        })
    })?;
    match state {
        PrMergeState::Mergeable => Ok(()),
        PrMergeState::Pending => Err(refuse("still has required checks pending")),
        PrMergeState::Blocked(reason) => Err(refuse(&format!("cannot be merged ({reason})"))),
        PrMergeState::Conflict => Err(refuse("has a merge conflict")),
        PrMergeState::Merged | PrMergeState::Closed | PrMergeState::Contradictory(_) => {
            Err(refuse("is not open for a merge"))
        }
    }
}

/// Settle what the `pr.merge` reply means before any merge evidence exists.
///
/// An accepted reply stands as before. GitHub's "merge already in progress"
/// refusal proves nothing landed, so one read-only status observation must
/// show the pull request merged at the reviewed head; no second merge request
/// is sent. Anything else holds the batch with its tasks still in review.
fn confirm_batch_merge<H: HostEnvironment + ?Sized>(
    host: &H,
    response: &Value,
    workspace_path: &Path,
    pr_number: &str,
    head: &str,
    base: &str,
    reviewed_head_sha: &str,
) -> Result<(), OrbitError> {
    match ReviewedMergeOutcome::from_response(response) {
        ReviewedMergeOutcome::Accepted { .. } => Ok(()),
        ReviewedMergeOutcome::InProgress { diagnostic } => {
            let status = read_pr_status(host, workspace_path, pr_number)?;
            let delivered = matches!(classify_pr_state(&status), PrMergeState::Merged)
                && DeliveryPin::pinned(head, base, reviewed_head_sha)
                    .ensure_delivered(&status, pr_number)
                    .is_ok();
            if delivered {
                return Ok(());
            }
            Err(OrbitError::DeliveryRefused {
                cause: None,
                refusal: DeliveryRefusal::MergeInProgress,
                message: format!(
                    "merge_batch_pr: pull request #{pr_number} merge is already in progress \
                     ({diagnostic}); a read-only observation did not show head \
                     {reviewed_head_sha} merged, so no merge evidence is recorded and the \
                     tasks stay in review"
                ),
            })
        }
        ReviewedMergeOutcome::BaseModified { diagnostic }
        | ReviewedMergeOutcome::Conflict { diagnostic }
        | ReviewedMergeOutcome::Throttled { diagnostic }
        | ReviewedMergeOutcome::Ambiguous { diagnostic } => Err(OrbitError::Execution(format!(
            "merge_batch_pr: pull request #{pr_number} merge was not accepted ({diagnostic}); \
             the tasks stay in review"
        ))),
    }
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
            crate::executor::automation::vcs::worktree::resolve_shared_worktree_path(
                &host.run_settings().execution.delivery,
                Path::new(&repo_root),
                batch_id,
            )
        }
    }
}
